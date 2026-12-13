use std::fs;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use rusqlite::params;
use serde_json::Value;
use swatch::app_state::AppState;
use swatch::build_router;
use swatch::cli::cli_runner::{
    CliCommand, UNINSTALL_SANDBOX_ENV, check_admin_root_privilege_with_euid,
    parse_cli_invocation_with_tty,
};
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::{SqlitePool, select_pool_tier_for_ram_mb};
use swatch::events::event_bus::EventBus;
use swatch::modules::ingest::media_packet::{
    MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use swatch::modules::storage::micro_fmp4_writer::{
    MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig,
};
use swatch::modules::storage::recording_io_worker::RecordingIoWorker;
use swatch::utils::cli_table::format_table;
use tempfile::TempDir;

fn synthetic_h264_codec() -> StreamCodecInfo {
    let mut avc1 = Vec::new();
    let sample_entry_body = [0u8; 78];
    let total_len = (8 + sample_entry_body.len()) as u32;
    avc1.extend_from_slice(&total_len.to_be_bytes());
    avc1.extend_from_slice(b"avc1");
    avc1.extend_from_slice(&sample_entry_body);
    StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 1280,
        height: 720,
        fps: 25,
        video_sample_entry: avc1,
        pixel_aspect_ratio: None,
        param_fingerprint: b"h264:test-v14".to_vec(),
        audio_codec: None,
        audio_sample_rate: 0,
        audio_channels: 0,
        audio_sample_entry: None,
    }
}

fn synthetic_video_packet(
    codec: &StreamCodecInfo,
    seq: i64,
    wall_clock_ms: i64,
    is_keyframe: bool,
) -> Arc<MediaPacket> {
    let nal = if is_keyframe {
        vec![0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]
    } else {
        vec![0, 0, 0, 4, 0x41, 0x9A, 0x22, 0x11]
    };
    Arc::new(MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(nal),
        pts_90k: seq * 3_600,
        dts_90k: seq * 3_600,
        duration_90k: 3_600,
        wall_clock_ms,
        is_keyframe,
        codec_info: if is_keyframe {
            Some(Arc::new(codec.clone()))
        } else {
            None
        },
        session_epoch: 1,
        rtp_loss: 0,
    })
}

