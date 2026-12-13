use std::fs;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use jpeg_encoder::{ColorType, Encoder};
use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use zune_jpeg::JpegDecoder;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::modules::hardware::power_supply_monitor::{
    read_power_supply_from_dir, read_thermal_from_dir,
};
use swatch::modules::hardware::smart_disk_monitor::parse_smartctl_json;
use swatch::modules::hardware::watchdog_service::trigger_emergency_battery_flush;
use swatch::modules::ingest::luma_motion_detector::LumaGridTracker;
use swatch::modules::notifications::alert_mode_service::should_suppress_external_alert;
use swatch::modules::storage::fifo_pruner::enforce_volume_safety_and_prune;
use swatch::modules::zones::privacy_mask_renderer::apply_privacy_masks_to_jpeg;
use swatch::modules::zones::zone_service::ZoneDto;
use swatch::utils::command_runner::{run_command_safe, validate_block_device_path};
use swatch::utils::crypto_helper::{create_jwt, encrypt_secret, hash_password};
use swatch::utils::polygon_math::{point_in_polygon, validate_normalized_polygon};
use swatch::utils::time_formatter::unix_now_ms;

async fn setup_test_app() -> (TempDir, AppState, Router, String) {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let hw = HardwareProfile::detect();
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
        .await
        .unwrap();
    let state = AppState::from_bootstrap(dir.path().to_path_buf(), pool, writer, boot, hw).unwrap();
    let admin_jwt = create_jwt(&state.jwt_secret, 1, "admin", "admin", 3600).unwrap();
    let app = build_router(state.clone());
    (dir, state, app, admin_jwt)
}

async fn send_json(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let req_body = if let Some(v) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(json!({}));
    (status, parsed)
}

fn make_solid_jpeg(width: usize, height: usize, r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(width * height * 3);
    for _ in 0..(width * height) {
        rgb.push(r);
        rgb.push(g);
        rgb.push(b);
    }
    let mut encoded = Vec::new();
    let encoder = Encoder::new(&mut encoded, 90);
    encoder
        .encode(&rgb, width as u16, height as u16, ColorType::Rgb)
        .unwrap();
    encoded
}

