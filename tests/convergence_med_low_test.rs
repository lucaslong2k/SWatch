use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use bytes::Bytes;
use http_body_util::BodyExt;
use portable_atomic::Ordering;
use retina::client::SessionGroup;
use rusqlite::params;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tower::ServiceExt;
use url::Url;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::config::app_config::{bootstrap_system, get_setting};
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::modules::hardware::watchdog_service::is_camera_status_active;
use swatch::modules::ingest::camera_ingest_worker::{
    RetinaIngestSource, rtsp_udp_learned_setting_key,
};
use swatch::modules::ingest::media_hub::MediaHub;
use swatch::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use swatch::modules::notifications::notification_dispatcher::sync_event_evidence_offsite;
use swatch::modules::storage::micro_fmp4_writer::{
    MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig,
};
use swatch::utils::crypto_helper::create_jwt;
use swatch::utils::time_formatter::unix_now_ms;

async fn setup_app() -> (TempDir, AppState, Router, String) {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let hw = HardwareProfile::detect();
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18081)
        .await
        .unwrap();
    let state = AppState::from_bootstrap(dir.path().to_path_buf(), pool, writer, boot, hw).unwrap();
    let jwt = create_jwt(&state.jwt_secret, 1, "admin", "admin", 3600).unwrap();
    let app = build_router(state.clone());
    (dir, state, app, jwt)
}

fn minimal_h264_avc1_box() -> Vec<u8> {
    let sps: &[u8] = &[0x67, 0x42, 0xC0, 0x0D, 0xDA, 0x04, 0x47, 0x9E];
    let pps: &[u8] = &[0x68, 0xCE, 0x3C, 0x80];
    let mut avcc = Vec::new();
    avcc.extend_from_slice(&[1, sps[1], sps[2], sps[3], 0xFF, 0xE1]);
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);

    let avcc_box_len = (8 + avcc.len()) as u32;
    let total_len = (8 + 78 + avcc_box_len as usize) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_be_bytes());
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
    out.extend_from_slice(&avcc_box_len.to_be_bytes());
    out.extend_from_slice(b"avcC");
    out.extend_from_slice(&avcc);
    out
}

fn codec_h264_with_audio(audio: Option<AudioCodecType>) -> StreamCodecInfo {
    let (sample_rate, channels) = match audio {
        Some(AudioCodecType::Aac) => (44_100, 2),
        Some(AudioCodecType::Opus) => (48_000, 2),
        Some(AudioCodecType::Pcma | AudioCodecType::Pcmu) => (8_000, 1),
        None => (0, 0),
    };
    StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 64,
        height: 64,
        fps: 25,
        video_sample_entry: minimal_h264_avc1_box(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"conv-med-low-h264".to_vec(),
        audio_codec: audio,
        audio_sample_rate: sample_rate,
        audio_channels: channels,
        audio_sample_entry: None,
    }
}

fn avcc_nalu(payload: &[u8]) -> Bytes {
    let mut b = Vec::with_capacity(4 + payload.len());
    b.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    b.extend_from_slice(payload);
    Bytes::from(b)
}

#[tokio::test]
async fn prefer_udp_learned_persists_once_and_clears_on_transport_change_or_delete() {
    let (_dir, state, app, jwt) = setup_app().await;
    let now_ms = unix_now_ms();
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, has_ptz, has_audio, has_two_way_audio, enabled, status, created_at)
         VALUES('cam-udp-1', 'UDP Auto Cam', '192.0.2.21', 80, 554, 'Test', 'U1', 'admin', '', 'retina', 'rtsp://127.0.0.1:5998/main', NULL, 0, 'auto', 'always', '{}', 'main', 1, 0, 1, 0, 0, 'offline', ?1)",
        params![now_ms],
    )
    .unwrap();
    let cam_id = conn.last_insert_rowid();
    let key = rtsp_udp_learned_setting_key(cam_id);
    conn.execute(
        "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, '1', 'bool', ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![key, now_ms],
    )
    .unwrap();
    drop(conn);

    // 1. RetinaIngestSource exposes prefer_udp_learned setter/getter cleanly.
    let mut src = RetinaIngestSource::new(
        Url::parse("rtsp://127.0.0.1:5998/main").unwrap(),
        "admin",
        "",
        "auto",
        Arc::new(SessionGroup::default()),
    );
    assert!(!src.prefer_udp_learned());
    src.set_prefer_udp_learned(true);
    assert!(src.prefer_udp_learned());

    // 2. Stored hint exists for "auto", then clears automatically when transport switches to "tcp".
    let persisted = state.pool.read(|c| get_setting(c, &key)).unwrap();
    assert_eq!(persisted.as_deref(), Some("1"));

    let put_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/cameras/{cam_id}"))
                .header("authorization", format!("Bearer {jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "rtsp_transport": "tcp", "enabled": false }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);

    let cleared = state.pool.read(|c| get_setting(c, &key)).unwrap();
    assert!(
        cleared.is_none(),
        "Switching away from 'auto' must clear stale rtsp_udp_learned hint"
    );

    // 3. Re-insert hint and verify camera DELETE removes it cleanly too.
    state
        .writer
        .exec_immediate({
            let k = key.clone();
            move |c| {
                c.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, '1', 'bool', ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![k, now_ms],
                )?;
                Ok(())
            }
        })
        .await
        .unwrap();
    let del_resp = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/cameras/{cam_id}"))
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    let after_del = state.pool.read(|c| get_setting(c, &key)).unwrap();
    assert!(after_del.is_none());
    state.writer.shutdown().await;
}