#[test]
fn sqlite_pool_scales_readers_and_cache_by_physical_ram() {
    assert_eq!(select_pool_tier_for_ram_mb(512), (2, -2000));
    assert_eq!(select_pool_tier_for_ram_mb(1024), (2, -2000));
    assert_eq!(select_pool_tier_for_ram_mb(1025), (4, -8000));
    assert_eq!(select_pool_tier_for_ram_mb(8192), (4, -8000));

    let low_dir = TempDir::new().unwrap();
    let low_pool = SqlitePool::open_with_ram_mb(low_dir.path(), 1024).unwrap();
    assert_eq!(low_pool.reader_count(), 2);
    assert_eq!(low_pool.cache_size_kib(), -2000);
    let low_pragma: i64 = low_pool
        .read(|c| Ok(c.query_row("PRAGMA cache_size;", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(low_pragma, -2000);

    let high_dir = TempDir::new().unwrap();
    let high_pool = SqlitePool::open_with_ram_mb(high_dir.path(), 4096).unwrap();
    assert_eq!(high_pool.reader_count(), 4);
    assert_eq!(high_pool.cache_size_kib(), -8000);
    let high_pragma: i64 = high_pool
        .read(|c| Ok(c.query_row("PRAGMA cache_size;", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(high_pragma, -8000);
}

#[tokio::test]
async fn hardware_profile_background_cache_and_refresh() {
    let snap1 = HardwareProfile::cached();
    assert!(snap1.cpu_cores >= 1);
    assert!(snap1.worker_concurrency_cap >= 1);
    let snap2 = HardwareProfile::refresh_cache();
    assert_eq!(snap1.cpu_cores, snap2.cpu_cores);
    assert!(snap2.ram_free_pct >= 0.0 && snap2.ram_free_pct <= 100.0);
}

#[tokio::test]
async fn recording_io_worker_isolated_backpressure_safety_paused_and_graceful_finalize() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open_with_ram_mb(dir.path(), 1024).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
        .await
        .unwrap();
    let event_bus = EventBus::new(64);

    let (vol_id, vol_uuid, vol_path): (i64, String, String) = writer
        .exec_immediate(|conn| {
            conn.execute(
                "UPDATE storage_volumes SET min_free_percent = 0.0, reserved_free_bytes = 0",
                [],
            )?;
            let row = conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            Ok(row)
        })
        .await
        .unwrap();

    let cam_id: i64 = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                 VALUES('cam-v14-uuid', 'Cam V14', '10.20.30.10', 'rtsp://10.20.30.10:554/stream1', ?1, 1700000000000)",
                params![vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let cam_cfg = WriterCameraConfig {
        camera_id: cam_id,
        camera_uuid: "cam-v14-uuid".to_string(),
        stream_type: "main".to_string(),
        record_mode: "always".to_string(),
        record_schedule_json: "{}".to_string(),
        rotate_secs: 60,
        rotate_offset_sec: 0,
    };
    let vol_cfg = WriterVolumeConfig {
        volume_id: vol_id,
        volume_uuid: vol_uuid.clone(),
        mount_path: std::path::PathBuf::from(&vol_path),
        min_free_percent: 0.0,
        reserved_free_bytes: 0,
    };

    let fmp4_writer = MicroFmp4Writer::new(
        pool.clone(),
        writer.clone(),
        event_bus.clone(),
        boot.db_uuid.clone(),
        cam_cfg.clone(),
        vol_cfg,
    );

    let mut io_worker = RecordingIoWorker::start_with_delay_for_test(
        fmp4_writer,
        4,
        Some(Duration::from_millis(35)),
    );
    let codec = synthetic_h264_codec();
    let base_ms = 1_700_000_000_000i64;

    let started = Instant::now();
    for i in 0..30i64 {
        let pkt = synthetic_video_packet(&codec, i, base_ms + i * 40, i % 10 == 0);
        let _ = io_worker.try_enqueue_packet(pkt);
    }
    let enqueue_elapsed = started.elapsed();
    assert!(
        enqueue_elapsed < Duration::from_millis(50),
        "Tokio ingest loop blocked by slow disk I/O: {:?}",
        enqueue_elapsed
    );
    assert!(
        io_worker.dropped_packets() > 0,
        "Expected bounded queue backpressure to drop overflow packets on slow disk"
    );

    tokio::time::sleep(Duration::from_millis(260)).await;
    assert!(io_worker.try_enqueue_packet(synthetic_video_packet(
        &codec,
        50,
        base_ms + 2_000,
        true
    )));
    assert!(io_worker.try_enqueue_packet(synthetic_video_packet(
        &codec,
        51,
        base_ms + 2_040,
        false
    )));

    io_worker.shutdown().await;
    assert!(io_worker.active_segment_id().is_none());

    writer.exec_immediate(|_| Ok(())).await.unwrap();
    let (seg_status, seg_rel, seg_size): (String, String, i64) = pool
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT status, relative_path, size_bytes FROM recording_segments ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .unwrap();
    assert_eq!(seg_status, "completed");
    assert!(seg_size > 100);
    let abs_mp4 = std::path::PathBuf::from(&vol_path).join(&seg_rel);
    let mp4_bytes = fs::read(&abs_mp4).unwrap();
    assert!(mp4_bytes.len() > 100);
    assert_eq!(&mp4_bytes[4..8], b"ftyp");

    writer
        .exec_immediate(|conn| {
            conn.execute("UPDATE storage_volumes SET min_free_percent = 99.9", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let paused_vol_cfg = WriterVolumeConfig {
        volume_id: vol_id,
        volume_uuid: vol_uuid,
        mount_path: std::path::PathBuf::from(&vol_path),
        min_free_percent: 99.9,
        reserved_free_bytes: 0,
    };
    let paused_writer = MicroFmp4Writer::new(
        pool.clone(),
        writer.clone(),
        event_bus,
        boot.db_uuid,
        cam_cfg,
        paused_vol_cfg,
    );
    let mut paused_worker = RecordingIoWorker::start(paused_writer, 16);
    assert!(paused_worker.try_enqueue_packet(synthetic_video_packet(
        &codec,
        100,
        base_ms + 5_000,
        true
    )));
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        paused_worker.is_safety_paused(),
        "Expected RecordingIoWorker to expose safety_paused=true when floor is reached"
    );
    paused_worker.shutdown().await;
    writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_v14_posix_subcommands_clean_stdout_json_non_root_live_sync_and_sandbox_uninstall() {
    let tbl = format_table(
        &["ID", "NAME"],
        &[
            vec!["1".into(), "Tapo C200".into()],
            vec!["2".into(), "Yoosee".into()],
        ],
    );
    assert!(tbl.contains("Tapo C200"));
    assert!(tbl.contains("---"));

    let user_dir = std::path::PathBuf::from("/tmp/swatch_user_owned_dir");
    let system_dir = std::path::PathBuf::from("/var/lib/swatch");
    for read_only_cmd in [
        CliCommand::QuickSummary,
        CliCommand::Status,
        CliCommand::CamLs,
        CliCommand::StorageLs,
        CliCommand::UserLs,
    ] {
        assert!(
            check_admin_root_privilege_with_euid(&read_only_cmd, &user_dir, 1000, true).is_ok(),
            "read-only command with user-owned --data-dir must NOT demand sudo"
        );
        assert!(
            check_admin_root_privilege_with_euid(&read_only_cmd, &system_dir, 1000, true).is_ok(),
            "read-only commands never demand root even on system data dir"
        );
    }
    let passwd_cmd = CliCommand::Passwd {
        username: "admin".into(),
        password: None,
        from_stdin: false,
    };
    assert!(check_admin_root_privilege_with_euid(&passwd_cmd, &user_dir, 1000, true).is_ok());
    let denied =
        check_admin_root_privilege_with_euid(&passwd_cmd, &system_dir, 1000, true).unwrap_err();
    assert_eq!(denied.code, 4);
    assert!(denied.message.contains("sudo sw"));

    let sw_non_tty = parse_cli_invocation_with_tty(&["sw".into()], false).unwrap();
    assert!(matches!(sw_non_tty.cmd, CliCommand::QuickSummary));

    let upd_apply =
        parse_cli_invocation_with_tty(&["sw".into(), "update".into(), "apply".into()], false)
            .unwrap();
    assert!(matches!(
        upd_apply.cmd,
        CliCommand::UpdateApply { no_restart: false }
    ));
    let upd_check =
        parse_cli_invocation_with_tty(&["sw".into(), "update".into(), "check".into()], false)
            .unwrap();
    assert!(matches!(upd_check.cmd, CliCommand::UpdateCheck));

    let data_dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(data_dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live_port = listener.local_addr().unwrap().port();
    let boot = bootstrap_system(&pool, &writer, data_dir.path(), live_port)
        .await
        .unwrap();
    let state = AppState::from_bootstrap(
        data_dir.path().to_path_buf(),
        pool.clone(),
        writer.clone(),
        boot,
        HardwareProfile::cached(),
    )
    .unwrap();
    let app = build_router(state.clone());
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    fs::write(
        data_dir.path().join("swatch.log"),
        "2026-11-29T00:00:00Z INFO swatch: line1\n2026-11-29T00:00:01Z INFO swatch: line2\n",
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_swatch");
    let data_arg = data_dir.path().to_string_lossy().to_string();

    let help_out = Command::new(bin).arg("--help").output().unwrap();
    assert!(help_out.status.success());
    let help_str = String::from_utf8_lossy(&help_out.stdout);
    assert!(help_str.contains("Lệnh:"));
    assert!(help_str.contains("cam"));
    let cam_help = Command::new(bin).args(["cam", "--help"]).output().unwrap();
    assert!(cam_help.status.success());
    assert!(String::from_utf8_lossy(&cam_help.stdout).contains("sw cam add"));

    for sub_args in [
        vec!["status", "--data-dir", &data_arg, "--json"],
        vec!["info", "--data-dir", &data_arg, "--json"],
        vec!["logs", "-n", "10", "--data-dir", &data_arg, "--json"],
        vec!["storage", "ls", "--data-dir", &data_arg, "--json"],
        vec!["cam", "ls", "--data-dir", &data_arg, "--json"],
    ] {
        let out = Command::new(bin).args(&sub_args).output().unwrap();
        assert!(
            out.status.success(),
            "CLI {:?} failed: stderr={}",
            sub_args,
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout_str = String::from_utf8_lossy(&out.stdout);
        if sub_args[0] != "logs" {
            assert!(
                !stdout_str.contains("INFO swatch"),
                "stdout polluted with tracing INFO for {:?}: {stdout_str}",
                sub_args
            );
        }
        let parsed: Value = serde_json::from_str(&stdout_str)
            .unwrap_or_else(|e| panic!("Invalid JSON for {:?}: {e}\n{stdout_str}", sub_args));
        assert!(parsed.is_object() || parsed.is_array());
    }

    let status_txt = Command::new(bin)
        .args(["status", "--data-dir", &data_arg])
        .output()
        .unwrap();
    assert!(status_txt.status.success());
    let status_str = String::from_utf8_lossy(&status_txt.stdout);
    assert_eq!(status_str.lines().count(), 5);
    assert!(status_str.contains("Systemd Unit:"));
    assert!(status_str.contains(&live_port.to_string()));

    let add_out = Command::new(bin)
        .args([
            "cam",
            "add",
            "rtsp://192.168.55.10:554/stream1",
            "-u",
            "admin",
            "-p",
            "secret123",
            "--name",
            "Front Gate",
            "--record-stream",
            "main",
            "--data-dir",
            &data_arg,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        add_out.status.success(),
        "cam add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let added: Value = serde_json::from_slice(&add_out.stdout).unwrap();
    assert_eq!(added["name"], "Front Gate");
    assert_eq!(added["daemon_synced"], true);
    let cam_id = added["id"].as_i64().unwrap();
    assert!(cam_id > 0);

    let ls_out = Command::new(bin)
        .args(["cam", "ls", "--data-dir", &data_arg, "--json"])
        .output()
        .unwrap();
    assert!(ls_out.status.success());
    let cams: Value = serde_json::from_slice(&ls_out.stdout).unwrap();
    assert_eq!(cams["schema_version"], "1.0");
    assert_eq!(cams["cameras"].as_array().unwrap().len(), 1);
    assert_eq!(cams["cameras"][0]["name"], "Front Gate");

    let rm_denied = Command::new(bin)
        .args(["cam", "rm", &cam_id.to_string(), "--data-dir", &data_arg])
        .output()
        .unwrap();
    assert_eq!(rm_denied.status.code(), Some(5));

    let rm_ok = Command::new(bin)
        .args([
            "cam",
            "rm",
            &cam_id.to_string(),
            "-y",
            "--data-dir",
            &data_arg,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(rm_ok.status.success());
    let rm_json: Value = serde_json::from_slice(&rm_ok.stdout).unwrap();
    assert_eq!(rm_json["deleted"], true);
    assert_eq!(rm_json["daemon_synced"], true);

    server_task.abort();
    let hub_ids: Vec<i64> = state.media_hubs.lock().await.keys().copied().collect();
    for id in hub_ids {
        swatch::modules::cameras::camera_service::stop_camera_worker(&state, id).await;
    }
    state.writer.shutdown().await;

    let sandbox = TempDir::new().unwrap();
    let svc = sandbox.path().join("etc/systemd/system/swatch.service");
    let bin_swatch = sandbox.path().join("usr/local/bin/swatch");
    let bin_sw = sandbox.path().join("usr/local/bin/sw");
    let sb_data = sandbox.path().join("var/lib/swatch");
    let sb_log = sandbox.path().join("var/log/swatch");
    fs::create_dir_all(svc.parent().unwrap()).unwrap();
    fs::create_dir_all(bin_swatch.parent().unwrap()).unwrap();
    fs::create_dir_all(&sb_data).unwrap();
    fs::create_dir_all(&sb_log).unwrap();
    fs::write(&svc, "[Unit]\nDescription=SWatch\n").unwrap();
    fs::write(&bin_swatch, b"bin").unwrap();
    fs::write(&bin_sw, b"sw").unwrap();
    fs::write(sb_data.join("swatch.db"), b"db").unwrap();
    let sample_clip = sb_data.join("recordings/cam_1/clip.mp4");
    fs::create_dir_all(sample_clip.parent().unwrap()).unwrap();
    fs::write(&sample_clip, b"fake-mp4-data").unwrap();

    let uninst_refused = Command::new(bin)
        .env(UNINSTALL_SANDBOX_ENV, sandbox.path())
        .args(["uninstall", "--data-dir", &sb_data.to_string_lossy()])
        .output()
        .unwrap();
    assert_eq!(uninst_refused.status.code(), Some(5));
    assert!(svc.exists());

    let uninst_keep = Command::new(bin)
        .env(UNINSTALL_SANDBOX_ENV, sandbox.path())
        .args([
            "uninstall",
            "-y",
            "--data-dir",
            &sb_data.to_string_lossy(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        uninst_keep.status.success(),
        "sandbox uninstall failed: {}",
        String::from_utf8_lossy(&uninst_keep.stderr)
    );
    assert!(!svc.exists());
    assert!(!bin_swatch.exists());
    assert!(!bin_sw.exists());
    assert!(sb_data.join("swatch.db").exists());
    assert!(sample_clip.exists());

    let uninst_purge = Command::new(bin)
        .env(UNINSTALL_SANDBOX_ENV, sandbox.path())
        .args([
            "uninstall",
            "--purge-all",
            "-y",
            "--data-dir",
            &sb_data.to_string_lossy(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(uninst_purge.status.success());
    assert!(!sample_clip.exists());
    assert!(!sb_data.exists());
    assert!(!sb_log.exists());
}

#[test]
fn hardware_profile_parses_cgroup_v2_memory_and_cpu_quotas() {
    use swatch::config::hardware_profile::parse_cgroup_v2_values;

    let one_vcpu_1gb = parse_cgroup_v2_values(
        Some("100000 100000\n"),
        Some("1073741824\n"),
        Some("52428800\n"),
    );
    assert_eq!(one_vcpu_1gb.cpu_quota_cores, Some(1));
    assert_eq!(one_vcpu_1gb.memory_max_bytes, Some(1_073_741_824));
    assert_eq!(one_vcpu_1gb.memory_current_bytes, Some(52_428_800));

    let fractional_cpu = parse_cgroup_v2_values(Some("150000 100000"), Some("max"), None);
    assert_eq!(fractional_cpu.cpu_quota_cores, Some(2));
    assert_eq!(fractional_cpu.memory_max_bytes, None);

    let unlimited = parse_cgroup_v2_values(Some("max 100000"), Some("max"), Some("1024"));
    assert_eq!(unlimited.cpu_quota_cores, None);
    assert_eq!(unlimited.memory_max_bytes, None);
    assert_eq!(unlimited.memory_current_bytes, Some(1024));
}
