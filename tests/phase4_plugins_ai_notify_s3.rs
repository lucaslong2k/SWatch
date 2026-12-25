use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use bytes::Bytes;
use http_body_util::BodyExt;
use jpeg_encoder::{ColorType, Encoder};
use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tower::ServiceExt;
use zune_jpeg::JpegDecoder;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::events::system_event::SystemEvent;
use swatch::extensions::notifier_trait::DispatchAlertPayload;
use swatch::extensions::offsite_uploader_trait::OffsiteEvidenceUploader;
use swatch::extensions::s3_evidence_uploader::S3EvidenceUploader;
use swatch::extensions::telegram_notifier::TelegramNotifier;
use swatch::extensions::webhook_channel::WebhookChannel;
use swatch::extensions::zalo_notifier::ZaloNotifier;
use swatch::modules::notifications::alert_rule_service::{
    AlertEvalContext, AlertRuleDto, evaluate_matching_rules,
};
use swatch::modules::notifications::notification_dispatcher::check_and_record_cooldown;
use swatch::modules::plugins::external_plugin_manager::process_camera_frame_with_plugins;
use swatch::utils::crypto_helper::{SECRET_MASK, create_jwt, hmac_sha256_hex};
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

fn make_red_jpeg(width: usize, height: usize) -> Vec<u8> {
    // Gradient scene: a solid-colour frame is (correctly) rejected by the
    // alert snapshot quality gate, so fixtures must look like a real scene.
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        for x in 0..width {
            let base = 50 + (x + y) * 140 / (width + height).max(1);
            rgb.push((base + 10) as u8);
            rgb.push(base as u8);
            rgb.push((base - 10) as u8);
        }
    }
    let mut encoded = Vec::new();
    let encoder = Encoder::new(&mut encoded, 90);
    encoder
        .encode(&rgb, width as u16, height as u16, ColorType::Rgb)
        .unwrap();
    encoded
}

#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct MockHttpReply {
    status_line: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn spawn_mock_http_server<F>(
    handler: F,
) -> (
    String,
    Arc<Mutex<Vec<RecordedHttpRequest>>>,
    tokio::task::JoinHandle<()>,
)
where
    F: Fn(&RecordedHttpRequest) -> MockHttpReply + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let rec_c = recorded.clone();
    let handler = Arc::new(handler);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let rec_conn = rec_c.clone();
            let handler_conn = handler.clone();
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(64 * 1024);
                let mut tmp = [0u8; 32 * 1024];
                let mut hdr_end = None;
                let mut expected_content_len = 0usize;

                loop {
                    match stream.read(&mut tmp).await {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if hdr_end.is_none()
                                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let end = pos + 4;
                                hdr_end = Some(end);
                                let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                                for line in hdr_str.lines().skip(1) {
                                    if let Some((k, v)) = line.split_once(':')
                                        && k.trim().eq_ignore_ascii_case("content-length")
                                    {
                                        expected_content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            if let Some(end) = hdr_end
                                && buf.len() >= end + expected_content_len
                            {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }

                let Some(end) = hdr_end else {
                    return;
                };
                let hdr_text = String::from_utf8_lossy(&buf[..end - 4]);
                let mut lines = hdr_text.lines();
                let req_line = lines.next().unwrap_or("GET / HTTP/1.1");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let target = parts.next().unwrap_or("/").to_string();

                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let body_end = (end + expected_content_len).min(buf.len());
                let req = RecordedHttpRequest {
                    method,
                    target,
                    headers,
                    body: buf[end..body_end].to_vec(),
                };
                let reply = handler_conn(&req);
                rec_conn.lock().await.push(req);

                let mut raw_resp = format!(
                    "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    reply.status_line,
                    reply.body.len()
                );
                for (hk, hv) in reply.headers {
                    raw_resp.push_str(&format!("{hk}: {hv}\r\n"));
                }
                raw_resp.push_str("\r\n");
                let _ = stream.write_all(raw_resp.as_bytes()).await;
                let _ = stream.write_all(&reply.body).await;
                let _ = stream.flush().await;
            });
        }
    });

    (format!("http://127.0.0.1:{port}"), recorded, handle)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn extract_multipart_file_bytes(body: &[u8], filename_hint: &str) -> Option<Vec<u8>> {
    let fname_pos = find_subslice(body, filename_hint.as_bytes())?;
    let header_end = find_subslice(&body[fname_pos..], b"\r\n\r\n")? + fname_pos + 4;
    let soi = find_subslice(&body[header_end..], &[0xFF, 0xD8, 0xFF])? + header_end;
    let boundary_end = find_subslice(&body[soi..], b"\r\n------SWatchBoundary")? + soi;
    Some(body[soi..boundary_end].to_vec())
}

