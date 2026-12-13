use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use swatch::app_state::AppState;
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::modules::storage::block_device_inspector::{
    build_mount_hint_command, parse_lsblk_json, shell_single_quote,
};
use swatch::utils::api_response::{
    ERR_AUTH_ADMIN_REQUIRED, ERR_STORAGE_DEVICE_DISCONNECTED, ERR_STORAGE_FOLDER_NAME_INVALID,
};
use swatch::utils::crypto_helper::create_jwt;
use tempfile::TempDir;
use tower::ServiceExt;

async fn build_test_app() -> (TempDir, AppState, axum::Router, String, String) {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let hw = HardwareProfile::detect();
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18088)
        .await
        .unwrap();
    let state = AppState::from_bootstrap(dir.path().to_path_buf(), pool, writer, boot, hw).unwrap();
    let admin_jwt = create_jwt(&state.jwt_secret, 1, "admin", "admin", 3600).unwrap();
    let viewer_id = state
        .writer
        .exec_immediate(|conn| {
            conn.execute(
                "INSERT INTO users(username, password_hash, role, is_active, created_at) \
                 VALUES('viewer', 'unused-hash', 'viewer', 1, 1000)",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();
    let viewer_jwt = create_jwt(&state.jwt_secret, viewer_id, "viewer", "viewer", 3600).unwrap();
    let app = swatch::build_router(state.clone());
    (dir, state, app, admin_jwt, viewer_jwt)
}

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "Response is not valid JSON: {e}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

#[test]
fn lsblk_json_parses_mounted_unmounted_spaces_and_mount_hints() {
    let fixture = r#"{
      "blockdevices": [
        {
          "name": "nvme0n1",
          "path": "/dev/nvme0n1",
          "type": "disk",
          "rm": false,
          "hotplug": false,
          "tran": "nvme",
          "size": 256060514304,
          "children": [
            {
              "name": "nvme0n1p1",
              "path": "/dev/nvme0n1p1",
              "type": "part",
              "fstype": "ext4",
              "label": "UBUNTU_OS",
              "mountpoints": ["/"],
              "size": 250000000000,
              "rm": false,
              "hotplug": false
            }
          ]
        },
        {
          "name": "sdb",
          "path": "/dev/sdb",
          "type": "disk",
          "rm": true,
          "hotplug": true,
          "tran": "usb",
          "size": 1000204886016,
          "children": [
            {
              "name": "sdb1",
              "path": "/dev/sdb1",
              "type": "part",
              "fstype": "exfat",
              "label": "CAM DRIVE",
              "mountpoints": ["/mnt/My Drive"],
              "size": 1000000000000,
              "rm": true,
              "hotplug": true
            }
          ]
        },
        {
          "name": "sdc",
          "path": "/dev/sdc",
          "type": "disk",
          "rm": true,
          "hotplug": true,
          "tran": "usb",
          "size": 2000398934016,
          "children": [
            {
              "name": "sdc1",
              "path": "/dev/sdc1",
              "type": "part",
              "fstype": "ext4",
              "label": "NVR Backup 2TB",
              "mountpoints": [null],
              "size": 2000000000000,
              "rm": true,
              "hotplug": true
            },
            {
              "name": "sdc2",
              "path": "/dev/sdc2",
              "type": "part",
              "fstype": null,
              "label": null,
              "mountpoints": [],
              "size": 398934016,
              "rm": true,
              "hotplug": true
            }
          ]
        }
      ]
    }"#;

    let snap = parse_lsblk_json(fixture).expect("valid lsblk JSON fixture");
    assert_eq!(snap.mounted.len(), 2);

    let os_root = snap
        .mounted
        .iter()
        .find(|m| m.mount_point == "/")
        .expect("root mount present");
    assert!(!os_root.is_external);
    assert_eq!(os_root.filesystem_type.as_deref(), Some("ext4"));

    let usb_mounted = snap
        .mounted
        .iter()
        .find(|m| m.mount_point == "/mnt/My Drive")
        .expect("mounted external USB with spaces present");
    assert!(usb_mounted.is_external);
    assert_eq!(usb_mounted.filesystem_type.as_deref(), Some("exfat"));
    assert_eq!(usb_mounted.label.as_deref(), Some("CAM DRIVE"));
    assert_eq!(usb_mounted.transport.as_deref(), Some("usb"));

    assert_eq!(snap.unmounted_external.len(), 2);
    let formatted_unmounted = snap
        .unmounted_external
        .iter()
        .find(|u| u.device_path == "/dev/sdc1")
        .expect("formatted unmounted partition");
    assert!(formatted_unmounted.is_external);
    assert_eq!(formatted_unmounted.filesystem_type.as_deref(), Some("ext4"));
    assert_eq!(formatted_unmounted.label.as_deref(), Some("NVR Backup 2TB"));
    let mount_cmd = formatted_unmounted
        .mount_hint_command
        .as_deref()
        .expect("formatted unmounted partition has mount hint");
    assert!(mount_cmd.contains("sudo mkdir -p "));
    assert!(mount_cmd.contains("sudo mount '/dev/sdc1' "));
    assert!(mount_cmd.contains("'/mnt/NVR_Backup_2TB'"));

    let unformatted = snap
        .unmounted_external
        .iter()
        .find(|u| u.device_path == "/dev/sdc2")
        .expect("unformatted unmounted partition");
    assert!(unformatted.mount_hint_command.is_none());

    // Shell single-quote escaping safety against spaces, quotes, and command substitution
    assert_eq!(
        shell_single_quote("/mnt/My Drive/$(rm -rf /)"),
        "'/mnt/My Drive/$(rm -rf /)'"
    );
    assert_eq!(shell_single_quote("/mnt/O'Brien"), "'/mnt/O'\\''Brien'");
    assert!(
        build_mount_hint_command("/dev/sde1", "sde1", Some("My Drive"), Some("ext4")).is_some()
    );
    assert!(build_mount_hint_command("/dev/sde1", "sde1", None, None).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mkdir_creates_subfolder_with_spaces_idempotent_and_rejects_invalid_or_non_admin() {
    let (_dir, state, app, admin_jwt, viewer_jwt) = build_test_app().await;
    let base_temp = TempDir::new().unwrap();
    let parent_with_spaces = base_temp.path().join("My External Drive");
    fs::create_dir_all(&parent_with_spaces).unwrap();

    // 1. Non-admin viewer is rejected with 403 ERR_AUTH_ADMIN_REQUIRED
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/storage/mkdir")
                .header("authorization", format!("Bearer {viewer_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "parent_path": parent_with_spaces.to_string_lossy(),
                        "folder_name": "Camera 01"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body = read_json(resp).await;
    assert_eq!(body["code"], ERR_AUTH_ADMIN_REQUIRED);

    // 2. Invalid folder names are rejected with 400 ERR_STORAGE_FOLDER_NAME_INVALID
    for bad_name in ["", "   ", "../escape", "sub/dir", "sub\\dir", "."] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/storage/mkdir")
                    .header("authorization", format!("Bearer {admin_jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "parent_path": parent_with_spaces.to_string_lossy(),
                            "folder_name": bad_name
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "bad folder name should fail: {bad_name:?}"
        );
        let body = read_json(resp).await;
        assert_eq!(body["code"], ERR_STORAGE_FOLDER_NAME_INVALID);
    }

    // 3. Valid folder name with spaces succeeds and creates directory on disk
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/storage/mkdir")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "parent_path": parent_with_spaces.to_string_lossy(),
                        "folder_name": "Camera San Truoc"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_json(resp).await;
    assert_eq!(body["success"], true);
    assert_eq!(body["data"]["created"], true);
    let created_path = body["data"]["entry"]["path"].as_str().unwrap().to_string();
    assert!(created_path.ends_with("My External Drive/Camera San Truoc"));
    assert_eq!(body["data"]["entry"]["writable"], true);
    assert!(std::path::Path::new(&created_path).is_dir());

    // 4. Second call with the same folder name is idempotent (created: false)
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/storage/mkdir")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "parent_path": parent_with_spaces.to_string_lossy(),
                        "folder_name": "Camera San Truoc"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_json(resp).await;
    assert_eq!(body["data"]["created"], false);

    // 5. Creating a storage volume on that path with spaces succeeds and lists diagnostic metadata
    let dev_id = body["data"]["entry"]["dev_id"].as_u64();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/storage/volumes")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "name": "Cam San Truoc",
                        "mount_path": created_path,
                        "min_free_percent": 10.0,
                        "is_default": false,
                        "expected_dev_id": dev_id
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/storage/volumes")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_body = read_json(list_resp).await;
    let vols = list_body["data"].as_array().unwrap();
    let created_vol = vols
        .iter()
        .find(|v| v["name"] == "Cam San Truoc")
        .expect("newly created volume in list");
    assert_eq!(created_vol["mount_path"], created_path);
    assert_eq!(created_vol["writable"], true);
    assert!(created_vol["on_os_disk"].is_boolean());
    assert!(created_vol["near_full"].is_boolean());
    assert!(created_vol["is_external"].is_boolean());

    state.writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permission_denied_with_spaces_and_mid_operation_unplug_are_handled_safely() {
    let (_dir, state, app, admin_jwt, _viewer_jwt) = build_test_app().await;
    let base_temp = TempDir::new().unwrap();

    // 1. Read-only directory with spaces returns 403 STORAGE_PERMISSION_REQUIRED with POSIX single-quoted grant_command
    if !is_root() {
        let locked_dir = base_temp.path().join("Locked Drive");
        fs::create_dir_all(&locked_dir).unwrap();
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o555)).unwrap();

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/storage/mkdir")
                    .header("authorization", format!("Bearer {admin_jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "parent_path": locked_dir.to_string_lossy(),
                            "folder_name": "Sub Folder"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = read_json(resp).await;
        assert_eq!(body["code"], "STORAGE_PERMISSION_REQUIRED");
        let expected_target = locked_dir.join("Sub Folder");
        let expected_grant = format!("sudo swatch storage grant '{}'", expected_target.display());
        assert_eq!(body["grant_command"], expected_grant);
        assert_eq!(
            body["params"]["path"],
            expected_target.to_string_lossy().as_ref()
        );
    }

    // 2. Mid-operation unplug: vanished path on browse returns 409 ERR_STORAGE_DEVICE_DISCONNECTED
    let vanished_dir = base_temp.path().join("Unplugged USB Drive");
    fs::create_dir_all(&vanished_dir).unwrap();
    fs::remove_dir_all(&vanished_dir).unwrap();

    let encoded_path =
        url::form_urlencoded::byte_serialize(vanished_dir.to_string_lossy().as_bytes())
            .collect::<String>();
    let browse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/storage/browse?path={encoded_path}"))
                .header("authorization", format!("Bearer {admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(browse_resp.status(), StatusCode::CONFLICT);
    let browse_body = read_json(browse_resp).await;
    assert_eq!(browse_body["code"], ERR_STORAGE_DEVICE_DISCONNECTED);

    // 3. Vanished parent on mkdir returns 409 ERR_STORAGE_DEVICE_DISCONNECTED and does NOT recreate parent
    let mkdir_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/storage/mkdir")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "parent_path": vanished_dir.to_string_lossy(),
                        "folder_name": "Should Not Exist"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mkdir_resp.status(), StatusCode::CONFLICT);
    let mkdir_body = read_json(mkdir_resp).await;
    assert_eq!(mkdir_body["code"], ERR_STORAGE_DEVICE_DISCONNECTED);
    assert!(
        !vanished_dir.exists(),
        "vanished parent directory must never be recreated on root filesystem"
    );

    // 4. Mismatched expected_dev_id (simulating mount disappearing back to parent dev) blocks both mkdir and volume create with 409
    let live_dir = base_temp.path().join("Mounted Sim");
    fs::create_dir_all(&live_dir).unwrap();
    let bogus_dev_id: u64 = 999_999_999;

    let mkdir_mismatch = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/storage/mkdir")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "parent_path": live_dir.to_string_lossy(),
                        "folder_name": "Ghost Folder",
                        "expected_dev_id": bogus_dev_id
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mkdir_mismatch.status(), StatusCode::CONFLICT);
    let mismatch_body = read_json(mkdir_mismatch).await;
    assert_eq!(mismatch_body["code"], ERR_STORAGE_DEVICE_DISCONNECTED);
    assert!(!live_dir.join("Ghost Folder").exists());

    let create_mismatch = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/storage/volumes")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "name": "Ghost Volume",
                        "mount_path": live_dir.to_string_lossy(),
                        "min_free_percent": 10.0,
                        "is_default": false,
                        "expected_dev_id": bogus_dev_id
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_mismatch.status(), StatusCode::CONFLICT);
    let create_mismatch_body = read_json(create_mismatch).await;
    assert_eq!(
        create_mismatch_body["code"],
        ERR_STORAGE_DEVICE_DISCONNECTED
    );
    assert!(!live_dir.join(".swatch_volume_meta").exists());

    state.writer.shutdown().await;
}