#[tokio::test]
async fn multidisk_meta_unmount_2tier_prune_and_event_pin_parity() {
    let (dir, state, app, admin_jwt) = setup_test_app().await;
    let vol2_path = dir.path().join("usb_drive_2");
    let (st, created_vol) = send_json(
        &app,
        "POST",
        "/api/v1/storage/volumes",
        &admin_jwt,
        Some(json!({
            "name": "USB Backup 2",
            "mount_path": vol2_path.to_string_lossy(),
            "retention_continuous_days": 1,
            "retention_event_days": 30,
            "min_free_percent": 5.0,
            "reserved_free_bytes": 0
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let vol2_id = created_vol["data"]["id"].as_i64().unwrap();
    assert!(vol2_path.join(".swatch_volume_meta").exists());

    // Insert camera + 3 segments: expired continuous (must prune), recent event (must survive), expired pinned (must survive)
    let now_ms = unix_now_ms();
    let old_ms = now_ms - 5 * 86_400_000;
    let recent_ev_ms = now_ms - 3 * 86_400_000;
    fs::create_dir_all(vol2_path.join("cam1")).unwrap();
    for fname in ["cont_old.mp4", "ev_recent.mp4", "pinned_old.mp4"] {
        fs::write(vol2_path.join("cam1").join(fname), vec![0xAA; 1024]).unwrap();
    }

    let (ev_id, pinned_seg_id) = state
        .writer
        .exec_immediate(move |conn| {
            // Isolate 2-tier retention test from host disk free percentage (< 5% on small VPS disks)
            conn.execute(
                "UPDATE storage_volumes SET min_free_percent = 0.0, reserved_free_bytes = 0 WHERE id = ?1",
                params![vol2_id],
            )?;
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, username, password_enc, main_rtsp_url, storage_volume_id, created_at) \
                 VALUES('cam-u1', 'Cam Storage', '192.168.1.50', '', '', 'rtsp://192.168.1.50/s', ?1, ?2)",
                params![vol2_id, now_ms],
            )?;
            let cam_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO recording_segments(camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, duration_ms, size_bytes, video_codec, has_events, is_pinned, status, created_at) \
                 VALUES(?1, ?2, 'main', 'cam1/cont_old.mp4', ?3, ?3, 60000, 1024, 'h264', 0, 0, 'completed', ?3)",
                params![cam_id, vol2_id, old_ms],
            )?;
            conn.execute(
                "INSERT INTO recording_segments(camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, duration_ms, size_bytes, video_codec, has_events, is_pinned, status, created_at) \
                 VALUES(?1, ?2, 'main', 'cam1/ev_recent.mp4', ?3, ?3, 60000, 1024, 'h264', 1, 0, 'completed', ?3)",
                params![cam_id, vol2_id, recent_ev_ms],
            )?;
            conn.execute(
                "INSERT INTO recording_segments(camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, duration_ms, size_bytes, video_codec, has_events, is_pinned, status, created_at) \
                 VALUES(?1, ?2, 'main', 'cam1/pinned_old.mp4', ?3, ?3, 60000, 1024, 'h264', 0, 0, 'completed', ?3)",
                params![cam_id, vol2_id, old_ms],
            )?;
            let p_seg = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO events(event_uuid, camera_id, segment_id, event_type, label, confidence, start_time_ms, end_time_ms, is_pinned, created_at) \
                 VALUES('ev-pin-1', ?1, ?2, 'motion', 'Motion', 0.9, ?3, ?3, 0, ?3)",
                params![cam_id, p_seg, old_ms],
            )?;
            let eid = conn.last_insert_rowid();
            Ok((eid, p_seg))
        })
        .await
        .unwrap();

    // Pin event via API (propagates is_pinned=1 to segment), then verify expired_old continuous pruned but event & pinned kept
    let (pin_st, pin_body) = send_json(
        &app,
        "POST",
        &format!("/api/v1/events/{ev_id}/pin"),
        &admin_jwt,
        Some(json!({ "is_pinned": true })),
    )
    .await;
    assert_eq!(pin_st, StatusCode::OK);
    assert_eq!(pin_body["is_pinned"], true);

    let outcome = enforce_volume_safety_and_prune(
        &state.pool,
        &state.writer,
        &state.event_bus,
        vol2_id,
        &state.db_uuid,
    )
    .unwrap();
    assert_eq!(outcome.deleted_segments, 1);
    assert!(!vol2_path.join("cam1/cont_old.mp4").exists());
    assert!(vol2_path.join("cam1/ev_recent.mp4").exists());
    assert!(vol2_path.join("cam1/pinned_old.mp4").exists());

    // Unpin event via API and verify segment is unpinned
    let (unpin_st, unpin_body) = send_json(
        &app,
        "POST",
        &format!("/api/v1/events/{ev_id}/pin"),
        &admin_jwt,
        Some(json!({ "is_pinned": false })),
    )
    .await;
    assert_eq!(unpin_st, StatusCode::OK);
    assert_eq!(unpin_body["is_pinned"], false);
    let seg_pinned: i64 = state
        .pool
        .read(|c| {
            c.query_row(
                "SELECT is_pinned FROM recording_segments WHERE id = ?1",
                params![pinned_seg_id],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(seg_pinned, 0);

    // Verify expired unpinned event deletes its `.jpg` thumbnail on disk, pinned event survives,
    // and audit_logs older than 90 days are pruned while recent rows stay intact.
    fs::create_dir_all(dir.path().join("thumbs")).unwrap();
    let old_unpinned_thumb = dir.path().join("thumbs/old_unpinned.jpg");
    let old_pinned_thumb = dir.path().join("thumbs/old_pinned.jpg");
    fs::write(&old_unpinned_thumb, b"OLD_UNPINNED_JPG").unwrap();
    fs::write(&old_pinned_thumb, b"OLD_PINNED_JPG").unwrap();
    let expired_ev_ms = now_ms - 45 * 86_400_000;
    let expired_audit_ms = now_ms - 95 * 86_400_000;
    state
        .writer
        .exec_immediate(move |conn| {
            let cam_id: i64 =
                conn.query_row("SELECT id FROM cameras WHERE uuid = 'cam-u1'", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO events(event_uuid, camera_id, event_type, label, confidence, start_time_ms, end_time_ms, thumbnail_path, is_pinned, created_at) \
                 VALUES('ev-exp-unpinned', ?1, 'ai_object', 'person', 0.9, ?2, ?2, 'thumbs/old_unpinned.jpg', 0, ?2)",
                params![cam_id, expired_ev_ms],
            )?;
            conn.execute(
                "INSERT INTO events(event_uuid, camera_id, event_type, label, confidence, start_time_ms, end_time_ms, thumbnail_path, is_pinned, created_at) \
                 VALUES('ev-exp-pinned', ?1, 'ai_object', 'person', 0.9, ?2, ?2, 'thumbs/old_pinned.jpg', 1, ?2)",
                params![cam_id, expired_ev_ms],
            )?;
            conn.execute(
                "INSERT INTO audit_logs(username, category, action, client_ip, details_json, created_at) \
                 VALUES('olduser', 'auth', 'old_login', '127.0.0.1', '{}', ?1)",
                params![expired_audit_ms],
            )?;
            conn.execute(
                "INSERT INTO audit_logs(username, category, action, client_ip, details_json, created_at) \
                 VALUES('freshuser', 'auth', 'fresh_login', '127.0.0.1', '{}', ?1)",
                params![now_ms],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let _clean_out = enforce_volume_safety_and_prune(
        &state.pool,
        &state.writer,
        &state.event_bus,
        vol2_id,
        &state.db_uuid,
    )
    .unwrap();
    assert!(!old_unpinned_thumb.exists());
    assert!(old_pinned_thumb.exists());
    let (has_old_ev, has_pinned_ev, has_old_audit, has_fresh_audit): (i64, i64, i64, i64) = state
        .pool
        .read(|c| {
            let oe: i64 = c.query_row(
                "SELECT COUNT(*) FROM events WHERE event_uuid = 'ev-exp-unpinned'",
                [],
                |r| r.get(0),
            )?;
            let pe: i64 = c.query_row(
                "SELECT COUNT(*) FROM events WHERE event_uuid = 'ev-exp-pinned'",
                [],
                |r| r.get(0),
            )?;
            let oa: i64 = c.query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action = 'old_login'",
                [],
                |r| r.get(0),
            )?;
            let fa: i64 = c.query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action = 'fresh_login'",
                [],
                |r| r.get(0),
            )?;
            Ok((oe, pe, oa, fa))
        })
        .unwrap();
    assert_eq!(has_old_ev, 0);
    assert_eq!(has_pinned_ev, 1);
    assert_eq!(has_old_audit, 0);
    assert_eq!(has_fresh_audit, 1);

    // Simulate missing `.swatch_volume_meta` (e.g. unmounted mountpoint falling back to /)
    fs::remove_file(vol2_path.join(".swatch_volume_meta")).unwrap();
    let meta_out = enforce_volume_safety_and_prune(
        &state.pool,
        &state.writer,
        &state.event_bus,
        vol2_id,
        &state.db_uuid,
    )
    .unwrap();
    assert!(meta_out.meta_missing);
    assert!(!meta_out.volume_offline);

    // Simulate directory itself vanished (unmounted cleanly) -> status = 'offline'
    fs::remove_dir_all(&vol2_path).unwrap();
    let off_out = enforce_volume_safety_and_prune(
        &state.pool,
        &state.writer,
        &state.event_bus,
        vol2_id,
        &state.db_uuid,
    )
    .unwrap();
    assert!(off_out.volume_offline);

    let db_status: String = state
        .pool
        .read(|c| {
            c.query_row(
                "SELECT status FROM storage_volumes WHERE id = ?1",
                params![vol2_id],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(db_status, "offline");
    state.writer.shutdown().await;
}

#[tokio::test]
async fn hardware_watchdog_sysfs_smart_parser_and_command_runner() {
    // 1. Mock empty sysfs (Desktop / VPS) -> has_battery=false, ac_online=true
    let sys_dir = TempDir::new().unwrap();
    let empty_read = read_power_supply_from_dir(sys_dir.path());
    assert!(!empty_read.has_battery);
    assert!(empty_read.ac_online);
    assert_eq!(empty_read.battery_pct, None);

    // 2. Mock Laptop Mains=0 + BAT0=8% + Thermal=84C
    let ac_dir = sys_dir.path().join("AC0");
    let bat_dir = sys_dir.path().join("BAT0");
    let tz_dir = sys_dir.path().join("thermal_zone0");
    fs::create_dir_all(&ac_dir).unwrap();
    fs::create_dir_all(&bat_dir).unwrap();
    fs::create_dir_all(&tz_dir).unwrap();
    fs::write(ac_dir.join("type"), "Mains\n").unwrap();
    fs::write(ac_dir.join("online"), "0\n").unwrap();
    fs::write(bat_dir.join("type"), "Battery\n").unwrap();
    fs::write(bat_dir.join("present"), "1\n").unwrap();
    fs::write(bat_dir.join("capacity"), "8\n").unwrap();
    fs::write(bat_dir.join("status"), "Discharging\n").unwrap();
    fs::write(tz_dir.join("temp"), "84000\n").unwrap();

    let laptop_read = read_power_supply_from_dir(sys_dir.path());
    assert!(laptop_read.has_battery);
    assert!(!laptop_read.ac_online);
    assert_eq!(laptop_read.battery_pct, Some(8.0));
    assert_eq!(read_thermal_from_dir(sys_dir.path()), Some(84.0));

    // 3. S.M.A.R.T parser + warning on >55C / reallocated sectors + command_runner safety
    let bad_json = r#"{
      "model_name": "WDC WD20EZAZ",
      "smart_status": { "passed": true },
      "temperature": { "current": 59 },
      "power_on_time": { "hours": 14200 },
      "ata_smart_attributes": {
        "table": [{ "id": 5, "raw": { "value": 4 } }]
      }
    }"#;
    let smart = parse_smartctl_json(
        "/dev/sda",
        vec!["/mnt/hdd".into()],
        Some(0),
        bad_json,
        "",
        1,
    );
    assert_eq!(smart.status, "warning");
    assert_eq!(smart.temp_c, Some(59));
    assert_eq!(smart.reallocated_sectors, Some(4));

    assert!(validate_block_device_path("/dev/nvme0n1").is_ok());
    assert!(validate_block_device_path("/dev/../etc/passwd").is_err());
    assert!(
        run_command_safe("/bin/sh", &["-c", "echo hi"], Duration::from_secs(2))
            .await
            .is_err()
    );

    // 4. Emergency Battery Flush & Health API endpoints
    let (_dir, state, app, admin_jwt) = setup_test_app().await;
    let mut rx = state.event_bus.subscribe();
    let _flushed = trigger_emergency_battery_flush(&state, 8.0).await;
    let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev,
        swatch::events::system_event::SystemEvent::EmergencyBatteryFlushTriggered { .. }
    ));

    let (hw_st, hw_body) =
        send_json(&app, "GET", "/api/v1/health/hardware", &admin_jwt, None).await;
    assert_eq!(hw_st, StatusCode::OK);
    assert!(hw_body["data"]["emergency_flushed_at_ms"].is_i64());

    let (hist_st, _hist_body) = send_json(
        &app,
        "GET",
        "/api/v1/health/history?hours=24",
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(hist_st, StatusCode::OK);
    state.writer.shutdown().await;
}

#[tokio::test]
async fn pure_rust_zones_privacy_masks_and_luma_motion_detector() {
    let (_dir, state, app, admin_jwt) = setup_test_app().await;
    let now_ms = unix_now_ms();
    let cam_id: i64 = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, username, password_enc, main_rtsp_url, storage_volume_id, created_at) \
                 VALUES('cam-z1', 'Zone Cam', '192.168.1.60', '', '', 'rtsp://192.168.1.60/s', 1, ?1)",
                params![now_ms],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    // Polygon validation (<3 points fails 400)
    assert!(validate_normalized_polygon(&[[0.1, 0.1], [0.5, 0.5]]).is_err());
    assert!(point_in_polygon(
        0.5,
        0.5,
        &[[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9]]
    ));

    let (bad_st, _) = send_json(
        &app,
        "POST",
        &format!("/api/v1/cameras/{cam_id}/zones"),
        &admin_jwt,
        Some(json!({
            "name": "Invalid",
            "zone_type": "detection",
            "polygon_norm": [[0.1, 0.1], [0.5, 0.5]]
        })),
    )
    .await;
    assert_eq!(bad_st, StatusCode::BAD_REQUEST);

    // Create detection + motion_mask + privacy_mask zones
    let (det_st, det_res) = send_json(
        &app,
        "POST",
        &format!("/api/v1/cameras/{cam_id}/zones"),
        &admin_jwt,
        Some(json!({
            "name": "Gate",
            "zone_type": "detection",
            "polygon_norm": [[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]],
            "min_confidence": 0.2
        })),
    )
    .await;
    assert_eq!(det_st, StatusCode::OK);
    let det_id = det_res["data"]["id"].as_i64().unwrap();

    // Pure-Rust privacy mask redaction on solid white 64x64 JPEG: center box becomes near #000000
    let white_jpeg = make_solid_jpeg(64, 64, 240, 240, 240);
    let masked_jpeg = apply_privacy_masks_to_jpeg(
        &white_jpeg,
        &[vec![[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]]],
    )
    .unwrap();
    let mut dec = JpegDecoder::new(&masked_jpeg[..]);
    let pixels = dec.decode().unwrap();
    let (w, h) = dec.dimensions().unwrap();
    let center_idx = ((h / 2) * w + (w / 2)) * 3;
    assert!(pixels[center_idx] < 20 && pixels[center_idx + 1] < 20 && pixels[center_idx + 2] < 20);
    // Corner pixel outside privacy mask remains bright white
    assert!(pixels[0] > 200);

    // LumaGridTracker: motion inside motion_mask ignored; motion inside detection zone fires
    let zones = vec![
        ZoneDto {
            id: det_id,
            camera_id: cam_id,
            name: "Right Half".into(),
            zone_type: "detection".into(),
            polygon_norm: vec![[0.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.5, 1.0]],
            target_labels: vec![],
            min_confidence: 0.1,
            color_hex: "#10B981".into(),
            enabled: true,
            created_at: now_ms,
        },
        ZoneDto {
            id: det_id + 1,
            camera_id: cam_id,
            name: "Tree Sway".into(),
            zone_type: "motion_mask".into(),
            polygon_norm: vec![[0.5, 0.0], [1.0, 0.0], [1.0, 0.5], [0.5, 0.5]],
            target_labels: vec![],
            min_confidence: 0.5,
            color_hex: "#F59E0B".into(),
            enabled: true,
            created_at: now_ms,
        },
    ];
    let mut tracker = LumaGridTracker::new();
    let bg = [40u8; 256];
    assert!(tracker.evaluate_frame(&bg, &zones, 1000).is_none());

    // Change only top-right quadrant (which is covered by motion_mask) -> 0 detections
    let mut tree_only = [40u8; 256];
    for r in 0..8 {
        for c in 8..16 {
            tree_only[r * 16 + c] = 220;
        }
    }
    assert!(tracker.evaluate_frame(&tree_only, &zones, 2000).is_none());

    // Change bottom-right quadrant (inside detection, outside motion_mask) -> fires matching det_id!
    let mut gate_motion = [40u8; 256];
    for r in 8..16 {
        for c in 8..16 {
            gate_motion[r * 16 + c] = 230;
        }
    }
    let hit = tracker.evaluate_frame(&gate_motion, &zones, 15_000);
    assert!(hit.is_some());
    assert_eq!(hit.unwrap().0, Some(det_id));

    state.writer.shutdown().await;
}

#[tokio::test]
async fn alert_mode_snooze_and_onvif_ptz_with_rbac() {
    let (_dir, state, app, admin_jwt) = setup_test_app().await;

    // 1. Alert Mode + Snooze lifecycle
    let (m_st, m_body) = send_json(
        &app,
        "PUT",
        "/api/v1/system/alert-mode",
        &admin_jwt,
        Some(json!({ "alert_mode": "home" })),
    )
    .await;
    assert_eq!(m_st, StatusCode::OK);
    assert_eq!(m_body["data"]["alert_mode"], "home");
    assert!(should_suppress_external_alert("home", 0, "motion", 1000));
    assert!(!should_suppress_external_alert("away", 0, "motion", 1000));

    let (sn_st, sn_body) = send_json(
        &app,
        "POST",
        "/api/v1/system/alerts/snooze",
        &admin_jwt,
        Some(json!({ "duration_minutes": 30 })),
    )
    .await;
    assert_eq!(sn_st, StatusCode::OK);
    assert_eq!(sn_body["data"]["is_snoozed"], true);
    assert!(should_suppress_external_alert(
        "away",
        sn_body["data"]["alerts_snoozed_until_ms"].as_i64().unwrap(),
        "motion",
        unix_now_ms()
    ));

    let (cn_st, cn_body) = send_json(
        &app,
        "POST",
        "/api/v1/system/alerts/snooze",
        &admin_jwt,
        Some(json!({ "duration_minutes": 0 })),
    )
    .await;
    assert_eq!(cn_st, StatusCode::OK);
    assert_eq!(cn_body["data"]["is_snoozed"], false);

    // 2. ONVIF PTZ Per-Camera RBAC, non-PTZ rejection & preset XML parser
    let now_ms = unix_now_ms();
    let pass_enc = encrypt_secret(&state.master_enc_key, "pass").unwrap();
    let viewer_hash = hash_password("ViewerPass123!").await.unwrap();

    let (ptz_cam_id, non_ptz_cam_id, viewer_id) = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, username, password_enc, main_rtsp_url, ptz_xaddr, has_ptz, storage_volume_id, created_at) \
                 VALUES('cam-ptz', 'PTZ Cam', '192.168.1.99', 'admin', ?1, 'rtsp://192.168.1.99/s', 'http://192.168.1.99/onvif/ptz', 1, 1, ?2)",
                params![pass_enc, now_ms],
            )?;
            let cid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, username, password_enc, main_rtsp_url, has_ptz, storage_volume_id, created_at) \
                 VALUES('cam-fix', 'Fixed Cam', '192.168.1.98', 'admin', '', 'rtsp://192.168.1.98/s', 0, 1, ?1)",
                params![now_ms],
            )?;
            let fixed_cid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO users(username, password_hash, role, is_active, created_at) VALUES('viewer1', ?1, 'viewer', 1, ?2)",
                params![viewer_hash, now_ms],
            )?;
            let uid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO camera_permissions(subject_type, subject_id, camera_id, can_view_live, can_view_playback, can_export, can_ptz, can_configure) \
                 VALUES('user', ?1, ?2, 1, 1, 0, 0, 0)",
                params![uid, cid],
            )?;
            Ok((cid, fixed_cid, uid))
        })
        .await
        .unwrap();

    let viewer_jwt = create_jwt(&state.jwt_secret, viewer_id, "viewer1", "viewer", 3600).unwrap();
    let (rbac_st, _) = send_json(
        &app,
        "POST",
        &format!("/api/v1/cameras/{ptz_cam_id}/ptz/move"),
        &viewer_jwt,
        Some(json!({ "pan": 0.5, "tilt": 0.0, "zoom": 0.0 })),
    )
    .await;
    assert_eq!(rbac_st, StatusCode::FORBIDDEN);

    let (fixed_st, _) = send_json(
        &app,
        "POST",
        &format!("/api/v1/cameras/{non_ptz_cam_id}/ptz/move"),
        &admin_jwt,
        Some(json!({ "pan": 0.5, "tilt": 0.0, "zoom": 0.0 })),
    )
    .await;
    assert_eq!(fixed_st, StatusCode::BAD_REQUEST);

    let presets = swatch::modules::cameras::ptz_service::parse_ptz_presets(
        r#"<GetPresetsResponse><Preset token="1"><Name>Front</Name></Preset><Preset token="2"><Name>Rear</Name></Preset></GetPresetsResponse>"#,
    );
    assert_eq!(presets.len(), 2);
    assert_eq!(presets[0].token, "1");
    assert_eq!(presets[0].name, "Front");

    state.writer.shutdown().await;
}
