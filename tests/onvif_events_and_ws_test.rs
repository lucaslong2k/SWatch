use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use rusqlite::params;
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::events::system_event::SystemEvent;
use swatch::modules::cameras::onvif_event_listener::{
    EventDedupState, parse_pull_messages_notifications, parse_pull_point_address,
    process_incoming_camera_event, sanitise_topic,
};
use swatch::utils::ssrf_guard::is_probe_ipv4_safe;

#[test]
fn pullpoint_soap_parser_sanitizes_topic_and_deduplicates_events() {
    let sub_xml = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:tev="http://www.onvif.org/ver10/events/wsdl"><s:Body><tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa:Address>http://192.168.1.50/onvif/PullSub_1</wsa:Address></tev:SubscriptionReference></tev:CreatePullPointSubscriptionResponse></s:Body></s:Envelope>"#;
    assert_eq!(
        parse_pull_point_address(sub_xml).as_deref(),
        Some("http://192.168.1.50/onvif/PullSub_1")
    );

    assert_eq!(
        sanitise_topic("tns1:RuleEngine\n\r\tFAKE_INJECT   Motion"),
        "tns1:RuleEngine FAKE_INJECT Motion"
    );

    let pull_xml = r#"
    <s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:tt="http://www.onvif.org/ver10/schema">
      <s:Body>
        <tev:PullMessagesResponse xmlns:tev="http://www.onvif.org/ver10/events/wsdl">
          <wsnt:NotificationMessage>
            <wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic>
            <wsnt:Message><tt:Message>
              <tt:Source><tt:SimpleItem Name="VideoSourceConfigurationToken" Value="vs1"/></tt:Source>
              <tt:Data><tt:SimpleItem Name="IsMotion" Value="true"/></tt:Data>
            </tt:Message></wsnt:Message>
          </wsnt:NotificationMessage>
          <wsnt:NotificationMessage>
            <wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic>
            <wsnt:Message><tt:Message>
              <tt:Source><tt:SimpleItem Name="VideoSourceConfigurationToken" Value="vs1"/></tt:Source>
              <tt:Data><tt:SimpleItem Name="IsMotion" Value="false"/></tt:Data>
            </tt:Message></wsnt:Message>
          </wsnt:NotificationMessage>
          <wsnt:NotificationMessage>
            <wsnt:Topic>tns1:VideoSource/ImageTooDark/Tamper</wsnt:Topic>
            <wsnt:Message><tt:Message>
              <tt:Data><tt:SimpleItem Name="State" Value="true"/></tt:Data>
            </tt:Message></wsnt:Message>
          </wsnt:NotificationMessage>
        </tev:PullMessagesResponse>
      </s:Body>
    </s:Envelope>"#;

    let notifs = parse_pull_messages_notifications(pull_xml);
    assert_eq!(notifs.len(), 3);
    assert_eq!(notifs[0].event_type, "motion");
    assert!(notifs[0].active_state);
    assert!(!notifs[1].active_state);
    assert_eq!(notifs[2].event_type, "tamper");
    assert_eq!(notifs[2].severity, "crit");

    let mut dedup = EventDedupState::default();
    assert!(dedup.should_record_notification(&notifs[0], 1_000_000));
    // Same active topic inside cooldown suppressed
    assert!(!dedup.should_record_notification(&notifs[0], 1_005_000));
    // Inactive clears state without emitting
    assert!(!dedup.should_record_notification(&notifs[1], 1_006_000));
    // Subsequent active edge emits immediately
    assert!(dedup.should_record_notification(&notifs[0], 1_007_000));
}

#[test]
fn onvif_people_detector_assigns_person_label_and_warn_severity() {
    let tapo_people_xml = r#"
    <s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:tt="http://www.onvif.org/ver10/schema">
      <s:Body>
        <tev:PullMessagesResponse xmlns:tev="http://www.onvif.org/ver10/events/wsdl">
          <wsnt:NotificationMessage>
            <wsnt:Topic Dialect="http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet">tns1:RuleEngine/PeopleDetector/People</wsnt:Topic>
            <wsnt:Message><tt:Message>
              <tt:Source><tt:SimpleItem Name="VideoSourceConfigurationToken" Value="vs1"/></tt:Source>
              <tt:Data><tt:SimpleItem Name="IsPeople" Value="true"/></tt:Data>
            </tt:Message></wsnt:Message>
          </wsnt:NotificationMessage>
        </tev:PullMessagesResponse>
      </s:Body>
    </s:Envelope>"#;

    let notifs = parse_pull_messages_notifications(tapo_people_xml);
    assert_eq!(notifs.len(), 1);
    assert_eq!(notifs[0].label, "person");
    assert_eq!(notifs[0].severity, "warn");
    assert_eq!(notifs[0].severity_code, 2);
    assert_eq!(notifs[0].event_type, "onvif");
    assert_eq!(notifs[0].topic, "tns1:RuleEngine/PeopleDetector/People");
    assert!(notifs[0].active_state);
}

