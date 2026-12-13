use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::events::system_event::SystemEvent;
use swatch::modules::events::event_controller::filter_system_event;
use swatch::modules::ingest::go2rtc_bridge::resolve_or_register_go2rtc_stream;
use swatch::modules::notifications::mqtt_bridge::{
    MqttCameraRef, build_ha_discovery_configs, handle_inbound_mqtt_command,
};
use swatch::modules::streaming::backchannel_ws_handler::{
    release_backchannel_lock, try_acquire_backchannel_lock,
};
use swatch::utils::api_response::AppError;
use swatch::utils::crypto_helper::create_jwt;
use swatch::utils::g711_decoder::{
    decode_alaw_to_pcm16_le, decode_ulaw_to_pcm16_le, encode_pcm16_le_to_alaw,
    encode_pcm16_le_to_ulaw,
};
use swatch::utils::mqtt_codec::{MqttPacket, read_mqtt_packet};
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

fn insert_test_camera(
    state: &AppState,
    name: &str,
    has_two_way_audio: bool,
    ingest_engine: &str,
) -> i64 {
    let now_ms = unix_now_ms();
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, has_ptz, has_audio, has_two_way_audio, enabled, status, created_at)
         VALUES(?1, ?2, '192.168.1.90', 80, 554, 'TestCam', 'P5', 'admin', '', ?3, 'rtsp://127.0.0.1:5999/main', 'rtsp://127.0.0.1:5999/sub', 1, 'tcp', 'always', '{}', 'main', 1, 1, 1, ?4, 1, 'connecting', ?5)",
        params![
            format!("uuid-{now_ms}-{}", i64::from(has_two_way_audio)),
            name,
            ingest_engine,
            i64::from(has_two_way_audio),
            now_ms
        ],
    )
    .unwrap();
    conn.last_insert_rowid()
}

#[tokio::test]
async fn camera_status_changed_event_respects_rbac_and_carries_runtime_fields() {
    let (_dir, state, _app, _admin_jwt) = setup_test_app().await;
    let mut rx = state.event_bus.subscribe();
    state.event_bus.publish(SystemEvent::CameraStatusChanged {
        camera_id: 7,
        status: "recording".to_string(),
        video_codec: Some("h265".to_string()),
        audio_codec: Some("pcma".to_string()),
        width: 2560,
        height: 1440,
        fps: 20,
        bitrate_bps: 1_540_000,
    });

    let ev = rx.recv().await.expect("receive CameraStatusChanged");
    let admin_json = filter_system_event(&ev, None, true).expect("admin allowed");
    assert_eq!(admin_json["type"], "CameraStatusChanged");
    assert_eq!(admin_json["event"], "camera_status_changed");
    assert_eq!(admin_json["camera_id"], 7);
    assert_eq!(admin_json["status"], "recording");
    assert_eq!(admin_json["video_codec"], "h265");
    assert_eq!(admin_json["bitrate_bps"], 1_540_000);

    assert!(filter_system_event(&ev, Some(&[2, 3]), false).is_none());
    assert!(filter_system_event(&ev, Some(&[7]), false).is_some());
}