#[tokio::test]
async fn snapshot_rtsp_fallback_respects_single_session_sub_stream_cooldown() {
    let (_dir, state, app, jwt) = setup_app().await;
    let now_ms = unix_now_ms();
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, snapshot_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, has_ptz, has_audio, has_two_way_audio, enabled, status, created_at)
         VALUES('cam-snap-1', 'Single Session Cam', '192.168.10.22', 80, 554, 'TP-Link', 'Tapo C200', 'admin', '', 'retina', 'rtsp://192.168.10.22:554/stream1', 'rtsp://192.168.10.22:554/stream2', 'rtsp://192.168.10.22:554/stream8', 0, 'udp', 'always', '{}', 'main', 1, 0, 1, 0, 0, 'recording', ?1)",
        params![now_ms],
    )
    .unwrap();
    let cam_id = conn.last_insert_rowid();
    drop(conn);

    // Mark camera as single-session sub cooldown active (as MediaHub does when sub fails while primary is online).
    let coord = state.sub_coord(cam_id);
    coord.primary_online.store(true, Ordering::Relaxed);
    coord
        .sub_unavailable_until_ms
        .store(unix_now_ms() + 300_000, Ordering::Relaxed);

    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/streams/{cam_id}/snapshot.jpg"))
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::CONFLICT,
        "RTSP snapshot fallback must short-circuit with 409 Conflict during single-session cooldown"
    );
    state.writer.shutdown().await;
}

