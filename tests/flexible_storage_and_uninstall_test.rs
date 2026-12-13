use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use rusqlite::params;
use serde_json::{Value, json};
use swatch::app_state::AppState;
use swatch::build_router;
use swatch::cli::cli_command::UninstallOptions;
use swatch::cli::cli_runner::{
    CliCommand, UninstallPaths, inspect_uninstall_videos, parse_cli_invocation_with_tty,
    run_uninstall_with_paths,
};
use swatch::cli::cli_storage_ops::{
    CliStorageAddArgs, add_storage_structured, query_storage_rows, run_storage_ls_command,
    set_default_storage_structured,
};
use swatch::cli::install_manifest::{InstallManifest, ManifestPaths};
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::utils::crypto_helper::create_jwt;
use swatch::utils::path_validator::validate_storage_grant_path;
use tempfile::TempDir;
use tower::ServiceExt;

fn encode_uri_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    jwt: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {jwt}"));
    let req = if let Some(v) = body {
        builder = builder.header("content-type", "application/json");
        builder
            .body(Body::from(serde_json::to_vec(&v).unwrap()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, val)
}

#[test]
fn storage_grant_path_validator_blocks_os_and_home_roots_and_allows_safe_dirs() {
    for bad in ["", "relative/recordings", "../escape/recordings"] {
        assert!(
            validate_storage_grant_path(bad).is_err(),
            "Expected invalid path to be rejected: {bad}"
        );
    }

    #[cfg(unix)]
    {
        let forbidden_unix = [
            "/tmp/../etc/swatch",
            "/",
            "/bin",
            "/boot",
            "/dev",
            "/etc",
            "/etc/swatch",
            "/lib",
            "/proc",
            "/root",
            "/root/recordings",
            "/run",
            "/sbin",
            "/sys",
            "/usr",
            "/usr/local/bin",
            "/var",
            "/var/log",
            "/var/log/swatch",
            "/home",
            "/home/ubuntu",
            "/home/ubuntu/.ssh",
            "/home/ubuntu/.config/swatch",
            "/mnt",
            "/media",
            "/tmp",
        ];
        for bad in forbidden_unix {
            assert!(
                validate_storage_grant_path(bad).is_err(),
                "Expected forbidden Unix path to be rejected: {bad}"
            );
        }

        let allowed_unix = [
            "/home/ubuntu/recordings",
            "/mnt/hdd1/cam",
            "/var/lib/swatch/recordings",
        ];
        for ok in allowed_unix {
            assert!(
                validate_storage_grant_path(ok).is_ok(),
                "Expected safe Unix path to be accepted: {ok}"
            );
        }
    }

    let tmp = TempDir::new().unwrap();
    let sub = tmp.path().join("cam_recordings");
    assert!(validate_storage_grant_path(&sub.to_string_lossy()).is_ok());
}

#[tokio::test]
async fn storage_api_create_set_default_and_browse_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let pool = Arc::new(SqlitePool::open(&data_dir).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, &data_dir, 8080)
        .await
        .unwrap();
    let jwt_secret = boot.jwt_secret.clone();
    let state = AppState::from_bootstrap(
        data_dir.clone(),
        pool.clone(),
        writer.clone(),
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();
    let router = build_router(state.clone());
    InstallManifest::new("test", 8080, &data_dir)
        .save_atomic()
        .unwrap();

    let admin_jwt = create_jwt(&jwt_secret, 1, "admin", "admin", 3600).unwrap();

    let initial_vol_id: i64 = pool
        .read(|conn| {
            conn.query_row(
                "SELECT id FROM storage_volumes ORDER BY is_default DESC, id ASC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let viewer_id = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(\
                 uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, \
                 ingest_engine, main_rtsp_url, sub_rtsp_url, snapshot_url, onvif_xaddr, ptz_xaddr, \
                 events_xaddr, onvif_events_enabled, sync_time_onvif, rtsp_transport, record_mode, \
                 record_schedule_json, record_stream, detect_source, pre_record_secs, post_record_secs, \
                 storage_volume_id, rotate_offset_sec, has_ptz, has_audio, has_two_way_audio, \
                 enabled, status, created_at) \
                 VALUES('cam-uuid-1', 'Gate Cam', '192.168.1.50', 80, 554, 'Generic', '', 'admin', '', \
                 'retina', 'rtsp://192.168.1.50:554/stream1', NULL, NULL, NULL, NULL, NULL, 0, 0, \
                 'auto', 'always', '{}', 'main', 'onvif', 5, 10, ?1, 0, 0, 0, 0, 0, 'offline', 1000)",
                params![initial_vol_id],
            )?;
            conn.execute(
                "INSERT INTO users(username, password_hash, role, is_active, created_at) \
                 VALUES('viewer', 'unused-hash', 'viewer', 1, 1000)",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();
    let viewer_jwt = create_jwt(&jwt_secret, viewer_id, "viewer", "viewer", 3600).unwrap();

    let vol2_path = tmp.path().join("hdd2_recordings");
    let (st, created) = send_json(
        &router,
        Method::POST,
        "/api/v1/storage/volumes",
        &admin_jwt,
        Some(json!({
            "name": "HDD 2",
            "mount_path": vol2_path.to_string_lossy(),
            "min_free_percent": 10.0,
            "is_default": true,
            "apply_to_existing_cameras": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "create volume failed: {created}");
    let vol2_id = created["data"]["id"].as_i64().unwrap();
    assert!(created["data"]["is_default"].as_bool().unwrap());
    assert!(vol2_path.join(".swatch_volume_meta").exists());
    let manifest = InstallManifest::load_or_none(&data_dir).unwrap().unwrap();
    let manifest_default = manifest
        .storage_volumes
        .iter()
        .find(|v| v.is_default)
        .unwrap();
    assert!(manifest_default.mount_path.ends_with("hdd2_recordings"));

    let cam_vol: i64 = pool
        .read(|c| {
            c.query_row(
                "SELECT storage_volume_id FROM cameras WHERE uuid = 'cam-uuid-1'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(cam_vol, vol2_id);

    let (st, switched) = send_json(
        &router,
        Method::PUT,
        &format!("/api/v1/storage/volumes/{initial_vol_id}/default"),
        &admin_jwt,
        Some(json!({ "apply_to_existing_cameras": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "set default failed: {switched}");
    assert_eq!(switched["data"]["updated_cameras"].as_u64().unwrap(), 1);
    let manifest = InstallManifest::load_or_none(&data_dir).unwrap().unwrap();
    let manifest_default = manifest
        .storage_volumes
        .iter()
        .find(|v| v.is_default)
        .unwrap();
    assert!(manifest_default.mount_path.ends_with("data/recordings"));
    assert_eq!(
        manifest
            .storage_volumes
            .iter()
            .filter(|v| v.is_default)
            .count(),
        1
    );
    let cam_vol_after: i64 = pool
        .read(|c| {
            c.query_row(
                "SELECT storage_volume_id FROM cameras WHERE uuid = 'cam-uuid-1'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(cam_vol_after, initial_vol_id);

    let setting_def: String = pool
        .read(|c| {
            c.query_row(
                "SELECT value FROM settings WHERE key = 'default_storage_volume_id'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(setting_def, initial_vol_id.to_string());

    let encoded_tmp = encode_uri_component(&tmp.path().to_string_lossy());
    let (st, browse_ok) = send_json(
        &router,
        Method::GET,
        &format!("/api/v1/storage/browse?path={encoded_tmp}"),
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "browse failed: {browse_ok}");
    assert!(
        !browse_ok["data"]["suggested_roots"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        browse_ok["data"]["directories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"] == "hdd2_recordings")
    );

    let (st_viewer, _) = send_json(
        &router,
        Method::GET,
        "/api/v1/storage/browse",
        &viewer_jwt,
        None,
    )
    .await;
    assert_eq!(st_viewer, StatusCode::FORBIDDEN);

    let (st_etc, _) = send_json(
        &router,
        Method::GET,
        "/api/v1/storage/browse?path=/etc",
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(st_etc, StatusCode::FORBIDDEN);

    writer.shutdown().await;
}

#[tokio::test]
async fn cli_storage_management_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let ext_vol = tmp.path().join("nas_rec");

    let parsed_add = parse_cli_invocation_with_tty(
        &[
            "sw".into(),
            "storage".into(),
            "add".into(),
            ext_vol.to_string_lossy().to_string(),
            "--name".into(),
            "NAS Archive".into(),
            "--default".into(),
            "--apply-cameras".into(),
            "--data-dir".into(),
            data_dir.to_string_lossy().to_string(),
        ],
        false,
    )
    .unwrap();
    assert!(matches!(
        parsed_add.cmd,
        CliCommand::StorageAdd(CliStorageAddArgs {
            set_default: true,
            apply_cameras: true,
            ..
        })
    ));
    assert_eq!(parsed_add.data_dir, data_dir);

    let parsed_def = parse_cli_invocation_with_tty(
        &[
            "sw".into(),
            "storage".into(),
            "set-default".into(),
            "2".into(),
            "--apply-cameras".into(),
        ],
        false,
    )
    .unwrap();
    assert!(matches!(
        parsed_def.cmd,
        CliCommand::StorageSetDefault {
            apply_cameras: true,
            ..
        }
    ));

    let parsed_grant = parse_cli_invocation_with_tty(
        &[
            "sw".into(),
            "storage".into(),
            "grant".into(),
            "/mnt/hdd1/rec".into(),
        ],
        false,
    )
    .unwrap();
    assert!(matches!(parsed_grant.cmd, CliCommand::StorageGrant { .. }));

    let parsed_uninst = parse_cli_invocation_with_tty(
        &[
            "sw".into(),
            "uninstall".into(),
            "--delete-videos".into(),
            "-y".into(),
        ],
        false,
    )
    .unwrap();
    assert!(parsed_uninst.assume_yes);
    assert!(matches!(
        parsed_uninst.cmd,
        CliCommand::Uninstall(UninstallOptions {
            purge_videos: true,
            ..
        })
    ));

    let added = add_storage_structured(
        &data_dir,
        CliStorageAddArgs {
            path: ext_vol.to_string_lossy().to_string(),
            name: Some("NAS Archive".to_string()),
            set_default: true,
            apply_cameras: true,
        },
    )
    .await
    .unwrap();
    assert!(added.is_default);
    assert!(ext_vol.join(".swatch_volume_meta").exists());

    let ls_json = run_storage_ls_command(&data_dir, true).unwrap();
    let ls_val: Value = serde_json::from_str(&ls_json).unwrap();
    assert_eq!(ls_val["schema_version"], "1.0");
    let arr = ls_val["volumes"].as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert!(arr[0]["is_default"].as_bool().unwrap());
    assert_eq!(arr[0]["name"], "NAS Archive");

    let ls_table = run_storage_ls_command(&data_dir, false).unwrap();
    assert!(ls_table.contains("DEFAULT"));

    let switched = set_default_storage_structured(&data_dir, "1", true)
        .await
        .unwrap();
    assert_eq!(switched.id, 1);
    let rows = query_storage_rows(&data_dir).unwrap();
    assert!(rows.iter().find(|r| r.id == 1).unwrap().is_default);
    assert!(!rows.iter().find(|r| r.id == added.id).unwrap().is_default);
}

struct SandboxLayout {
    paths: UninstallPaths,
    service_file: std::path::PathBuf,
    service_dropin_dir: std::path::PathBuf,
    sudoers_file: std::path::PathBuf,
    bin_swatch: std::path::PathBuf,
    bin_sw: std::path::PathBuf,
    bin_swatch_bak: std::path::PathBuf,
    bin_swatch_new: std::path::PathBuf,
    data_dir: std::path::PathBuf,
    log_dir: std::path::PathBuf,
}

fn seed_sandbox_system_files(root: &std::path::Path) -> SandboxLayout {
    let data_dir = root.join("var/lib/swatch");
    let log_dir = root.join("var/log/swatch");
    let service_file = root.join("etc/systemd/system/swatch.service");
    let sudoers_file = root.join("etc/sudoers.d/swatch-storage");
    let bin_swatch = root.join("usr/local/bin/swatch");
    let mut manifest = InstallManifest::new("test", 8080, &data_dir);
    manifest.paths = ManifestPaths {
        binary_path: bin_swatch.clone(),
        prev_binary_path: root.join("usr/local/bin/swatch.prev"),
        symlink_path: root.join("usr/local/bin/sw"),
        systemd_units: vec![service_file.clone()],
        legacy_cleanup_paths: vec![sudoers_file.clone()],
        data_dir: data_dir.clone(),
        staged_update_dir: data_dir.join("staged"),
        config_backups_dir: data_dir.join("backups"),
        log_dir: log_dir.clone(),
        lock_files: Vec::new(),
    };
    let layout = SandboxLayout {
        paths: UninstallPaths::from_manifest(manifest, false, true),
        service_dropin_dir: root.join("etc/systemd/system/swatch.service.d"),
        bin_sw: root.join("usr/local/bin/sw"),
        bin_swatch_bak: root.join("usr/local/bin/swatch.bak"),
        bin_swatch_new: root.join("usr/local/bin/swatch.new"),
        service_file,
        sudoers_file,
        bin_swatch,
        data_dir,
        log_dir,
    };
    fs::create_dir_all(layout.service_file.parent().unwrap()).unwrap();
    fs::create_dir_all(&layout.service_dropin_dir).unwrap();
    fs::create_dir_all(layout.sudoers_file.parent().unwrap()).unwrap();
    fs::create_dir_all(layout.bin_swatch.parent().unwrap()).unwrap();
    fs::create_dir_all(&layout.data_dir).unwrap();
    fs::create_dir_all(&layout.log_dir).unwrap();

    fs::write(&layout.service_file, b"[Unit]").unwrap();
    fs::write(layout.service_dropin_dir.join("storage.conf"), b"[Service]").unwrap();
    fs::write(
        &layout.sudoers_file,
        b"swatch ALL=(root) NOPASSWD: /usr/local/bin/swatch storage grant *\n",
    )
    .unwrap();
    fs::write(&layout.bin_swatch, b"swatch").unwrap();
    fs::write(&layout.bin_sw, b"sw").unwrap();
    fs::write(&layout.bin_swatch_bak, b"bak").unwrap();
    fs::write(&layout.bin_swatch_new, b"new").unwrap();
    fs::write(layout.log_dir.join("swatch.log"), b"log").unwrap();
    fs::write(layout.data_dir.join("swatch.log.1"), b"rotated").unwrap();
    fs::write(layout.data_dir.join("swatch.db.pre-update.bak"), b"bak").unwrap();
    fs::create_dir_all(layout.data_dir.join("backups")).unwrap();
    fs::create_dir_all(layout.data_dir.join("recordings")).unwrap();
    layout
}

#[tokio::test]
async fn clean_uninstall_sandbox_covers_zero_video_keep_video_and_safe_external_purge() {
    {
        let sb = TempDir::new().unwrap();
        let layout = seed_sandbox_system_files(sb.path());
        let pool = Arc::new(SqlitePool::open(&layout.data_dir).unwrap());
        let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
        let _ = bootstrap_system(&pool, &writer, &layout.data_dir, 8080)
            .await
            .unwrap();
        writer.shutdown().await;
        drop(pool);

        let inspected = inspect_uninstall_videos(&layout.paths);
        assert_eq!(inspected.video_count, 0);

        let out = run_uninstall_with_paths(&layout.paths, true, true, false).unwrap();
        assert!(out.uninstalled);
        assert_eq!(out.video_files_found, 0);
        assert!(!out.videos_deleted);
        assert!(out.preserved_video_dirs.is_empty());
        assert!(out.kept_groups.is_empty());
        assert!(!layout.service_file.exists());
        assert!(!layout.service_dropin_dir.exists());
        assert!(!layout.sudoers_file.exists());
        assert!(!layout.bin_swatch.exists());
        assert!(!layout.bin_sw.exists());
        assert!(!layout.bin_swatch_bak.exists());
        assert!(!layout.bin_swatch_new.exists());
        assert!(!layout.log_dir.exists());
        assert!(
            !layout.data_dir.exists(),
            "purge-all must wipe data_dir 100%"
        );
    }

    {
        let sb = TempDir::new().unwrap();
        let layout = seed_sandbox_system_files(sb.path());
        let pool = Arc::new(SqlitePool::open(&layout.data_dir).unwrap());
        let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
        let _ = bootstrap_system(&pool, &writer, &layout.data_dir, 8080)
            .await
            .unwrap();
        writer.shutdown().await;
        drop(pool);

        let out = run_uninstall_with_paths(&layout.paths, false, true, false).unwrap();
        assert!(out.uninstalled);
        assert!(!layout.service_file.exists());
        assert!(!layout.bin_swatch.exists());
        assert!(
            layout.data_dir.join("swatch.db").exists(),
            "--yes alone must keep the database"
        );
        assert!(
            layout.log_dir.join("swatch.log").exists(),
            "--yes alone must keep logs"
        );
        assert!(out.preserved_db);
        assert!(out.kept_groups.iter().any(|g| g == "db"));
    }

    {
        let sb = TempDir::new().unwrap();
        let layout = seed_sandbox_system_files(sb.path());
        let ext_vol = sb.path().join("mnt_external_hdd/swatch_rec");

        let _ = add_storage_structured(
            &layout.data_dir,
            CliStorageAddArgs {
                path: ext_vol.to_string_lossy().to_string(),
                name: Some("External HDD".to_string()),
                set_default: true,
                apply_cameras: false,
            },
        )
        .await
        .unwrap();

        let int_clip = layout.data_dir.join("recordings/cam_1/clip_internal.mp4");
        let ext_clip = ext_vol.join("cam_2/clip_external.mp4");
        fs::create_dir_all(int_clip.parent().unwrap()).unwrap();
        fs::create_dir_all(ext_clip.parent().unwrap()).unwrap();
        fs::write(&int_clip, b"internal-video-bytes").unwrap();
        fs::write(&ext_clip, b"external-video-bytes").unwrap();

        let out = run_uninstall_with_paths(&layout.paths, false, true, false).unwrap();
        assert_eq!(out.video_files_found, 2);
        assert!(!out.videos_deleted);
        assert_eq!(out.preserved_video_dirs.len(), 2);

        assert!(!layout.service_file.exists());
        assert!(!layout.sudoers_file.exists());
        assert!(layout.data_dir.join("swatch.db").exists());
        assert!(ext_vol.join(".swatch_volume_meta").exists());
        assert!(int_clip.exists());
        assert!(ext_clip.exists());
    }

    {
        let sb = TempDir::new().unwrap();
        let layout = seed_sandbox_system_files(sb.path());
        let ext_shared = sb.path().join("home_user_shared/media_folder");

        let _ = add_storage_structured(
            &layout.data_dir,
            CliStorageAddArgs {
                path: ext_shared.to_string_lossy().to_string(),
                name: Some("Shared Folder".to_string()),
                set_default: true,
                apply_cameras: false,
            },
        )
        .await
        .unwrap();

        let swatch_clip1 = ext_shared.join("cam_1/2026-11-29/seg1.mp4");
        let swatch_clip2 =
            ext_shared.join("11111111-2222-3333-4444-555555555555/2026-11-29/seg2.m4s");
        let personal_note = ext_shared.join("notes.txt");
        let personal_photo = ext_shared.join("family/photo.jpg");
        let personal_movie = ext_shared.join("family/birthday.mp4");

        for f in [
            &swatch_clip1,
            &swatch_clip2,
            &personal_photo,
            &personal_movie,
        ] {
            fs::create_dir_all(f.parent().unwrap()).unwrap();
        }
        fs::write(&swatch_clip1, b"swatch-mp4").unwrap();
        fs::write(&swatch_clip2, b"swatch-m4s").unwrap();
        fs::write(&personal_note, b"keep my notes").unwrap();
        fs::write(&personal_photo, b"keep my family photo").unwrap();
        fs::write(&personal_movie, b"keep my family movie").unwrap();

        let out = run_uninstall_with_paths(&layout.paths, true, true, false).unwrap();
        assert_eq!(out.video_files_found, 2);
        assert!(out.videos_deleted);

        assert!(!swatch_clip1.exists());
        assert!(!swatch_clip2.exists());
        assert!(!ext_shared.join(".swatch_volume_meta").exists());
        assert!(!ext_shared.join("cam_1").exists());
        assert!(!layout.data_dir.exists());

        assert!(personal_note.exists());
        assert!(personal_photo.exists());
        assert!(personal_movie.exists());
        assert_eq!(PathBuf::from(&personal_note), ext_shared.join("notes.txt"));
    }
}