#[tokio::test]
async fn whep_signaling_negotiates_sdp_answer_stun_and_tears_down() {
    let (_dir, state, app, admin_jwt) = setup_test_app().await;
    let cam_id = insert_test_camera(&state, "Front Door", true, "retina");

    let (st_cfg, cfg_body) = send_json(
        &app,
        "PUT",
        "/api/v1/settings",
        &admin_jwt,
        Some(json!({
            "webrtc_public_ip": "127.0.0.1",
            "webrtc_udp_port_range": "52000-52050"
        })),
    )
    .await;
    assert_eq!(st_cfg, StatusCode::OK, "settings body={cfg_body}");
    assert_eq!(cfg_body["data"]["webrtc_public_ip"], "127.0.0.1");
    assert_eq!(cfg_body["data"]["webrtc_udp_port_range"], "52000-52050");

    let (st_bad, _) = send_json(
        &app,
        "PUT",
        "/api/v1/settings",
        &admin_jwt,
        Some(json!({ "webrtc_udp_port_range": "80-90" })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_REQUEST);

    let offer_sdp = "\
v=0\r\n\
o=- 12345 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:0\r\n\
a=ice-ufrag:clnt\r\n\
a=ice-pwd:clientpassword1234567890\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 0\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:1\r\n";

    let disabled_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/streams/{cam_id}/whep?stream=sub"))
        .header("authorization", format!("Bearer {admin_jwt}"))
        .header("content-type", "application/sdp")
        .body(Body::from(offer_sdp))
        .unwrap();
    let disabled_resp = app.clone().oneshot(disabled_req).await.unwrap();
    assert_eq!(disabled_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(state.whep_sessions.lock().await.len(), 0);

    let mock_answer = "v=0\r\no=- 123 2 IN IP4 127.0.0.1\r\ns=go2rtc\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=sendonly\r\n";
    let mock_go2rtc = Router::new()
        .route(
            "/api/streams",
            axum::routing::put(|| async { (StatusCode::OK, "{}") }),
        )
        .route(
            "/api/webrtc",
            axum::routing::post(move || async move {
                axum::response::Response::builder()
                    .status(StatusCode::CREATED)
                    .header("content-type", "application/sdp")
                    .header("location", "/api/webrtc?id=phase5-session")
                    .body(Body::from(mock_answer))
                    .unwrap()
            })
            .delete(|| async { StatusCode::NO_CONTENT }),
        );
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_go2rtc).await;
    });
    let endpoint_url = format!("http://{mock_addr}");
    let now_ms = unix_now_ms();
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO plugins(name, plugin_type, enabled, endpoint_url, config_enc_json, timeout_ms, updated_at) \
                 VALUES('Mock go2rtc', 'go2rtc_sidecar', 1, ?1, '{}', 2000, ?2)",
                params![endpoint_url, now_ms],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/streams/{cam_id}/whep?stream=sub"))
        .header("authorization", format!("Bearer {admin_jwt}"))
        .header("content-type", "application/sdp")
        .body(Body::from(offer_sdp))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(resp.headers().get("X-SWatch-WHEP-Mode").unwrap(), "go2rtc");
    assert_eq!(
        resp.headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "application/sdp"
    );
    let location = resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.starts_with(&format!("/api/v1/streams/{cam_id}/whep/")));

    let answer_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let answer_sdp = String::from_utf8(answer_bytes.to_vec()).unwrap();
    assert_eq!(answer_sdp, mock_answer);
    assert_eq!(state.whep_sessions.lock().await.len(), 1);

    let del_req = Request::builder()
        .method("DELETE")
        .uri(&location)
        .header("authorization", format!("Bearer {admin_jwt}"))
        .body(Body::empty())
        .unwrap();
    let del_resp = app.clone().oneshot(del_req).await.unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert_eq!(state.whep_sessions.lock().await.len(), 0);
    mock_handle.abort();
}

#[tokio::test]
async fn two_way_backchannel_enforces_single_speaker_lock_and_g711_encoding() {
    let (_dir, state, _app, _admin_jwt) = setup_test_app().await;
    let cam_no_talk = insert_test_camera(&state, "Silent Cam", false, "retina");
    let cam_talk = insert_test_camera(&state, "Doorbell Cam", true, "retina");

    let err_no = try_acquire_backchannel_lock(&state, cam_no_talk, "admin")
        .await
        .unwrap_err();
    assert!(matches!(err_no, AppError::Unprocessable(_)));

    let (holder_id, cap) = try_acquire_backchannel_lock(&state, cam_talk, "admin")
        .await
        .expect("first speaker acquires lock");
    assert_eq!(cap.default_codec, "pcmu");

    let err_busy = try_acquire_backchannel_lock(&state, cam_talk, "operator1")
        .await
        .unwrap_err();
    assert!(matches!(err_busy, AppError::Conflict(_)));

    release_backchannel_lock(&state, cam_talk, &holder_id).await;
    let (holder2, _) = try_acquire_backchannel_lock(&state, cam_talk, "operator1")
        .await
        .expect("second speaker acquires lock after release");
    release_backchannel_lock(&state, cam_talk, &holder2).await;

    let mut pcm = Vec::new();
    for s in [-12000i16, -2048, 0, 2048, 12000] {
        pcm.extend_from_slice(&s.to_le_bytes());
    }
    let ulaw = encode_pcm16_le_to_ulaw(&pcm);
    let alaw = encode_pcm16_le_to_alaw(&pcm);
    assert_eq!(ulaw.len(), 5);
    assert_eq!(alaw.len(), 5);
    assert_eq!(decode_ulaw_to_pcm16_le(&ulaw).len(), 10);
    assert_eq!(decode_alaw_to_pcm16_le(&alaw).len(), 10);
}