#[tokio::test]
async fn live_mp4_codec_isolation_matrix_and_openapi_v1_6_0_contracts() {
    let (_dir, state, app, jwt) = setup_app().await;
    let now_ms = unix_now_ms();
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, has_ptz, has_audio, has_two_way_audio, enabled, status, created_at)
         VALUES('cam-live-1', 'Live Codec Cam', '192.0.2.23', 80, 554, 'Test', 'L1', 'admin', '', 'retina', 'rtsp://127.0.0.1:5996/main', NULL, 0, 'tcp', 'always', '{}', 'main', 1, 0, 1, 0, 0, 'recording', ?1)",
        params![now_ms],
    )
    .unwrap();
    let cam_id = conn.last_insert_rowid();
    drop(conn);

    // Helper to fetch /live.mp4 headers + initial ftyp+moov bootstrap bytes
    async fn fetch_live_bootstrap(
        app: &Router,
        jwt: &str,
        uri: &str,
    ) -> (StatusCode, Option<String>, Option<String>, Vec<u8>) {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("authorization", format!("Bearer {jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let target = resp
            .headers()
            .get("x-swatch-stream-target")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let stripped = resp
            .headers()
            .get("x-swatch-g711-stripped")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let mut body = resp.into_body();
        let first_chunk = body
            .frame()
            .await
            .expect("expected bootstrap frame")
            .expect("valid body frame")
            .into_data()
            .expect("data frame")
            .to_vec();
        (status, target, stripped, first_chunk)
    }

    // Case A: G.711 PCMA camera
    let (hub_g711, _tx1) = MediaHub::start_synthetic(
        cam_id,
        codec_h264_with_audio(Some(AudioCodecType::Pcma)),
        Vec::new(),
    );
    state.media_hubs.lock().await.insert(cam_id, hub_g711);

    // A1: Default native client -> keeps raw G.711 (`alaw` + `soun`)
    let (st, target, stripped, init_native) = fetch_live_bootstrap(
        &app,
        &jwt,
        &format!("/api/v1/streams/{cam_id}/live.mp4?stream=main"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(target.as_deref(), Some("native-player"));
    assert_eq!(stripped.as_deref(), Some("0"));
    assert!(init_native.windows(4).any(|w| w == b"avc1"));
    assert!(init_native.windows(4).any(|w| w == b"alaw"));

    // A2: `?mse=1` -> strips raw G.711 (`X-SWatch-G711-Stripped: 1`, zero `alaw`/`soun`)
    let (st, target, stripped, init_mse) = fetch_live_bootstrap(
        &app,
        &jwt,
        &format!("/api/v1/streams/{cam_id}/live.mp4?stream=main&mse=1"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(target.as_deref(), Some("native-player"));
    assert_eq!(stripped.as_deref(), Some("1"));
    assert!(init_mse.windows(4).any(|w| w == b"avc1"));
    assert!(!init_mse.windows(4).any(|w| w == b"alaw" || w == b"soun"));

    // A3: `?audio=0` -> strips audio regardless of codec
    let (st, _, stripped, init_muted) = fetch_live_bootstrap(
        &app,
        &jwt,
        &format!("/api/v1/streams/{cam_id}/live.mp4?stream=main&audio=0"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stripped.as_deref(), Some("0"));
    assert!(init_muted.windows(4).any(|w| w == b"avc1"));
    assert!(!init_muted.windows(4).any(|w| w == b"soun"));

    if let Some(h) = state.media_hubs.lock().await.remove(&cam_id) {
        h.stop().await;
    }

    // Case B: AAC camera with `?mse=1` -> keeps `mp4a` alongside `avc1`, `X-SWatch-G711-Stripped: 0`
    let (hub_aac, _tx2) = MediaHub::start_synthetic(
        cam_id,
        codec_h264_with_audio(Some(AudioCodecType::Aac)),
        Vec::new(),
    );
    state.media_hubs.lock().await.insert(cam_id, hub_aac);

    let (st, _, stripped, init_aac_mse) = fetch_live_bootstrap(
        &app,
        &jwt,
        &format!("/api/v1/streams/{cam_id}/live.mp4?stream=main&mse=1"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stripped.as_deref(), Some("0"));
    assert!(init_aac_mse.windows(4).any(|w| w == b"avc1"));
    assert!(init_aac_mse.windows(4).any(|w| w == b"mp4a"));
    assert!(init_aac_mse.windows(4).any(|w| w == b"soun"));

    if let Some(h) = state.media_hubs.lock().await.remove(&cam_id) {
        h.stop().await;
    }

    // Verify OpenAPI 3.1 advertises version 1.6.0 plus /live.mp4 & /storage/browse contracts
    let oa_resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(oa_resp.status(), StatusCode::OK);
    let oa: serde_json::Value =
        serde_json::from_slice(&oa_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        oa["info"]["version"].as_str(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert!(oa["paths"]["/streams/{id}/live.mp4"]["get"]["parameters"].is_array());
    assert!(oa["paths"]["/storage/browse"]["get"]["parameters"].is_array());
    assert!(oa["paths"]["/storage/volumes/{id}/default"]["put"].is_object());
    state.writer.shutdown().await;
}

#[test]
fn watchdog_active_camera_status_counts_both_recording_and_online() {
    assert!(is_camera_status_active("recording"));
    assert!(is_camera_status_active("online"));
    assert!(!is_camera_status_active("connecting"));
    assert!(!is_camera_status_active("offline"));
    assert!(!is_camera_status_active("error"));
    assert!(!is_camera_status_active(""));
}

#[tokio::test]
async fn offsite_s3_evidence_upload_attaches_valid_seekable_mfra_footer() {
    let (_dir, state, app, jwt) = setup_app().await;
    let now_ms = unix_now_ms();
    let base_ms = now_ms - 30_000;

    // 1. Insert camera + write a real Micro-fMP4 segment with 2 GOPs
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, has_ptz, has_audio, has_two_way_audio, enabled, status, created_at)
         VALUES('cam-s3-mfra', 'S3 Mfra Cam', '192.0.2.24', 80, 554, 'Test', 'S3', 'admin', '', 'retina', 'rtsp://127.0.0.1:5995/main', NULL, 0, 'tcp', 'always', '{}', 'main', 1, 0, 1, 0, 0, 'recording', ?1)",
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

    let mut rec_writer = MicroFmp4Writer::new(
        state.pool.clone(),
        state.writer.clone(),
        state.event_bus.clone(),
        state.db_uuid.clone(),
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: "cam-s3-mfra".to_string(),
            stream_type: "main".to_string(),
            record_mode: "always".to_string(),
            record_schedule_json: "{}".to_string(),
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
    let codec = Arc::new(codec_h264_with_audio(Some(AudioCodecType::Pcma)));
    let mut dts_v = 0i64;
    let mut dts_a = 0i64;
    for gop in 0..2 {
        for frame in 0..25 {
            let wall = base_ms + (gop * 25 + frame) * 40;
            let nal = if frame == 0 {
                avcc_nalu(&[0x65, 0x88, 0x84, 0x21, 0xA0, 0x11, 0x22, 0x33])
            } else {
                avcc_nalu(&[0x41, 0x9A, 0x24, 0x11, 0x22])
            };
            rec_writer
                .write_packet(&MediaPacket {
                    track: PacketTrack::Video,
                    is_keyframe: frame == 0,
                    pts_90k: dts_v,
                    dts_90k: dts_v,
                    duration_90k: 3_600,
                    wall_clock_ms: wall,
                    session_epoch: 1,
                    rtp_loss: 0,
                    data: nal,
                    codec_info: Some(codec.clone()),
                })
                .unwrap();
            dts_v += 3_600;
            for sub in 0..2 {
                rec_writer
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
    }
    rec_writer.flush_and_close().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;

    // 2. Insert event spanning the recorded segment
    let event_id: i64 = state
        .writer
        .exec_immediate(move |c| {
            c.execute(
                "INSERT INTO events(event_uuid, camera_id, event_type, label, confidence, start_time_ms, end_time_ms, thumbnail_path, offsite_sync_status, created_at)
                 VALUES('ev-s3-mfra-1', ?1, 'motion', 'person', 0.91, ?2, ?3, NULL, 'none', ?4)",
                params![cam_id, base_ms, base_ms + 2_500, now_ms],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
        .unwrap();

    // 3. Spin up local mock S3 server capturing PUT body bytes
    type CapturedUploads = Arc<Mutex<Vec<(String, Vec<u8>)>>>;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3_addr = listener.local_addr().unwrap();
    let captured: CapturedUploads = Arc::new(Mutex::new(Vec::new()));
    let cap_c = captured.clone();
    let srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let cap = cap_c.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut tmp = [0u8; 8192];
                let mut header_end = None;
                let mut content_len = 0usize;
                while let Ok(n) = sock.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_txt = String::from_utf8_lossy(&raw[..pos]);
                        for line in hdr_txt.lines().skip(1) {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(h_end) = header_end
                        && raw.len() >= h_end + content_len
                    {
                        break;
                    }
                }
                if let Some(h_end) = header_end {
                    let first_line = String::from_utf8_lossy(&raw[..h_end])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let body = raw[h_end..raw.len().min(h_end + content_len)].to_vec();
                    cap.lock().await.push((first_line, body));
                }
                let reply = "HTTP/1.1 200 OK\r\nETag: \"mfra-ok\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(reply.as_bytes()).await;
            });
        }
    });

    // 4. Register S3 offsite plugin via REST API
    let plugin_resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/plugins")
                .header("authorization", format!("Bearer {jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "name": "Local Mock S3",
                        "plugin_type": "s3_offsite",
                        "endpoint_url": format!("http://{s3_addr}"),
                        "config": {
                            "provider_preset": "custom",
                            "bucket": "swatch-test",
                            "region": "us-east-1",
                            "access_key_id": "TESTKEY",
                            "secret_access_key": "TESTSECRET",
                            "force_path_style": true
                        }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(plugin_resp.status(), StatusCode::OK);

    // 5. Run sync_event_evidence_offsite and inspect uploaded .mp4 tail for `mfra` + `mfro`
    let (status, key_opt) = sync_event_evidence_offsite(&state, event_id).await.unwrap();
    assert_eq!(status, "synced");
    assert!(
        key_opt.as_deref().is_some_and(|k| k.ends_with(".mp4")),
        "expected uploaded .mp4 key, got {key_opt:?}"
    );

    let uploads = captured.lock().await;
    let (_, mp4_body) = uploads
        .iter()
        .find(|(req_line, _)| req_line.contains(".mp4"))
        .expect("expected PUT request for .mp4 clip");
    assert!(mp4_body.len() > 64, "uploaded mp4 body unexpectedly small");
    assert_eq!(&mp4_body[4..8], b"ftyp");
    assert!(mp4_body.windows(4).any(|w| w == b"sidx"));

    // ISO BMFF `mfro` box is always the final 16 bytes of a seekable fMP4:
    // [size=16 (4B)][b"mfro" (4B)][version+flags=0 (4B)][mfra_size (4B)]
    let tail = &mp4_body[mp4_body.len() - 16..];
    assert_eq!(&tail[0..8], &[0, 0, 0, 16, b'm', b'f', b'r', b'o']);
    let mfra_size = u32::from_be_bytes([tail[12], tail[13], tail[14], tail[15]]) as usize;
    assert!(mfra_size >= 24 && mfra_size <= mp4_body.len());
    let mfra_start = mp4_body.len() - mfra_size;
    assert_eq!(&mp4_body[mfra_start + 4..mfra_start + 8], b"mfra");
    assert!(mp4_body[mfra_start..].windows(4).any(|w| w == b"tfra"));

    srv.abort();
    state.writer.shutdown().await;
}
