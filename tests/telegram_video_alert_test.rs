//! End-to-end checks for Telegram alert video attachment using a local mock
//! HTTP server only. No real Telegram, camera, or credentials are involved.

use std::collections::HashMap;
use std::path::Path;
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
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tower::ServiceExt;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::extensions::notifier_trait::DispatchAlertPayload;
use swatch::extensions::telegram_notifier::{MAX_TELEGRAM_CLIP_BYTES, TelegramNotifier};
use swatch::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use swatch::modules::notifications::notification_dispatcher::dispatch_event_by_id;
use swatch::modules::storage::micro_fmp4_writer::{
    MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig,
};
use swatch::utils::crypto_helper::create_jwt;
use swatch::utils::time_formatter::unix_now_ms;

#[derive(Debug, Clone)]
struct Recorded {
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn spawn_mock(
    fail_video: Arc<AtomicBool>,
) -> (
    String,
    Arc<Mutex<Vec<Recorded>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let rec = recorded.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let rec = rec.clone();
            let fail_video = fail_video.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 32 * 1024];
                let mut hdr_end = None;
                let mut content_len = 0usize;
                loop {
                    match stream.read(&mut tmp).await {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if hdr_end.is_none()
                                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                hdr_end = Some(pos + 4);
                                for line in String::from_utf8_lossy(&buf[..pos]).lines().skip(1) {
                                    if let Some((k, v)) = line.split_once(':')
                                        && k.trim().eq_ignore_ascii_case("content-length")
                                    {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            if let Some(end) = hdr_end
                                && buf.len() >= end + content_len
                            {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }
                let Some(end) = hdr_end else { return };
                let head = String::from_utf8_lossy(&buf[..end]).to_string();
                let mut lines = head.lines();
                let target = lines
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let is_video = target.ends_with("/sendVideo");
                rec.lock().await.push(Recorded {
                    target,
                    headers,
                    body: buf[end..].to_vec(),
                });
                let (status, body): (&str, &[u8]) = if is_video && fail_video.load(Ordering::SeqCst)
                {
                    (
                        "500 Internal Server Error",
                        br#"{"ok":false,"description":"mock video failure"}"#,
                    )
                } else {
                    ("200 OK", br#"{"ok":true}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(body).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), recorded, handle)
}

fn gradient_jpeg(width: usize, height: usize) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        for x in 0..width {
            let base = 50 + (x + y) * 140 / (width + height).max(1);
            rgb.push((base + 10) as u8);
            rgb.push(base as u8);
            rgb.push((base - 10) as u8);
        }
    }
    let mut out = Vec::new();
    Encoder::new(&mut out, 90)
        .encode(&rgb, width as u16, height as u16, ColorType::Rgb)
        .unwrap();
    out
}

fn alert() -> DispatchAlertPayload {
    DispatchAlertPayload {
        camera_id: 1,
        camera_name: "Cổng <trước>".into(),
        title: "Phát hiện người".into(),
        message: "Độ tin cậy 92%".into(),
        snapshot_path: None,
        clip_path: None,
        timestamp_ms: unix_now_ms(),
    }
}

fn notifier(mock_url: &str) -> TelegramNotifier {
    TelegramNotifier::from_config_json(&json!({
        "bot_token": "999:TESTTOKEN",
        "chat_id": "-100123",
        "message_thread_id": 42,
        "api_base_url": mock_url
    }))
    .unwrap()
}

fn contains(body: &[u8], needle: &[u8]) -> bool {
    body.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn telegram_sends_photo_then_streaming_video_with_thread_and_caption() {
    let (url, recs, handle) = spawn_mock(Arc::new(AtomicBool::new(false))).await;
    let jpeg = gradient_jpeg(96, 64);
    let clip = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isomiso2evidence";
    notifier(&url)
        .send_alert_with_media(&alert(), Some(&jpeg), Some(clip))
        .await
        .unwrap();
    let log = recs.lock().await;
    assert_eq!(log.len(), 2, "expected sendPhoto then sendVideo: {log:?}");
    assert_eq!(log[0].target, "/bot999:TESTTOKEN/sendPhoto");
    assert_eq!(log[1].target, "/bot999:TESTTOKEN/sendVideo");
    for req in log.iter() {
        assert!(
            req.headers
                .get("content-type")
                .is_some_and(|v| v.starts_with("multipart/form-data; boundary=")),
            "multipart content type: {:?}",
            req.headers
        );
        assert!(contains(&req.body, b"name=\"chat_id\""));
        assert!(contains(&req.body, b"-100123"));
        assert!(contains(&req.body, b"name=\"message_thread_id\""));
        assert!(contains(&req.body, b"42"));
        assert!(contains(&req.body, "Phát hiện người".as_bytes()));
        assert!(contains(&req.body, "Cổng &lt;trước&gt;".as_bytes()));
    }
    assert!(contains(
        &log[0].body,
        b"name=\"photo\"; filename=\"snapshot.jpg\""
    ));
    assert!(contains(&log[0].body, b"Content-Type: image/jpeg"));
    assert!(contains(
        &log[1].body,
        b"name=\"video\"; filename=\"evidence.mp4\""
    ));
    assert!(contains(&log[1].body, b"Content-Type: video/mp4"));
    assert!(contains(&log[1].body, b"name=\"supports_streaming\""));
    assert!(contains(&log[1].body, b"ftypisom"));
    handle.abort();
}

#[tokio::test]
async fn telegram_missing_or_oversize_clip_still_sends_photo_only() {
    let (url, recs, handle) = spawn_mock(Arc::new(AtomicBool::new(false))).await;
    let jpeg = gradient_jpeg(96, 64);
    let tg = notifier(&url);
    tg.send_alert_with_media(&alert(), Some(&jpeg), None)
        .await
        .unwrap();
    let oversize = vec![0u8; MAX_TELEGRAM_CLIP_BYTES + 1];
    tg.send_alert_with_media(&alert(), Some(&jpeg), Some(&oversize))
        .await
        .unwrap();
    // No usable photo: text first, then the clip.
    tg.send_alert_with_media(&alert(), None, Some(b"\x00\x00\x00\x18ftypisom"))
        .await
        .unwrap();
    let log = recs.lock().await;
    let targets: Vec<&str> = log.iter().map(|r| r.target.as_str()).collect();
    assert_eq!(
        targets,
        vec![
            "/bot999:TESTTOKEN/sendPhoto",
            "/bot999:TESTTOKEN/sendPhoto",
            "/bot999:TESTTOKEN/sendMessage",
            "/bot999:TESTTOKEN/sendVideo",
        ]
    );
    handle.abort();
}

#[tokio::test]
async fn telegram_video_failure_after_photo_is_reported_once() {
    let (url, recs, handle) = spawn_mock(Arc::new(AtomicBool::new(true))).await;
    let jpeg = gradient_jpeg(96, 64);
    let err = notifier(&url)
        .send_alert_with_media(&alert(), Some(&jpeg), Some(b"\x00\x00\x00\x18ftypisom"))
        .await
        .expect_err("video failure must surface");
    assert!(err.to_string().contains("sendVideo"), "error: {err}");
    assert!(
        err.to_string().starts_with("partial_delivery:"),
        "partial marker stops whole-alert retry: {err}"
    );
    let log = recs.lock().await;
    assert_eq!(log.len(), 4, "photo once, video retried 3x: {log:?}");
    assert!(log[0].target.ends_with("/sendPhoto"));
    assert!(log[1..].iter().all(|r| r.target.ends_with("/sendVideo")));
    handle.abort();
}

async fn setup_app() -> (TempDir, AppState, Router, String) {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
        .await
        .unwrap();
    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool,
        writer,
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();
    let jwt = create_jwt(&state.jwt_secret, 1, "admin", "admin", 3600).unwrap();
    let app = build_router(state.clone());
    (dir, state, app, jwt)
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
    (status, serde_json::from_slice(&bytes).unwrap_or(json!({})))
}

fn minimal_h264_avc1_box() -> Vec<u8> {
    let sps: &[u8] = &[0x67, 0x42, 0xC0, 0x0D, 0xDA, 0x04, 0x47, 0x9E];
    let pps: &[u8] = &[0x68, 0xCE, 0x3C, 0x80];
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    let avcc_len = (8 + avcc.len()) as u32;
    let total = (8 + 78 + avcc_len as usize) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(b"avc1");
    out.extend_from_slice(&[0u8; 6]);
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]);
    out.extend_from_slice(&64u16.to_be_bytes());
    out.extend_from_slice(&64u16.to_be_bytes());
    out.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    out.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&[0u8; 32]);
    out.extend_from_slice(&0x0018u16.to_be_bytes());
    out.extend_from_slice(&(-1i16).to_be_bytes());
    out.extend_from_slice(&avcc_len.to_be_bytes());
    out.extend_from_slice(b"avcC");
    out.extend_from_slice(&avcc);
    out
}

/// Write ~4s of synthetic H.264+G.711 recording; returns (camera_id, base_ms).
async fn write_synthetic_recording(state: &AppState) -> (i64, i64) {
    let now_ms = unix_now_ms();
    let base_ms = now_ms - 60_000;
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, has_ptz, has_audio, has_two_way_audio, enabled, status, created_at)
         VALUES('cam-video-1', 'Video Cam', '192.0.2.20', 80, 554, 'Test', 'T1', 'admin', '', 'retina', 'rtsp://127.0.0.1:5999/main', 'rtsp://127.0.0.1:5999/sub', 1, 'tcp', 'always', '{}', 'main', 1, 0, 1, 1, 1, 'recording', ?1)",
        params![now_ms],
    )
    .unwrap();
    let cam_id = conn.last_insert_rowid();
    let (vol_id, vol_uuid, mount_path): (i64, String, String) = conn
        .query_row(
            "SELECT id, uuid, mount_path FROM storage_volumes LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    drop(conn);

    let entry = minimal_h264_avc1_box();
    let codec = Arc::new(StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 64,
        height: 64,
        fps: 25,
        video_sample_entry: entry.clone(),
        pixel_aspect_ratio: None,
        param_fingerprint: entry,
        audio_codec: Some(AudioCodecType::Pcma),
        audio_sample_rate: 8_000,
        audio_channels: 1,
        audio_sample_entry: None,
    });
    let mut writer = MicroFmp4Writer::new(
        state.pool.clone(),
        state.writer.clone(),
        state.event_bus.clone(),
        state.db_uuid.clone(),
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: "cam-video-1".into(),
            stream_type: "main".into(),
            record_mode: "always".into(),
            record_schedule_json: "{}".into(),
            rotate_secs: 60,
            rotate_offset_sec: 0,
        },
        WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: vol_uuid,
            mount_path: Path::new(&mount_path).to_path_buf(),
            min_free_percent: 0.0,
            reserved_free_bytes: 0,
        },
    );
    let mut dts_v = 0i64;
    let mut dts_a = 0i64;
    for frame in 0..100i64 {
        let wall = base_ms + frame * 40;
        let nal: &[u8] = if frame % 50 == 0 {
            &[0x65, 0x88, 0x84, 0x21, 0xA0, 0x11, 0x22, 0x33]
        } else {
            &[0x41, 0x9A, 0x24, 0x11, 0x22]
        };
        let mut data = Vec::new();
        data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        data.extend_from_slice(nal);
        writer
            .write_packet(&MediaPacket {
                track: PacketTrack::Video,
                is_keyframe: frame % 50 == 0,
                pts_90k: dts_v,
                dts_90k: dts_v,
                duration_90k: 3_600,
                wall_clock_ms: wall,
                session_epoch: 1,
                rtp_loss: 0,
                data: Bytes::from(data),
                codec_info: Some(codec.clone()),
            })
            .unwrap();
        dts_v += 3_600;
        for sub in 0..2 {
            writer
                .write_packet(&MediaPacket {
                    track: PacketTrack::Audio,
                    is_keyframe: true,
                    pts_90k: dts_a,
                    dts_90k: dts_a,
                    duration_90k: 160,
                    wall_clock_ms: wall + sub * 20,
                    session_epoch: 1,
                    rtp_loss: 0,
                    data: Bytes::from(vec![0xD5u8; 160]),
                    codec_info: Some(codec.clone()),
                })
                .unwrap();
            dts_a += 160;
        }
    }
    writer.flush_and_close().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    (cam_id, base_ms)
}