#[tokio::test]
async fn mqtt_plugin_probe_ha_discovery_and_two_way_commands_work() {
    let (_dir, state, app, admin_jwt) = setup_test_app().await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let broker_port = listener.local_addr().unwrap().port();
    let seen_connect = Arc::new(tokio::sync::Notify::new());
    let seen_c = seen_connect.clone();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut hdr = [0u8; 2];
            if sock.read_exact(&mut hdr).await.is_ok() {
                let rem = usize::from(hdr[1]);
                let mut rest = vec![0u8; rem];
                let _ = sock.read_exact(&mut rest).await;
                if hdr[0] >> 4 == 1 {
                    let _ = sock.write_all(&[0x20, 0x02, 0x00, 0x00]).await;
                    seen_c.notify_one();
                }
            }
        }
    });

    let (st_create, created) = send_json(
        &app,
        "POST",
        "/api/v1/plugins",
        &admin_jwt,
        Some(json!({
            "name": "Home Assistant Mosquitto",
            "plugin_type": "mqtt",
            "endpoint_url": format!("mqtt://127.0.0.1:{broker_port}"),
            "config": {
                "broker_host": "127.0.0.1",
                "broker_port": broker_port,
                "tls": false,
                "topic_prefix": "swatch",
                "ha_discovery_prefix": "homeassistant"
            },
            "enabled": false
        })),
    )
    .await;
    assert_eq!(st_create, StatusCode::OK, "create={created}");
    let plugin_id = created["id"].as_i64().unwrap();

    let (st_test, test_res) = send_json(
        &app,
        "POST",
        &format!("/api/v1/plugins/{plugin_id}/test"),
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(st_test, StatusCode::OK, "test={test_res}");
    assert_eq!(test_res["healthy"], true);
    seen_connect.notified().await;

    let configs = build_ha_discovery_configs(
        &state.db_uuid,
        "swatch",
        "homeassistant",
        &[MqttCameraRef {
            id: 1,
            name: "Gate Cam".into(),
            brand: "Hikvision".into(),
            model: "DS-2CD".into(),
            status: "recording".into(),
        }],
    );
    assert!(
        configs
            .iter()
            .any(|c| c.topic.contains("/select/") && c.topic.ends_with("/alert_mode/config"))
    );
    assert!(
        configs
            .iter()
            .any(|c| c.topic.contains("/binary_sensor/") && c.topic.ends_with("/motion/config"))
    );
    assert!(
        configs
            .iter()
            .any(|c| c.topic.contains("/camera/") && c.topic.ends_with("/snapshot/config"))
    );

    let res_mode =
        handle_inbound_mqtt_command(&state, "swatch", "swatch/system/alert_mode/set", "night")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        res_mode,
        ("swatch/system/alert_mode".to_string(), "night".to_string())
    );

    let res_snooze =
        handle_inbound_mqtt_command(&state, "swatch", "swatch/system/snooze/set", "30")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        res_snooze,
        ("swatch/system/snooze".to_string(), "ON".to_string())
    );

    let (mut client, mut srv) = tokio::io::duplex(64);
    tokio::spawn(async move {
        let _ = srv.write_all(&[0x90, 0x03, 0x00, 0x01, 0x00]).await;
    });
    assert_eq!(
        read_mqtt_packet(&mut client).await.unwrap(),
        MqttPacket::SubAck {
            packet_id: 1,
            return_codes: vec![0x00],
        }
    );
}

#[tokio::test]
async fn go2rtc_sidecar_bridge_health_and_stream_registration() {
    let (_dir, state, app, admin_jwt) = setup_test_app().await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let registered_put = Arc::new(std::sync::Mutex::new(String::new()));
    let reg_c = registered_put.clone();
    tokio::spawn(async move {
        for _ in 0..4 {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("").to_string();
                if first_line.starts_with("PUT /api/streams") {
                    *reg_c.lock().unwrap() = first_line;
                }
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}")
                    .await;
            }
        }
    });

    let (st_create, created) = send_json(
        &app,
        "POST",
        "/api/v1/plugins",
        &admin_jwt,
        Some(json!({
            "name": "Local go2rtc Sidecar",
            "plugin_type": "go2rtc_sidecar",
            "endpoint_url": format!("http://127.0.0.1:{port}"),
            "config": { "rtsp_port": 8554 },
            "enabled": true
        })),
    )
    .await;
    assert_eq!(st_create, StatusCode::OK, "create={created}");
    let plugin_id = created["id"].as_i64().unwrap();

    let (st_test, test_res) = send_json(
        &app,
        "POST",
        &format!("/api/v1/plugins/{plugin_id}/test"),
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(st_test, StatusCode::OK, "test={test_res}");
    assert_eq!(test_res["healthy"], true);

    let (resolved_url, used_bridge) = resolve_or_register_go2rtc_stream(
        &state.pool,
        &state.master_enc_key,
        42,
        "rtsp://192.168.1.25:554/stream1",
        "tapoadmin",
        "secret",
    )
    .await
    .unwrap();
    assert!(used_bridge);
    assert_eq!(resolved_url, "rtsp://127.0.0.1:8554/swatch_cam_42");
    assert!(
        registered_put
            .lock()
            .unwrap()
            .contains("name=swatch_cam_42")
    );
}