#[tokio::test]
async fn camera_event_persists_flags_segment_publishes_bus_and_respects_rbac() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let admin_pwd = boot.initial_admin_password.clone().unwrap();

    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool.clone(),
        writer.clone(),
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();

    let vol_id: i64 = pool
        .read(|conn| {
            conn.query_row("SELECT id FROM storage_volumes LIMIT 1", [], |r| r.get(0))
                .map_err(Into::into)
        })
        .unwrap();

    let (cam1_id, cam2_id, seg1_id) = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, record_mode, post_record_secs, created_at) \
                 VALUES('ev-cam-1', 'Front Gate', '192.168.1.10', 'rtsp://192.168.1.10/1', ?1, 0, 'events_only', 15, 1000)",
                params![vol_id],
            )?;
            let c1 = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES('ev-cam-2', 'Private Vault', '192.168.1.11', 'rtsp://192.168.1.11/1', ?1, 0, 1000)",
                params![vol_id],
            )?;
            let c2 = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO recording_segments(camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, duration_ms, size_bytes, video_codec, status, created_at) \
                 VALUES(?1, ?2, 'main', 'ev-cam-1/2026-11-27/test.mp4', 1700000000000, 1700000060000, 60000, 1024, 'h265', 'completed', 1000)",
                params![c1, vol_id],
            )?;
            let s1 = conn.last_insert_rowid();
            Ok((c1, c2, s1))
        })
        .await
        .unwrap();

    let mut rx = state.event_bus.subscribe();
    let parsed = parse_pull_messages_notifications(
        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2"><s:Body><tev:PullMessagesResponse xmlns:tev="http://www.onvif.org/ver10/events/wsdl"><wsnt:NotificationMessage><wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic></wsnt:NotificationMessage></tev:PullMessagesResponse></s:Body></s:Envelope>"#,
    );

    let ev1_id = process_incoming_camera_event(&state, cam1_id, &parsed[0], 1_700_000_010_000)
        .await
        .unwrap();
    let _ev2_id = process_incoming_camera_event(&state, cam2_id, &parsed[0], 1_700_000_020_000)
        .await
        .unwrap();

    // EventBus received CameraEvent + CameraRecordingTriggered
    let msg1 = rx.recv().await.unwrap();
    assert!(matches!(msg1, SystemEvent::CameraEvent { camera_id, .. } if camera_id == cam1_id));

    // Segment has_events flag updated
    let (has_ev, max_sev): (i64, i64) = pool
        .read(move |conn| {
            conn.query_row(
                "SELECT has_events, max_event_severity FROM recording_segments WHERE id = ?1",
                params![seg1_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(has_ev, 1);
    assert_eq!(max_sev, 2);

    let app = build_router(state.clone());

    // Login admin and create viewer permitted ONLY on cam1
    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username":"admin","password":admin_pwd}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let admin_tok = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(login_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    let u_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/users")
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username":"viewer1","password":"Viewer!1234","role":"viewer"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let viewer_id = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(u_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()["data"]["id"]
        .as_i64()
        .unwrap();

    let perm_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v1/camera-permissions")
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "subject_type": "user",
                        "subject_id": viewer_id,
                        "permissions": [{
                            "camera_id": cam1_id,
                            "can_view_live": true,
                            "can_view_playback": true,
                            "can_export": false,
                            "can_ptz": false,
                            "can_configure": false
                        }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(perm_resp.status(), StatusCode::OK);

    let v_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username":"viewer1","password":"Viewer!1234"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let v_tok = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(v_login.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Viewer lists events -> ONLY sees cam1 event (never cam2!)
    let v_events = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/events")
                .header("authorization", format!("Bearer {v_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(v_events.status(), StatusCode::OK);
    let ev_body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(v_events.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let items = ev_body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["camera_id"].as_i64().unwrap(), cam1_id);

    // Viewer cannot pin (needs configure RBAC) -> 403
    let v_pin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/events/{ev1_id}/pin"))
                .header("authorization", format!("Bearer {v_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(v_pin.status(), StatusCode::FORBIDDEN);

    // Admin pins event -> updates is_pinned = 1 on segment
    let a_pin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/events/{ev1_id}/pin"))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(a_pin.status(), StatusCode::OK);

    let pinned: i64 = pool
        .read(move |conn| {
            conn.query_row(
                "SELECT is_pinned FROM recording_segments WHERE id = ?1",
                params![seg1_id],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(pinned, 1);
}

fn find_non_loopback_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = sock.connect("192.168.1.1:80");
    if let Ok(addr) = sock.local_addr()
        && let std::net::IpAddr::V4(v4) = addr.ip()
        && is_probe_ipv4_safe(v4)
    {
        return Some(v4.to_string());
    }
    None
}

#[tokio::test]
async fn record_stream_validation_onvif_toggle_and_pullpoint_diagnostic_work() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let admin_pwd = boot.initial_admin_password.clone().unwrap();

    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool.clone(),
        writer.clone(),
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();
    let app = build_router(state.clone());

    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username":"admin","password":admin_pwd}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let admin_tok = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(login_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Selecting record_stream="sub" WITHOUT sub_rtsp_url must fail with 400 Bad Request
    let bad_create = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/cameras")
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "name": "BadSubCam",
                        "ip_address": "192.168.1.91",
                        "main_rtsp_url": "rtsp://192.168.1.91/main",
                        "record_stream": "sub",
                        "sync_time_onvif": false,
                        "enabled": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_create.status(), StatusCode::BAD_REQUEST);

    // Launch mock ONVIF PullPoint server on reachable host IP (or test SSRF-safe unreachable)
    let mock_ip = find_non_loopback_ipv4().unwrap_or_else(|| "192.168.254.253".to_string());
    let listener = TcpListener::bind("0.0.0.0:0").await.ok();
    let (mock_port, unsub_count, mock_handle) = if let Some(lst) = listener
        && find_non_loopback_ipv4().is_some()
    {
        let port = lst.local_addr().unwrap().port();
        let unsub = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let unsub_c = unsub.clone();
        let ip_c = mock_ip.clone();
        let h = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = lst.accept().await else {
                    break;
                };
                let uc = unsub_c.clone();
                let ip_inner = ip_c.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    if let Ok(n) = sock.read(&mut buf).await {
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let xml_body = if req.contains("CreatePullPointSubscription") {
                            format!(
                                r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:tev="http://www.onvif.org/ver10/events/wsdl"><s:Body><tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa:Address>http://{ip_inner}:{port}/onvif/Sub_1</wsa:Address></tev:SubscriptionReference></tev:CreatePullPointSubscriptionResponse></s:Body></s:Envelope>"#
                            )
                        } else {
                            if req.contains("Unsubscribe") {
                                uc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            }
                            r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><UnsubscribeResponse/></s:Body></s:Envelope>"#.to_string()
                        };
                        let http_resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            xml_body.len(),
                            xml_body
                        );
                        let _ = sock.write_all(http_resp.as_bytes()).await;
                    }
                });
            }
        });
        (Some(port), unsub, Some(h))
    } else {
        (
            None,
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            None,
        )
    };

    let events_xaddr = mock_port
        .map(|p| format!("http://{mock_ip}:{p}/onvif/event_service"))
        .unwrap_or_else(|| "http://192.168.1.92/onvif/event_service".to_string());

    // 2. Create camera with record_stream="sub" + sub_rtsp_url + onvif_events_enabled=false
    let ok_create = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/cameras")
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "name": "SubCam",
                        "ip_address": mock_ip,
                        "main_rtsp_url": format!("rtsp://{mock_ip}:65500/main"),
                        "sub_rtsp_url": format!("rtsp://{mock_ip}:65500/sub"),
                        "events_xaddr": events_xaddr,
                        "record_stream": "sub",
                        "onvif_events_enabled": false,
                        "sync_time_onvif": false,
                        "enabled": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_create.status(), StatusCode::OK);
    let cam_json = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(ok_create.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let cam_id = cam_json["data"]["id"].as_i64().unwrap();
    assert_eq!(cam_json["data"]["record_stream"], "sub");
    assert_eq!(cam_json["data"]["onvif_events_enabled"], false);
    assert!(
        !state
            .onvif_event_workers
            .lock()
            .await
            .contains_key(&cam_id),
        "ONVIF event worker must NOT run when onvif_events_enabled=false"
    );

    // 3. Clearing sub_rtsp_url while record_stream="sub" fails with 400
    let bad_update = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/cameras/{cam_id}"))
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "sub_rtsp_url": "" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_update.status(), StatusCode::BAD_REQUEST);

    // 4. Enabling onvif_events_enabled spawns worker, disabling stops it
    let enable_ev = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/cameras/{cam_id}"))
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "onvif_events_enabled": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(enable_ev.status(), StatusCode::OK);
    assert!(
        state
            .onvif_event_workers
            .lock()
            .await
            .contains_key(&cam_id),
        "ONVIF event worker should spawn when onvif_events_enabled=true"
    );

    let disable_ev = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/cameras/{cam_id}"))
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "onvif_events_enabled": false }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(disable_ev.status(), StatusCode::OK);
    assert!(
        !state
            .onvif_event_workers
            .lock()
            .await
            .contains_key(&cam_id),
        "ONVIF event worker must stop when onvif_events_enabled=false"
    );

    // 5. Diagnostic test-onvif-events (supported mock + refused unreachable endpoint)
    if mock_port.is_some() {
        let diag_ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/cameras/{cam_id}/test-onvif-events"))
                    .header("authorization", format!("Bearer {admin_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(diag_ok.status(), StatusCode::OK);
        let diag_json = serde_json::from_slice::<serde_json::Value>(
            &axum::body::to_bytes(diag_ok.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(diag_json["data"]["supported"], true);
        assert!(unsub_count.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    }

    let diag_fail = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/discovery/test-onvif-events")
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "events_xaddr": "http://192.0.2.254:65499/onvif/event_service",
                        "username": "admin",
                        "password": "pass"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(diag_fail.status(), StatusCode::OK);
    let fail_json = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(diag_fail.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(fail_json["data"]["supported"], false);

    // Clean stop camera worker before TempDir drops
    let del_cam = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/cameras/{cam_id}"))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_cam.status(), StatusCode::OK);

    if let Some(h) = mock_handle {
        h.abort();
    }
}