#[tokio::test]
async fn test_plugin_crud_secret_masking_drop_oldest_eco_and_circuit_breaker() {
    let (_dir, state, app, admin_jwt) = setup_test_app().await;

    // 1. Always-500 failing mock AI server
    let (fail_url, _recs, srv_handle) = spawn_mock_http_server(|_req| MockHttpReply {
        status_line: "500 Internal Server Error",
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: br#"{"success":false,"error":"model crashed"}"#.to_vec(),
    })
    .await;

    // Create plugin with secret API key
    let (st, created) = send_json(
        &app,
        "POST",
        "/api/v1/plugins",
        &admin_jwt,
        Some(json!({
            "name": "Failing CPAI",
            "plugin_type": "codeproject_ai",
            "endpoint_url": fail_url,
            "max_fps": 5.0,
            "timeout_ms": 1500,
            "config": {
                "api_key": "cpai-real-secret-999",
                "min_confidence": 0.5
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "create plugin: {created}");
    let plugin_id = created["id"].as_i64().unwrap();
    assert_eq!(created["config"]["api_key"], SECRET_MASK);

    // PUT preserving masked secret & verify raw DB decrypt still holds original key
    let (st, updated) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/plugins/{plugin_id}"),
        &admin_jwt,
        Some(json!({
            "config": {
                "api_key": SECRET_MASK,
                "min_confidence": 0.6
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "update plugin: {updated}");
    let dec =
        swatch::modules::plugins::plugin_store::get_plugin_decrypted(&state, plugin_id).unwrap();
    assert_eq!(dec.config["api_key"], "cpai-real-secret-999");
    assert_eq!(dec.config["min_confidence"], 0.6);

    // 2. Verify Drop-Oldest capacity-1 slot per camera
    state
        .plugin_manager
        .enqueue_frame(false, 42, Bytes::from_static(b"frame_1"), "motion")
        .await;
    let replaced = state
        .plugin_manager
        .enqueue_frame(false, 42, Bytes::from_static(b"frame_2"), "motion")
        .await;
    assert!(replaced, "capacity-1 slot must overwrite older frame");
    assert_eq!(state.plugin_manager.pending_slot_count().await, 1);
    let drained = state.plugin_manager.drain_pending_slots().await;
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].jpeg_bytes.as_ref(), b"frame_2");

    // 3. Verify Eco Mode skips dispatch completely
    let img = Bytes::from(make_red_jpeg(160, 120));
    state.eco_power_save.store(true, Ordering::Relaxed);
    assert!(
        !state
            .plugin_manager
            .enqueue_frame(true, 1, img.clone(), "motion")
            .await
    );
    let evs = process_camera_frame_with_plugins(&state, 1, img.clone(), true)
        .await
        .unwrap();
    assert!(evs.is_empty());
    state.eco_power_save.store(false, Ordering::Relaxed);

    // 4. Verify 5 consecutive failures open the Circuit Breaker for 30s and publish SystemEvent
    let mut rx = state.event_bus.subscribe();
    for _ in 0..5 {
        let _ = process_camera_frame_with_plugins(&state, 1, img.clone(), true).await;
    }

    assert!(
        state
            .plugin_manager
            .is_circuit_open(plugin_id, unix_now_ms())
            .await
    );
    let (st, list_val) = send_json(&app, "GET", "/api/v1/plugins", &admin_jwt, None).await;
    assert_eq!(st, StatusCode::OK);
    let found = list_val
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == plugin_id)
        .unwrap();
    assert_eq!(found["last_status"], "circuit_open");

    let mut got_circuit_event = false;
    while let Ok(ev) = rx.try_recv() {
        if let SystemEvent::PluginCircuitOpened { plugin_id: eid, .. } = ev
            && eid == plugin_id
        {
            got_circuit_event = true;
        }
    }
    assert!(
        got_circuit_event,
        "SystemEvent::PluginCircuitOpened must be emitted"
    );

    srv_handle.abort();
}

#[tokio::test]
async fn test_codeproject_ai_bottom_center_zone_filtering_privacy_mask_and_thumbnail() {
    let (_dir, state, app, admin_jwt) = setup_test_app().await;

    // Insert camera + privacy_mask (top-left 0..0.4 x 0..0.4) + detection zone (bottom-right 0.5..1.0 x 0.5..1.0)
    let now = unix_now_ms();
    let cam_id = state.writer.exec_blocking(move |conn| {
        let vol_id: i64 = conn.query_row("SELECT id FROM storage_volumes LIMIT 1", [], |r| r.get(0))?;
        conn.execute(
            "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, username, password_enc, detect_source, storage_volume_id, created_at) \
             VALUES('cam-uuid-ai-test', 'AI Front Gate', '192.168.1.90', 'rtsp://192.168.1.90/stream1', 'admin', '', 'both', ?1, ?2)",
            params![vol_id, now],
        )?;
        let cid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO zones(camera_id, name, zone_type, polygon_norm_json, target_labels_json, min_confidence, color_hex, enabled, created_at) \
             VALUES(?1, 'Hide Porch Window', 'privacy_mask', '[[0.0,0.0],[0.45,0.0],[0.45,0.45],[0.0,0.45]]', '[]', 0.0, '#1E293B', 1, ?2)",
            params![cid, now],
        )?;
        conn.execute(
            "INSERT INTO zones(camera_id, name, zone_type, polygon_norm_json, target_labels_json, min_confidence, color_hex, enabled, created_at) \
             VALUES(?1, 'Driveway Entry', 'detection', '[[0.5,0.5],[1.0,0.5],[1.0,1.0],[0.5,1.0]]', '[\"person\"]', 0.6, '#10B981', 1, ?2)",
            params![cid, now],
        )?;
        Ok(cid)
    }).unwrap();

    // Mock CodeProject.AI server returning ping + 3 predictions
    let (ai_url, recs, srv_handle) = spawn_mock_http_server(|req| {
        if req.target.starts_with("/v1/status/ping") {
            return MockHttpReply {
                status_line: "200 OK",
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: br#"{"success":true,"message":"CodeProject.AI Ready"}"#.to_vec(),
            };
        }
        MockHttpReply {
            status_line: "200 OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: json!({
                "success": true,
                "predictions": [
                    {
                        "label": "person",
                        "confidence": 0.91,
                        "x_min": 0.65,
                        "y_min": 0.55,
                        "x_max": 0.85,
                        "y_max": 0.90
                    },
                    {
                        "label": "car",
                        "confidence": 0.95,
                        "x_min": 0.10,
                        "y_min": 0.10,
                        "x_max": 0.30,
                        "y_max": 0.35
                    },
                    {
                        "label": "person",
                        "confidence": 0.32,
                        "x_min": 0.60,
                        "y_min": 0.60,
                        "x_max": 0.80,
                        "y_max": 0.80
                    }
                ]
            })
            .to_string()
            .into_bytes(),
        }
    })
    .await;

    let (st, created) = send_json(
        &app,
        "POST",
        "/api/v1/plugins",
        &admin_jwt,
        Some(json!({
            "name": "Local CPAI",
            "plugin_type": "codeproject_ai",
            "endpoint_url": ai_url,
            "max_fps": 5.0,
            "timeout_ms": 2000,
            "config": { "min_confidence": 0.25 }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let pid = created["id"].as_i64().unwrap();

    // Verify 1-tap health test
    let (st, test_res) = send_json(
        &app,
        "POST",
        &format!("/api/v1/plugins/{pid}/test"),
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(test_res["healthy"], true);
    assert_eq!(test_res["status"], "online");

    // Process frame
    let raw_red = Bytes::from(make_red_jpeg(160, 120));
    let event_ids = process_camera_frame_with_plugins(&state, cam_id, raw_red, true)
        .await
        .unwrap();
    assert_eq!(event_ids.len(), 1);
    let eid = event_ids[0];

    // Inspect uploaded JPEG sent to CodeProject.AI to guarantee top-left privacy_mask is redacted black
    let captured = recs.lock().await;
    let detect_req = captured
        .iter()
        .find(|r| r.target == "/v1/vision/detection")
        .expect("POST /v1/vision/detection expected");
    let uploaded_jpeg = extract_multipart_file_bytes(&detect_req.body, "frame.jpg")
        .expect("multipart image JPEG bytes expected");

    let mut dec = JpegDecoder::new(&uploaded_jpeg);
    let pixels = dec.decode().unwrap();
    let (w, h) = dec.dimensions().unwrap();
    let stride = if pixels.len() == w * h * 4 { 4 } else { 3 };
    let masked_px = (15 * w + 20) * stride; // inside [0..0.45, 0..0.45]
    assert!(
        pixels[masked_px] < 20 && pixels[masked_px + 1] < 20 && pixels[masked_px + 2] < 20,
        "privacy_mask region must be redacted black before external AI dispatch, got {:?}",
        &pixels[masked_px..masked_px + 3]
    );
    let clear_px = (90 * w + 120) * stride; // bottom-right unmasked gradient
    assert!(
        pixels[clear_px] > 140,
        "unmasked area must retain signal, got {:?}",
        &pixels[clear_px..clear_px + 3]
    );

    // Query events API by event_type=ai_object&label=person
    let (st, ev_list) = send_json(
        &app,
        "GET",
        "/api/v1/events?event_type=ai_object&label=person",
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let items = ev_list["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["label"], "person");
    assert!(items[0]["zone_id"].as_i64().is_some());
    let boxes: Value = serde_json::from_str(items[0]["bbox_json"].as_str().unwrap()).unwrap();
    assert_eq!(
        boxes.as_array().unwrap().len(),
        1,
        "only the zone-matched high-conf person must persist"
    );

    // Fetch redacted thumbnail HTTP endpoint
    let thumb_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/events/{eid}/thumbnail.jpg"))
                .header("authorization", format!("Bearer {admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(thumb_resp.status(), StatusCode::OK);
    assert_eq!(
        thumb_resp.headers().get("content-type").unwrap(),
        "image/jpeg"
    );

    srv_handle.abort();
}

#[tokio::test]
async fn test_multi_channel_notifiers_and_rules_modes_snooze_cooldown() {
    let (_dir, state, app, admin_jwt) = setup_test_app().await;

    let (mock_url, recs, srv_handle) = spawn_mock_http_server(|_req| MockHttpReply {
        status_line: "200 OK",
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: br#"{"ok":true,"error":0}"#.to_vec(),
    })
    .await;

    let jpeg = make_red_jpeg(64, 48);
    let fake_clip = b"\x00\x00\x00\x18ftypisom";
    let alert = DispatchAlertPayload {
        camera_id: 1,
        camera_name: "Front <Cam>".to_string(),
        title: "Person detected & alert".to_string(),
        message: "Confidence 92% <urgent>".to_string(),
        snapshot_path: None,
        clip_path: None,
        timestamp_ms: unix_now_ms(),
    };

    // 1. Telegram (sendPhoto + sendVideo + HTML escaping)
    let tg = TelegramNotifier::from_config_json(&json!({
        "bot_token": "999:TESTTOKEN",
        "chat_id": "-1001",
        "api_base_url": mock_url
    }))
    .unwrap();
    tg.send_alert_with_media(&alert, Some(&jpeg), Some(fake_clip))
        .await
        .unwrap();

    // 2. Zalo Bot, Zalo OA v3, Zalo Bridge
    let z_bot = ZaloNotifier::from_channel_and_config(
        "zalo_bot",
        &json!({ "webhook_url": format!("{mock_url}/zalo/bot"), "chat_id": "g1" }),
    )
    .unwrap();
    z_bot
        .send_alert_with_snapshot(&alert, Some(&jpeg))
        .await
        .unwrap();

    let z_oa = ZaloNotifier::from_channel_and_config(
        "zalo_oa",
        &json!({
            "access_token": "zalo_oa_tok_123",
            "recipient_id": "uid_456",
            "api_url": format!("{mock_url}/zalo/oa")
        }),
    )
    .unwrap();
    z_oa.send_alert_with_snapshot(&alert, Some(&jpeg))
        .await
        .unwrap();

    let z_bridge = ZaloNotifier::from_channel_and_config(
        "zalo_bridge",
        &json!({
            "bridge_url": format!("{mock_url}/zalo/bridge"),
            "recipient_id": "0909000111",
            "bridge_token": "bridge_sec"
        }),
    )
    .unwrap();
    z_bridge
        .send_alert_with_snapshot(&alert, Some(&jpeg))
        .await
        .unwrap();

    // 3. Discord Embed + Signed Generic Webhook HMAC-SHA256
    let discord = WebhookChannel::from_channel_and_config(
        "discord",
        &json!({ "webhook_url": format!("{mock_url}/discord") }),
    )
    .unwrap();
    discord
        .send_alert_with_snapshot(&alert, Some(&jpeg))
        .await
        .unwrap();

    let hook = WebhookChannel::from_channel_and_config(
        "webhook",
        &json!({
            "url": format!("{mock_url}/webhook"),
            "secret": "my_hmac_secret"
        }),
    )
    .unwrap();
    hook.send_alert_with_snapshot(&alert, Some(&jpeg))
        .await
        .unwrap();

    let log = recs.lock().await;
    assert!(
        log.iter()
            .any(|r| r.target == "/bot999:TESTTOKEN/sendPhoto")
    );
    assert!(
        log.iter()
            .any(|r| r.target == "/bot999:TESTTOKEN/sendVideo")
    );
    let oa_req = log.iter().find(|r| r.target == "/zalo/oa").unwrap();
    assert_eq!(
        oa_req.headers.get("access_token").unwrap(),
        "zalo_oa_tok_123"
    );
    let br_req = log.iter().find(|r| r.target == "/zalo/bridge").unwrap();
    assert_eq!(br_req.headers.get("x-bridge-token").unwrap(), "bridge_sec");
    let disc_req = log.iter().find(|r| r.target == "/discord").unwrap();
    assert!(find_subslice(&disc_req.body, b"payload_json").is_some());
    let wh_req = log.iter().find(|r| r.target == "/webhook").unwrap();
    let sig_hdr = wh_req.headers.get("x-swatch-signature").unwrap();
    let expected_sig = format!(
        "sha256={}",
        hmac_sha256_hex(b"my_hmac_secret", &wh_req.body)
    );
    assert_eq!(sig_hdr, &expected_sig);
    drop(log);

    // 4. API CRUD for zalo_bridge + secret masking + 1-tap test
    let (st, ch_created) = send_json(
        &app,
        "POST",
        "/api/v1/notifications/channels",
        &admin_jwt,
        Some(json!({
            "name": "Zalo Bridge Nha",
            "channel_type": "zalo_bridge",
            "cooldown_secs": 45,
            "attach_snapshot": true,
            "config": {
                "bridge_url": format!("{mock_url}/zalo/bridge-api"),
                "recipient_id": "group_1",
                "bridge_token": "secret_bridge_xyz"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "create zalo_bridge: {ch_created}");
    assert_eq!(ch_created["channel_type"], "zalo_bridge");
    assert_eq!(ch_created["config"]["bridge_token"], SECRET_MASK);
    let ch_id = ch_created["id"].as_i64().unwrap();

    let (st, test_ch) = send_json(
        &app,
        "POST",
        &format!("/api/v1/notifications/channels/{ch_id}/test"),
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "test channel: {test_ch}");
    assert_eq!(test_ch["ok"], true);

    // 5. AlertRules matching (Home/Away/Night + Snooze + Urgent Infra Bypass) & Cooldown
    let rules = vec![AlertRuleDto {
        id: 1,
        name: "Away Person".into(),
        camera_id: Some(1),
        zone_id: None,
        active_modes: vec!["away".into(), "night".into()],
        trigger_types: vec!["ai_object".into(), "ac_power_lost".into()],
        target_labels: vec!["person".into()],
        min_confidence: 0.6,
        schedule: json!({}),
        channel_ids: vec![ch_id],
        sync_offsite: true,
        enabled: true,
        created_at: unix_now_ms(),
    }];
    let now = unix_now_ms();
    assert_eq!(
        evaluate_matching_rules(
            &rules,
            &AlertEvalContext {
                camera_id: Some(1),
                zone_id: None,
                event_type: "ai_object".into(),
                label: "person".into(),
                confidence: 0.85,
                alert_mode: "home".into(),
                is_snoozed: false,
                timestamp_ms: now,
            }
        )
        .len(),
        0,
        "Home mode must ignore Away/Night AI rule"
    );
    assert_eq!(
        evaluate_matching_rules(
            &rules,
            &AlertEvalContext {
                camera_id: Some(1),
                zone_id: None,
                event_type: "ai_object".into(),
                label: "person".into(),
                confidence: 0.85,
                alert_mode: "away".into(),
                is_snoozed: true,
                timestamp_ms: now,
            }
        )
        .len(),
        0,
        "Snooze must suppress standard AI alert"
    );
    assert_eq!(
        evaluate_matching_rules(
            &rules,
            &AlertEvalContext {
                camera_id: None,
                zone_id: None,
                event_type: "ac_power_lost".into(),
                label: "ac_power_lost".into(),
                confidence: 1.0,
                alert_mode: "home".into(),
                is_snoozed: true,
                timestamp_ms: now,
            }
        )
        .len(),
        1,
        "Urgent AC power loss must bypass Snooze"
    );

    assert!(check_and_record_cooldown(&state, ch_id, 1, "ai_object", "person", 30, 100_000).await);
    assert!(!check_and_record_cooldown(&state, ch_id, 1, "ai_object", "person", 30, 110_000).await);
    assert!(check_and_record_cooldown(&state, ch_id, 1, "ai_object", "person", 30, 131_000).await);

    srv_handle.abort();
}

#[tokio::test]
async fn test_s3_sigv4_put_multipart_and_retry_offsite_endpoint() {
    let (dir, state, app, admin_jwt) = setup_test_app().await;
    let multipart_seen = Arc::new(AtomicBool::new(false));
    let mp_c = multipart_seen.clone();

    let (s3_url, s3_recs, srv_handle) = spawn_mock_http_server(move |req| {
        let auth_ok = req
            .headers
            .get("authorization")
            .is_some_and(|v| v.starts_with("AWS4-HMAC-SHA256 "));
        if !auth_ok {
            return MockHttpReply {
                status_line: "403 Forbidden",
                headers: vec![],
                body: b"<Error><Code>AccessDenied</Code></Error>".to_vec(),
            };
        }
        if req.method == "HEAD" {
            return MockHttpReply {
                status_line: "200 OK",
                headers: vec![],
                body: vec![],
            };
        }
        if req.method == "POST" && req.target.contains("uploads=") {
            mp_c.store(true, Ordering::Relaxed);
            return MockHttpReply {
                status_line: "200 OK",
                headers: vec![("Content-Type".into(), "application/xml".into())],
                body: b"<InitiateMultipartUploadResult><UploadId>up_phase4</UploadId></InitiateMultipartUploadResult>".to_vec(),
            };
        }
        if req.method == "PUT" && req.target.contains("partNumber=") {
            return MockHttpReply {
                status_line: "200 OK",
                headers: vec![("ETag".into(), "\"etag_part\"".into())],
                body: vec![],
            };
        }
        if req.method == "POST" && req.target.contains("uploadId=") {
            return MockHttpReply {
                status_line: "200 OK",
                headers: vec![("Content-Type".into(), "application/xml".into())],
                body: b"<CompleteMultipartUploadResult></CompleteMultipartUploadResult>".to_vec(),
            };
        }
        MockHttpReply {
            status_line: "200 OK",
            headers: vec![("ETag".into(), "\"etag_put\"".into())],
            body: vec![],
        }
    })
    .await;

    let (st, plugin_res) = send_json(
        &app,
        "POST",
        "/api/v1/plugins",
        &admin_jwt,
        Some(json!({
            "name": "R2 Offsite",
            "plugin_type": "s3_offsite",
            "endpoint_url": s3_url,
            "config": {
                "provider_preset": "cloudflare_r2",
                "bucket": "swatch-bucket",
                "region": "auto",
                "access_key_id": "R2ACCESS",
                "secret_access_key": "R2SECRETKEY",
                "key_prefix": "nvr",
                "force_path_style": true
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "create s3 plugin: {plugin_res}");
    let s3_id = plugin_res["id"].as_i64().unwrap();

    let (st, head_res) = send_json(
        &app,
        "POST",
        &format!("/api/v1/plugins/{s3_id}/test"),
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "head_bucket test: {head_res}");
    assert_eq!(head_res["healthy"], true);

    // 1. Streaming MultipartUpload > 8 MiB (9 MiB in-memory cursor, 0 temp files)
    let uploader = S3EvidenceUploader::from_plugin_config(
        &s3_url,
        &json!({
            "bucket": "swatch-bucket",
            "region": "auto",
            "access_key_id": "R2ACCESS",
            "secret_access_key": "R2SECRETKEY",
            "key_prefix": "nvr",
            "force_path_style": true
        }),
    )
    .unwrap();
    let nine_mib = vec![0x42u8; 9 * 1024 * 1024];
    let reader: Pin<Box<dyn AsyncRead + Send>> = Box::pin(std::io::Cursor::new(nine_mib));
    let mp_key = uploader
        .upload_evidence("1/clip_9mb.mp4", reader, 0)
        .await
        .unwrap();
    assert_eq!(mp_key, "nvr/1/clip_9mb.mp4");
    assert!(multipart_seen.load(Ordering::Relaxed));

    // 2. Retry Offsite endpoint updates events.offsite_sync_status -> 'synced'
    let now = unix_now_ms();
    std::fs::create_dir_all(dir.path().join("thumbnails")).unwrap();
    let thumb_rel = "thumbnails/offsite-ev.jpg";
    std::fs::write(dir.path().join(thumb_rel), make_red_jpeg(48, 36)).unwrap();

    let ev_id = state.writer.exec_blocking(move |conn| {
        let vol_id: i64 = conn.query_row("SELECT id FROM storage_volumes LIMIT 1", [], |r| r.get(0))?;
        conn.execute(
            "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, username, password_enc, storage_volume_id, created_at) \
             VALUES('cam-uuid-s3-test', 'Gate Cam', '192.168.1.95', 'rtsp://192.168.1.95/s1', 'admin', '', ?1, ?2)",
            params![vol_id, now],
        )?;
        let cid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO events(event_uuid, camera_id, event_type, label, confidence, start_time_ms, end_time_ms, thumbnail_path, offsite_sync_status, created_at) \
             VALUES('offsite-ev-uuid', ?1, 'ai_object', 'person', 0.94, ?2, ?2, ?3, 'failed', ?2)",
            params![cid, now, thumb_rel],
        )?;
        Ok(conn.last_insert_rowid())
    }).unwrap();

    let (st, retry_res) = send_json(
        &app,
        "POST",
        &format!("/api/v1/events/{ev_id}/retry-offsite"),
        &admin_jwt,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "retry offsite: {retry_res}");
    assert_eq!(retry_res["offsite_sync_status"], "synced");
    assert!(
        retry_res["offsite_object_key"]
            .as_str()
            .unwrap()
            .contains("offsite-ev-uuid.jpg")
    );

    let reqs = s3_recs.lock().await;
    assert!(
        reqs.iter()
            .any(|r| r.method == "PUT" && r.target.contains("partNumber=2"))
    );
    assert!(
        reqs.iter()
            .any(|r| r.method == "PUT" && r.target.contains("offsite-ev-uuid.jpg"))
    );

    srv_handle.abort();
}