#[tokio::test]
async fn cli_sw_parser_status_set_port_and_backup_config() {
    use swatch::cli::cli_runner::{
        CliCommand, default_data_dir, parse_cli_args_with_tty, parse_cli_invocation_with_tty,
        run_backup_config_command, run_set_port_command, run_status_command,
    };

    let expected_default_dir = default_data_dir();

    let no_args = parse_cli_invocation_with_tty(&["sw".into()], true).unwrap();
    assert_eq!(no_args.cmd, CliCommand::QuickSummary);
    assert_eq!(no_args.data_dir, expected_default_dir);
    assert_eq!(
        parse_cli_args_with_tty(&["sw".into(), "set-port".into(), "9090".into()], false).unwrap(),
        CliCommand::Port { port: 9090 }
    );
    assert_eq!(
        parse_cli_args_with_tty(&["sw".into(), "port".into(), "9091".into()], false).unwrap(),
        CliCommand::Port { port: 9091 }
    );
    assert!(parse_cli_args_with_tty(&["sw".into(), "port".into(), "80".into()], false).is_err());
    assert_eq!(
        parse_cli_args_with_tty(
            &[
                "swatch".into(),
                "start".into(),
                "--port".into(),
                "18090".into(),
            ],
            false
        )
        .unwrap(),
        CliCommand::Start {
            host: "0.0.0.0".to_string(),
            port: Some(18090),
            strict_port: false,
            wait_pid: None,
        }
    );

    let (dir, _state, _app, _jwt) = setup_test_app().await;
    let saved_port = run_set_port_command(dir.path(), 19443).await.unwrap();
    assert_eq!(saved_port, 19443);

    let status_txt = run_status_command(dir.path()).unwrap();
    assert!(status_txt.contains("19443"));
    assert!(status_txt.contains("Systemd Unit"));

    let backup_path = dir.path().join("backup-test.db");
    let out = run_backup_config_command(dir.path(), Some(backup_path.clone()))
        .await
        .unwrap();
    assert!(out.exists());
    assert!(std::fs::metadata(&out).unwrap().len() > 0);
}