#[tokio::test]
async fn dispatch_event_with_attach_clip_sends_spliced_mp4_to_telegram() {
    let (dir, state, app, jwt) = setup_app().await;
    let (mock_url, recs, handle) = spawn_mock(Arc::new(AtomicBool::new(false))).await;
    let (cam_id, base_ms) = write_synthetic_recording(&state).await;

    // Validated thumbnail on disk so the photo leg does not need a camera.
    let thumb_rel = "thumbs/video-alert.jpg";
    let thumb_abs = dir.path().join(thumb_rel);
    std::fs::create_dir_all(thumb_abs.parent().unwrap()).unwrap();
    std::fs::write(&thumb_abs, gradient_jpeg(96, 64)).unwrap();

    let (st, channel) = send_json(
        &app,
        "POST",
        "/api/v1/notifications/channels",
        &jwt,
        Some(json!({
            "name": "Telegram Video",
            "channel_type": "telegram",
            "cooldown_secs": 0,
            "attach_snapshot": true,
            "attach_clip": true,
            "config": {
                "bot_token": "999:TESTTOKEN",
                "chat_id": "-100123",
                "message_thread_id": 42,
                "api_base_url": mock_url
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "create channel: {channel}");
    assert_eq!(channel["attach_clip"], true);
    let channel_id = channel["id"].as_i64().unwrap();

    let (st, rule) = send_json(
        &app,
        "POST",
        "/api/v1/notifications/rules",
        &jwt,
        Some(json!({
            "name": "Person video",
            "camera_id": cam_id,
            "active_modes": ["home", "away", "night"],
            "trigger_types": ["ai_object"],
            "target_labels": ["person"],
            "min_confidence": 0.5,
            "channel_ids": [channel_id],
            "sync_offsite": false,
            "enabled": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "create rule: {rule}");

    let event_id = {
        let conn = state.pool.open_writer_conn().unwrap();
        conn.execute(
            "INSERT INTO events(event_uuid, camera_id, event_type, label, confidence, start_time_ms, end_time_ms, thumbnail_path, offsite_sync_status, created_at)
             VALUES('evt-video-1', ?1, 'ai_object', 'person', 0.92, ?2, ?3, ?4, 'none', ?5)",
            params![cam_id, base_ms + 1_000, base_ms + 3_000, thumb_rel, unix_now_ms()],
        )
        .unwrap();
        conn.last_insert_rowid()
    };

    dispatch_event_by_id(&state, event_id).await;

    let log = recs.lock().await;
    let targets: Vec<&str> = log.iter().map(|r| r.target.as_str()).collect();
    assert_eq!(
        targets,
        vec!["/bot999:TESTTOKEN/sendPhoto", "/bot999:TESTTOKEN/sendVideo"],
        "dispatcher must send photo then spliced video"
    );
    let video = &log[1];
    assert!(contains(&video.body, b"filename=\"evidence.mp4\""));
    assert!(contains(&video.body, b"ftyp"), "spliced MP4 box present");
    assert!(contains(&video.body, b"moov"), "standard MP4 moov present");
    assert!(contains(&video.body, b"name=\"supports_streaming\""));
    assert!(contains(&video.body, b"name=\"message_thread_id\""));
    assert!(video.body.len() <= MAX_TELEGRAM_CLIP_BYTES + 4096);
    drop(log);
    handle.abort();
    state.writer.shutdown().await;
}