#[tokio::test]
async fn cli_linux_sudo_guard_data_dir_resolver_reset_password_and_login_e2e() {
    use swatch::cli::cli_runner::{
        CliCommand, check_admin_root_privilege_with_euid, parse_cli_args_with_tty,
        parse_data_dir_from_service_content, resolve_default_data_dir_with,
        run_reset_password_command, update_port_in_service_content,
    };

    let pos_cmd = parse_cli_args_with_tty(
        &[
            "sw".into(),
            "reset-password".into(),
            "Admin".into(),
            "MyNewPass!99".into(),
        ],
        false,
    )
    .unwrap();
    assert!(matches!(
        pos_cmd,
        CliCommand::Passwd { ref username, ref password, from_stdin: false }
            if username == "Admin" && password.as_deref() == Some("MyNewPass!99")
    ));

    let unit_sample = "[Service]\nUser=swatch\nExecStart=/usr/local/bin/swatch start --data-dir /srv/swatch-data\n";
    assert_eq!(
        parse_data_dir_from_service_content(unit_sample),
        Some(std::path::PathBuf::from("/srv/swatch-data"))
    );
    let updated_unit = update_port_in_service_content(unit_sample, 9443);
    assert!(updated_unit.contains("--data-dir /srv/swatch-data --port 9443"));
    let updated_again = update_port_in_service_content(&updated_unit, 8443);
    assert!(updated_again.contains("--port 8443"));
    assert!(!updated_again.contains("9443"));

    let sim_root = TempDir::new().unwrap();
    let sim_service = sim_root.path().join("swatch.service");
    let sim_sys_dir = sim_root.path().join("var_lib_swatch");
    let resolved_default = resolve_default_data_dir_with(&sim_service, &sim_sys_dir);
    assert_eq!(resolved_default, std::path::PathBuf::from("./data"));
    std::fs::write(&sim_service, unit_sample).unwrap();
    let resolved_from_service = resolve_default_data_dir_with(&sim_service, &sim_sys_dir);
    #[cfg(target_os = "linux")]
    assert_eq!(
        resolved_from_service,
        std::path::PathBuf::from("/srv/swatch-data")
    );
    #[cfg(not(target_os = "linux"))]
    let _ = resolved_from_service;

    let sys_dir = std::path::Path::new("/var/lib/swatch");
    let summary_cmd = CliCommand::QuickSummary;
    assert!(check_admin_root_privilege_with_euid(&summary_cmd, sys_dir, 1000, false).is_ok());
    assert!(check_admin_root_privilege_with_euid(&summary_cmd, sys_dir, 0, false).is_ok());

    let start_cmd = CliCommand::Start {
        host: "0.0.0.0".into(),
        port: None,
        strict_port: false,
        wait_pid: None,
    };
    assert!(check_admin_root_privilege_with_euid(&start_cmd, sys_dir, 1000, true).is_ok());

    let reset_sys_cmd = CliCommand::Passwd {
        username: "admin".into(),
        password: None,
        from_stdin: false,
    };
    let root_err =
        check_admin_root_privilege_with_euid(&reset_sys_cmd, sys_dir, 1000, true).unwrap_err();
    assert_eq!(root_err.code, 4);
    assert!(root_err.message.contains("sudo sw"));

    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
        .await
        .unwrap();
    let old_pwd = boot.initial_admin_password.clone().unwrap();
    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool,
        writer,
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();
    let app = build_router(state.clone());

    let login_ok_req = |pwd: &str| {
        Request::builder()
            .method("POST")
            .uri("/api/v1/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "username": "admin", "password": pwd }).to_string(),
            ))
            .unwrap()
    };

    let pre_resp = app.clone().oneshot(login_ok_req(&old_pwd)).await.unwrap();
    assert_eq!(pre_resp.status(), StatusCode::OK);

    let saved =
        run_reset_password_command(dir.path(), "Admin", Some("NewStrongPass!2026".to_string()))
            .await
            .unwrap();
    assert_eq!(saved, "NewStrongPass!2026");

    let bad_user_err =
        run_reset_password_command(dir.path(), "ghost", Some("ValidPass123!".to_string()))
            .await
            .unwrap_err()
            .to_string();
    assert!(bad_user_err.contains("admin"));

    let old_fail = app.clone().oneshot(login_ok_req(&old_pwd)).await.unwrap();
    assert_eq!(old_fail.status(), StatusCode::UNAUTHORIZED);

    let new_ok = app
        .clone()
        .oneshot(login_ok_req("NewStrongPass!2026"))
        .await
        .unwrap();
    assert_eq!(new_ok.status(), StatusCode::OK);
    let new_body: Value =
        serde_json::from_slice(&new_ok.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let jwt_tok = new_body["data"]["token"].as_str().unwrap().to_string();

    let (ref_st, ref_body) = send_json(&app, "POST", "/api/v1/auth/refresh", &jwt_tok, None).await;
    assert_eq!(ref_st, StatusCode::OK);
    assert_eq!(ref_body["data"]["user"]["username"], "admin");
    assert!(!ref_body["data"]["token"].as_str().unwrap().is_empty());

    let (oa_st, oa_body) = send_json(&app, "GET", "/api/v1/openapi.json", &jwt_tok, None).await;
    assert_eq!(oa_st, StatusCode::OK);
    assert_eq!(oa_body["info"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(oa_body["paths"]["/auth/refresh"].is_object());
    assert!(oa_body["paths"]["/streams/{id}/live.mp4"].is_object());
    assert!(oa_body["paths"]["/system/update/status"].is_object());
    assert!(oa_body["paths"]["/system/update/apply"].is_object());
    assert!(oa_body["paths"]["/cameras"].is_object());
    assert!(oa_body["paths"]["/ws/events"].is_object());

    state.writer.shutdown().await;
}
