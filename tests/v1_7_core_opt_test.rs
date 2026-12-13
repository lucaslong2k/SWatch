use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use bytes::Bytes;
use http_body_util::BodyExt;
use portable_atomic::{AtomicUsize, Ordering};
use retina::client::SessionGroup;
use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;
use url::Url;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::config::app_config::bootstrap_system;
use swatch::config::config_backup_service::{export_config_backup, restore_config_backup};
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::events::event_bus::EventBus;
use swatch::extensions::camera_ingest_trait::CameraIngestSource;
use swatch::middlewares::auth_guard::{AuthUser, SubjectType};
use swatch::modules::ingest::camera_ingest_worker::RetinaIngestSource;
use swatch::modules::ingest::media_hub::{MediaHub, plan_event_trigger_dispatch};
use swatch::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use swatch::modules::ingest::prerecord_ring_buffer::{
    OS_LOW_FREE_RAM_BRAKE_PCT, PreRecordRingBuffer, compute_prerecord_budget_bytes,
};
use swatch::modules::notifications::alert_mode_service::{set_alert_mode, snooze_alerts};
use swatch::modules::notifications::mqtt_bridge::handle_inbound_mqtt_command;
use swatch::modules::storage::micro_fmp4_writer::{
    MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig,
};
use swatch::modules::storage::recording_io_worker::{
    DEFAULT_RECORDING_QUEUE_CAPACITY, RecordingIoWorker,
};
use swatch::modules::streaming::mse_ws_handler::MSE_LOW_LATENCY_BATCH_FRAMES;
use swatch::modules::streaming::pcm_chunk_accumulator::{
    PCM_MAX_COALESCE_AGE_MS, PCM_TARGET_CHUNK_MS, PcmChunkAccumulator, target_pcm_chunk_bytes,
};
use swatch::modules::streaming::whep_go2rtc_proxy::{
    GO2RTC_WHEP_SESSION_TTL, handle_whep_offer_with_ttl,
};
use swatch::utils::crypto_helper::create_jwt;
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

fn admin_actor() -> AuthUser {
    AuthUser {
        subject_type: SubjectType::User,
        subject_id: 1,
        user_id: 1,
        username: "admin".to_string(),
        role: "admin".to_string(),
        client_ip: "127.0.0.1".to_string(),
    }
}

fn make_avc_codec(
    width: u32,
    height: u32,
    fingerprint: &[u8],
    audio: Option<AudioCodecType>,
    sample_rate: u32,
) -> StreamCodecInfo {
    let mut sample_entry = vec![0u8; 96];
    sample_entry[0..4].copy_from_slice(&(96u32).to_be_bytes());
    sample_entry[4..8].copy_from_slice(b"avc1");
    sample_entry[32..34].copy_from_slice(&(width as u16).to_be_bytes());
    sample_entry[34..36].copy_from_slice(&(height as u16).to_be_bytes());
    StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width,
        height,
        fps: 25,
        video_sample_entry: sample_entry,
        pixel_aspect_ratio: None,
        param_fingerprint: fingerprint.to_vec(),
        audio_codec: audio,
        audio_sample_rate: sample_rate,
        audio_channels: 1,
        audio_sample_entry: None,
    }
}

fn make_video_pkt(
    pts_90k: i64,
    wall_clock_ms: i64,
    is_keyframe: bool,
    payload_len: usize,
    codec: Option<Arc<StreamCodecInfo>>,
) -> Arc<MediaPacket> {
    let mut data = vec![0u8; payload_len.max(8)];
    let nalu_len = (data.len() - 4) as u32;
    data[0..4].copy_from_slice(&nalu_len.to_be_bytes());
    data[4] = if is_keyframe { 0x65 } else { 0x41 };
    Arc::new(MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(data),
        pts_90k,
        dts_90k: pts_90k,
        duration_90k: 3_600,
        wall_clock_ms,
        is_keyframe,
        codec_info: codec,
        session_epoch: 1,
        rtp_loss: 0,
    })
}

fn make_audio_pkt(
    pts_90k: i64,
    wall_clock_ms: i64,
    g711_bytes: usize,
    codec: Arc<StreamCodecInfo>,
) -> Arc<MediaPacket> {
    Arc::new(MediaPacket {
        track: PacketTrack::Audio,
        data: Bytes::from(vec![0x55u8; g711_bytes]),
        pts_90k,
        dts_90k: pts_90k,
        duration_90k: g711_bytes as u32,
        wall_clock_ms,
        is_keyframe: true,
        codec_info: Some(codec),
        session_epoch: 1,
        rtp_loss: 0,
    })
}

fn insert_camera(state: &AppState, name: &str, ingest_engine: &str, record_mode: &str) -> i64 {
    let now_ms = unix_now_ms();
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "UPDATE storage_volumes SET min_free_percent = 0.0, reserved_free_bytes = 0",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, has_ptz, has_audio, has_two_way_audio, enabled, status, created_at)
         VALUES(?1, ?2, '192.168.1.120', 80, 554, 'Test', 'V17', 'admin', '', ?3, 'rtsp://127.0.0.1:5998/main', 'rtsp://127.0.0.1:5998/sub', 0, 'tcp', ?4, '{}', 'main', 1, 0, 1, 1, 1, 'online', ?5)",
        params![
            format!("v17-cam-{now_ms}-{name}"),
            name,
            ingest_engine,
            record_mode,
            now_ms
        ],
    )
    .unwrap();
    conn.last_insert_rowid()
}

struct SimpleWsClient {
    stream: TcpStream,
    leftover: Vec<u8>,
}

impl SimpleWsClient {
    async fn connect(addr: std::net::SocketAddr, path_and_query: &str) -> Self {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET {path_and_query} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut header_buf = Vec::with_capacity(512);
        let mut tmp = [0u8; 512];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0, "EOF before WebSocket 101 handshake");
            header_buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = header_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let header_text = String::from_utf8_lossy(&header_buf[..header_end]);
        assert!(
            header_text.contains("101"),
            "Expected HTTP 101 Switching Protocols, got: {header_text}"
        );
        let leftover = header_buf[header_end..].to_vec();
        Self { stream, leftover }
    }

    async fn read_exact_buffered(&mut self, buf: &mut [u8]) {
        let mut filled = 0usize;
        if !self.leftover.is_empty() {
            let take = self.leftover.len().min(buf.len());
            buf[..take].copy_from_slice(&self.leftover[..take]);
            self.leftover.drain(..take);
            filled += take;
        }
        if filled < buf.len() {
            self.stream.read_exact(&mut buf[filled..]).await.unwrap();
        }
    }

    async fn read_frame(&mut self) -> (u8, Vec<u8>) {
        let mut hdr = [0u8; 2];
        self.read_exact_buffered(&mut hdr).await;
        let opcode = hdr[0] & 0x0F;
        let masked = (hdr[1] & 0x80) != 0;
        let len_code = hdr[1] & 0x7F;
        let payload_len: usize = match len_code {
            0..=125 => usize::from(len_code),
            126 => {
                let mut ext = [0u8; 2];
                self.read_exact_buffered(&mut ext).await;
                usize::from(u16::from_be_bytes(ext))
            }
            127 => {
                let mut ext = [0u8; 8];
                self.read_exact_buffered(&mut ext).await;
                u64::from_be_bytes(ext) as usize
            }
            _ => unreachable!(),
        };
        let mut mask_key = [0u8; 4];
        if masked {
            self.read_exact_buffered(&mut mask_key).await;
        }
        let mut payload = vec![0u8; payload_len];
        self.read_exact_buffered(&mut payload).await;
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask_key[i % 4];
            }
        }
        (opcode, payload)
    }
}

#[tokio::test]
async fn media_hub_dispatches_single_trigger_event_per_event_window_without_queue_spam() {
    let (_dir, state, _app, _jwt) = setup_test_app().await;
    let cam_id = insert_camera(&state, "EventsOnlyCam", "retina", "events_only");

    let (vol_id, vol_uuid, mount_path): (i64, String, String) = state
        .pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes WHERE is_default = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let writer_cam = WriterCameraConfig {
        camera_id: cam_id,
        camera_uuid: "cam-us1-uuid".to_string(),
        stream_type: "main".to_string(),
        record_mode: "events_only".to_string(),
        record_schedule_json: "{}".to_string(),
        rotate_secs: 60,
        rotate_offset_sec: 0,
    };
    let writer_vol = WriterVolumeConfig {
        volume_id: vol_id,
        volume_uuid: vol_uuid,
        mount_path: std::path::PathBuf::from(mount_path),
        min_free_percent: 0.0,
        reserved_free_bytes: 0,
    };
    let storage_writer = MicroFmp4Writer::new(
        state.pool.clone(),
        state.writer.clone(),
        EventBus::new(16),
        state.db_uuid.clone(),
        writer_cam,
        writer_vol,
    );
    let mut worker = RecordingIoWorker::start(storage_writer, DEFAULT_RECORDING_QUEUE_CAPACITY);

    let codec = Arc::new(make_avc_codec(1280, 720, b"us1-720p", None, 8000));
    let mut ring = PreRecordRingBuffer::new_with_budget(6, 15, 1024, 1, None);
    let base_ms = 1_700_000_000_000i64;
    ring.push(
        make_video_pkt(0, base_ms, true, 1024, Some(codec.clone())),
        60.0,
    );
    ring.push(make_video_pkt(3_600, base_ms + 40, false, 512, None), 60.0);

    let mut last_sent_trigger_until_ms = 0i64;
    let mut prerecord_flushed_for_trigger_ms = 0i64;
    let first_trigger_until = base_ms + 15_000;

    for idx in 0..250i64 {
        let pkt = make_video_pkt(
            (idx + 2) * 3_600,
            base_ms + 80 + idx * 40,
            idx % 25 == 0,
            256,
            Some(codec.clone()),
        );
        if let Some(attach_pre) = plan_event_trigger_dispatch(
            first_trigger_until,
            pkt.wall_clock_ms,
            "events_only",
            worker.active_segment_id().is_some(),
            last_sent_trigger_until_ms,
            prerecord_flushed_for_trigger_ms,
        ) {
            let pre = if attach_pre {
                ring.snapshot_packets()
            } else {
                Vec::new()
            };
            if worker.try_trigger_event(first_trigger_until, pre) {
                last_sent_trigger_until_ms = last_sent_trigger_until_ms.max(first_trigger_until);
                if attach_pre {
                    prerecord_flushed_for_trigger_ms = first_trigger_until;
                }
            }
        }
        let _ = worker.try_enqueue_packet(pkt);
    }

    worker.flush_and_close().await;
    assert_eq!(
        worker.trigger_events_received(),
        1,
        "250 packets within a single event window must dispatch exactly 1 TriggerEvent"
    );

    let second_trigger_until = first_trigger_until + 10_000;
    let attach = plan_event_trigger_dispatch(
        second_trigger_until,
        base_ms + 11_000,
        "events_only",
        false,
        last_sent_trigger_until_ms,
        prerecord_flushed_for_trigger_ms,
    );
    assert_eq!(attach, Some(true));
    assert!(worker.try_trigger_event(second_trigger_until, ring.snapshot_packets()));
    worker.shutdown().await;
    assert_eq!(worker.trigger_events_received(), 2);

    state.writer.shutdown().await;
}

#[tokio::test]
async fn alert_mode_ram_cache_syncs_across_service_mqtt_settings_and_backup_restore() {
    let (_dir, state, app, jwt) = setup_test_app().await;
    let actor = admin_actor();
    let now_ms = unix_now_ms();

    {
        let snap = state.alert_mode_cache.read().unwrap();
        assert_eq!(snap.alert_mode, "away");
        assert!(!snap.is_suppressed("motion", now_ms));
    }

    set_alert_mode(&state, &actor, "home").await.unwrap();
    {
        let snap = state.alert_mode_cache.read().unwrap();
        assert_eq!(snap.alert_mode, "home");
        assert!(snap.is_suppressed("motion", now_ms));
    }

    handle_inbound_mqtt_command(&state, "swatch", "swatch/system/alert_mode/set", "night")
        .await
        .unwrap();
    {
        let snap = state.alert_mode_cache.read().unwrap();
        assert_eq!(snap.alert_mode, "night");
        assert!(!snap.is_suppressed("motion", now_ms));
    }
    snooze_alerts(&state, &actor, 30).await.unwrap();
    {
        let snap = state.alert_mode_cache.read().unwrap();
        assert!(snap.alerts_snoozed_until_ms > now_ms);
        assert!(snap.is_suppressed("motion", now_ms));
    }

    let backup = export_config_backup(&state).unwrap();
    snooze_alerts(&state, &actor, 0).await.unwrap();
    let put_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v1/settings")
                .header("authorization", format!("Bearer {jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "alert_mode": "home" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);
    {
        let snap = state.alert_mode_cache.read().unwrap();
        assert_eq!(snap.alert_mode, "home");
        assert_eq!(snap.alerts_snoozed_until_ms, 0);
    }

    restore_config_backup(&state, Some(&actor), backup)
        .await
        .unwrap();
    {
        let snap = state.alert_mode_cache.read().unwrap();
        assert_eq!(snap.alert_mode, "night");
    }

    state.writer.shutdown().await;
}

#[test]
fn prerecord_ring_buffer_higher_limit_pct_increases_budget_and_compact_caps_always_sub_to_one_gop()
{
    let budget_15 = compute_prerecord_budget_bytes(1024, 15, 1);
    let budget_50 = compute_prerecord_budget_bytes(1024, 50, 1);
    assert!(
        budget_50 > budget_15 * 3,
        "Expected 50% budget ({budget_50}) > 3x of 15% budget ({budget_15})"
    );
    let budget_zero_cams = compute_prerecord_budget_bytes(1024, 50, 0);
    let budget_four_cams = compute_prerecord_budget_bytes(1024, 50, 4);
    assert_eq!(budget_zero_cams, budget_50);
    assert!(budget_four_cams < budget_50);

    let mut ring_15 = PreRecordRingBuffer::new_with_budget(30, 15, 512, 8, None);
    let mut ring_50 = PreRecordRingBuffer::new_with_budget(30, 50, 512, 8, None);
    assert!(ring_50.budget_bytes() > ring_15.budget_bytes() * 3);

    for gop in 0..6i64 {
        let base_ms = 1_700_000_000_000 + gop * 2_000;
        let pkt = make_video_pkt(gop * 180_000, base_ms, true, 3 * 1024 * 1024, None);
        ring_15.push_with_active_cams(pkt.clone(), 35.0, 8);
        ring_50.push_with_active_cams(pkt, 35.0, 8);
    }
    assert!(
        ring_50.complete_gop_count() > ring_15.complete_gop_count(),
        "50% limit ({} GOPs, {} B) must retain more than 15% limit ({} GOPs, {} B)",
        ring_50.complete_gop_count(),
        ring_50.total_bytes(),
        ring_15.complete_gop_count(),
        ring_15.total_bytes()
    );
    assert!(ring_50.total_bytes() > ring_15.total_bytes());

    let mut ring_80 = PreRecordRingBuffer::new_with_budget(30, 80, 1024, 1, None);
    for gop in 0..5i64 {
        ring_80.push(
            make_video_pkt(
                gop * 180_000,
                1_700_000_000_000 + gop * 2_000,
                true,
                64_000,
                None,
            ),
            25.0,
        );
    }
    assert!(ring_80.complete_gop_count() >= 4);
    ring_80.push(
        make_video_pkt(900_000, 1_700_000_010_000, true, 64_000, None),
        OS_LOW_FREE_RAM_BRAKE_PCT - 2.0,
    );
    assert!(
        ring_80.complete_gop_count() <= 1,
        "OS OOM brake (<10% free RAM) must cap complete GOPs to <= 1, got {}",
        ring_80.complete_gop_count()
    );

    let mut compact = PreRecordRingBuffer::new_compact_live();
    assert_eq!(compact.max_complete_gops(), Some(1));
    for gop in 0..7i64 {
        let base_ms = 1_700_000_000_000 + gop * 2_000;
        compact.push(
            make_video_pkt(gop * 180_000, base_ms, true, 128_000, None),
            70.0,
        );
        compact.push(
            make_video_pkt(gop * 180_000 + 3_600, base_ms + 40, false, 32_000, None),
            70.0,
        );
    }
    assert_eq!(
        compact.complete_gop_count(),
        1,
        "always/sub compact mode must retain at most 1 complete GOP"
    );
    let latest = compact.latest_gop();
    assert!(!latest.is_empty() && latest[0].is_keyframe);
}

#[test]
fn pcm_chunk_accumulator_coalesces_80ms_and_flushes_on_reconfigure() {
    assert_eq!(PCM_TARGET_CHUNK_MS, 80);
    assert_eq!(PCM_MAX_COALESCE_AGE_MS, 90);
    assert_eq!(target_pcm_chunk_bytes(8_000, 1), 1280);
    assert_eq!(target_pcm_chunk_bytes(16_000, 1), 2560);

    let mut acc = PcmChunkAccumulator::new(8_000, 1);
    let now = tokio::time::Instant::now();
    assert!(acc.push_pcm(&vec![0x11u8; 320], now).is_none());
    assert!(acc.has_pending());
    assert!(acc.flush_deadline().is_some());
    assert!(acc.push_pcm(&vec![0x22u8; 320], now).is_none());
    assert!(acc.push_pcm(&vec![0x33u8; 320], now).is_none());
    let emitted = acc
        .push_pcm(&vec![0x44u8; 320], now)
        .expect("4th 20ms packet reaches 1280 B (~80ms) and emits");
    assert_eq!(emitted.len(), 1280);
    assert!(!acc.has_pending());
    assert!(acc.flush_deadline().is_none());
}

#[tokio::test]
async fn pcm_audio_ws_coalesces_80ms_and_flushes_on_timeout_and_format_change() {
    let (_dir, state, app, jwt) = setup_test_app().await;
    let cam_id = insert_camera(&state, "PcmCoalesceCam", "retina", "always");
    let codec_8k = make_avc_codec(1280, 720, b"pcm-8k", Some(AudioCodecType::Pcma), 8_000);
    let codec_8k_arc = Arc::new(codec_8k.clone());
    let (hub, tx) = MediaHub::start_synthetic(cam_id, codec_8k, Vec::new());
    state.media_hubs.lock().await.insert(cam_id, hub);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (ticket, _) = state
        .stream_tickets
        .issue_ticket(
            1,
            "admin",
            "admin",
            None,
            Some(format!("/api/v1/streams/{cam_id}/")),
        )
        .unwrap();
    let _ = &jwt;
    let mut ws = SimpleWsClient::connect(
        addr,
        &format!("/api/v1/streams/{cam_id}/audio-pcm?stream=main&ticket={ticket}"),
    )
    .await;

    let (op0, payload0) = tokio::time::timeout(Duration::from_secs(2), ws.read_frame())
        .await
        .expect("audio_config timeout");
    assert_eq!(op0, 1);
    let cfg_json: Value = serde_json::from_slice(&payload0).unwrap();
    assert_eq!(cfg_json["type"], "audio_config");
    assert_eq!(cfg_json["sample_rate"], 8_000);

    for i in 0..4i64 {
        let _ = tx.send(make_audio_pkt(
            i * 1_800,
            1_700_000_000_000 + i * 20,
            160,
            codec_8k_arc.clone(),
        ));
    }
    let (op1, bin1) = tokio::time::timeout(Duration::from_secs(2), ws.read_frame())
        .await
        .expect("coalesced 80ms binary frame timeout");
    assert_eq!(op1, 2);
    assert_eq!(
        bin1.len(),
        1280,
        "Expected 4 x 20ms G.711 packets coalesced into 1 x 80ms (1280 B) WS binary frame"
    );

    let _ = tx.send(make_audio_pkt(
        10_000,
        1_700_000_000_200,
        160,
        codec_8k_arc.clone(),
    ));
    let (op2, bin2) = tokio::time::timeout(Duration::from_millis(600), ws.read_frame())
        .await
        .expect("~90ms max-age timeout flush failed");
    assert_eq!(op2, 2);
    assert_eq!(bin2.len(), 320);

    let _ = tx.send(make_audio_pkt(12_000, 1_700_000_000_400, 160, codec_8k_arc));
    let codec_16k = Arc::new(make_avc_codec(
        1280,
        720,
        b"pcm-16k",
        Some(AudioCodecType::Pcmu),
        16_000,
    ));
    let _ = tx.send(make_audio_pkt(14_000, 1_700_000_000_420, 160, codec_16k));

    let (op3, bin3) = tokio::time::timeout(Duration::from_secs(2), ws.read_frame())
        .await
        .expect("pre-switch flush timeout");
    assert_eq!(op3, 2);
    assert_eq!(bin3.len(), 320);

    let (op4, txt4) = tokio::time::timeout(Duration::from_secs(2), ws.read_frame())
        .await
        .expect("reconfigured audio_config timeout");
    assert_eq!(op4, 1);
    let cfg2: Value = serde_json::from_slice(&txt4).unwrap();
    assert_eq!(cfg2["sample_rate"], 16_000);
    assert_eq!(cfg2["source_codec"], "pcmu");

    drop(ws);
    server_handle.abort();
    if let Some(h) = state.media_hubs.lock().await.remove(&cam_id) {
        h.stop().await;
    }
    state.writer.shutdown().await;
}

#[tokio::test]
async fn mse_ws_batches_five_video_frames_while_flushing_instantly_on_keyframe() {
    assert_eq!(MSE_LOW_LATENCY_BATCH_FRAMES, 5);
    let (_dir, state, app, jwt) = setup_test_app().await;
    let cam_id = insert_camera(&state, "MseBatchCam", "retina", "always");
    let codec = make_avc_codec(1280, 720, b"mse-5f", None, 8_000);
    let codec_arc = Arc::new(codec.clone());
    let (hub, tx) = MediaHub::start_synthetic(cam_id, codec, Vec::new());
    state.media_hubs.lock().await.insert(cam_id, hub);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (ticket, _) = state
        .stream_tickets
        .issue_ticket(
            1,
            "admin",
            "admin",
            None,
            Some(format!("/api/v1/streams/{cam_id}/")),
        )
        .unwrap();
    let _ = &jwt;
    let mut ws = SimpleWsClient::connect(
        addr,
        &format!("/api/v1/streams/{cam_id}/mse?stream=main&ticket={ticket}"),
    )
    .await;

    let (op_meta, _) = tokio::time::timeout(Duration::from_secs(2), ws.read_frame())
        .await
        .expect("init meta timeout");
    assert_eq!(op_meta, 1);
    let (op_init, init_bin) = tokio::time::timeout(Duration::from_secs(2), ws.read_frame())
        .await
        .expect("init_segment timeout");
    assert_eq!(op_init, 2);
    assert!(init_bin.windows(4).any(|w| w == b"ftyp"));
    assert!(init_bin.windows(4).any(|w| w == b"moov"));

    let _ = tx.send(make_video_pkt(
        90_000,
        1_700_000_001_000,
        true,
        512,
        Some(codec_arc.clone()),
    ));
    let (op_k1, frag_k1) = tokio::time::timeout(Duration::from_secs(2), ws.read_frame())
        .await
        .expect("cold-start keyframe must emit immediately");
    assert_eq!(op_k1, 2);
    assert!(frag_k1.windows(4).any(|w| w == b"moof"));

    for i in 1..=4i64 {
        let _ = tx.send(make_video_pkt(
            90_000 + i * 3_600,
            1_700_000_001_000 + i * 40,
            false,
            256,
            Some(codec_arc.clone()),
        ));
    }
    let premature = tokio::time::timeout(Duration::from_millis(80), ws.read_frame()).await;
    assert!(
        premature.is_err(),
        "4 non-keyframe frames must wait for 5th frame instead of flushing prematurely"
    );

    let _ = tx.send(make_video_pkt(
        90_000 + 5 * 3_600,
        1_700_000_001_200,
        false,
        256,
        Some(codec_arc.clone()),
    ));
    let (op_b5, frag_b5) = tokio::time::timeout(Duration::from_secs(2), ws.read_frame())
        .await
        .expect("5th frame must emit coalesced fragment");
    assert_eq!(op_b5, 2);
    assert!(frag_b5.windows(4).any(|w| w == b"moof"));

    for i in 6..=7i64 {
        let _ = tx.send(make_video_pkt(
            90_000 + i * 3_600,
            1_700_000_001_000 + i * 40,
            false,
            256,
            Some(codec_arc.clone()),
        ));
    }
    let _ = tx.send(make_video_pkt(
        90_000 + 8 * 3_600,
        1_700_000_001_320,
        true,
        512,
        Some(codec_arc),
    ));
    let (op_kb, frag_kb) = tokio::time::timeout(Duration::from_secs(2), ws.read_frame())
        .await
        .expect("keyframe boundary must flush pending frames early");
    assert_eq!(op_kb, 2);
    assert!(frag_kb.windows(4).any(|w| w == b"moof"));

    drop(ws);
    server_handle.abort();
    if let Some(h) = state.media_hubs.lock().await.remove(&cam_id) {
        h.stop().await;
    }
    state.writer.shutdown().await;
}

#[tokio::test]
async fn live_mp4_reemits_init_segment_inline_on_param_fingerprint_change_without_dropping() {
    let (_dir, state, app, jwt) = setup_test_app().await;
    let cam_id = insert_camera(&state, "CodecSwitchCam", "retina", "always");

    let codec_720 = make_avc_codec(1280, 720, b"fp-720p-day", Some(AudioCodecType::Pcma), 8_000);
    let codec_720_arc = Arc::new(codec_720.clone());
    let gop_720 = vec![
        make_video_pkt(
            90_000,
            1_700_000_001_000,
            true,
            512,
            Some(codec_720_arc.clone()),
        ),
        make_audio_pkt(90_000, 1_700_000_001_020, 160, codec_720_arc.clone()),
    ];
    let (hub, tx) = MediaHub::start_synthetic(cam_id, codec_720, gop_720);
    state.media_hubs.lock().await.insert(cam_id, hub);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam_id}/live.mp4?stream=main&mse=1"
                ))
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("X-SWatch-G711-Stripped").unwrap(), "1");

    let mut body = resp.into_body();
    let bootstrap = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .expect("bootstrap chunk timeout")
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert!(bootstrap.windows(4).any(|w| w == b"ftyp"));
    assert!(bootstrap.windows(4).any(|w| w == b"moov"));
    assert!(!bootstrap.windows(4).any(|w| w == b"alaw"));

    let _ = tx.send(make_video_pkt(
        93_600,
        1_700_000_001_040,
        false,
        256,
        Some(codec_720_arc),
    ));
    let codec_1080 = Arc::new(make_avc_codec(
        1920,
        1080,
        b"fp-1080p-night",
        Some(AudioCodecType::Pcma),
        8_000,
    ));
    let _ = tx.send(make_video_pkt(
        97_200,
        1_700_000_001_080,
        true,
        512,
        Some(codec_1080.clone()),
    ));

    let switched_chunk = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .expect("mid-stream codec switch must emit updated init_segment immediately")
        .expect("stream must stay open across codec switch")
        .unwrap()
        .into_data()
        .unwrap();

    assert!(switched_chunk.windows(4).any(|w| w == b"ftyp"));
    assert!(switched_chunk.windows(4).any(|w| w == b"moov"));
    assert!(switched_chunk.windows(4).any(|w| w == b"moof"));
    assert!(
        switched_chunk
            .windows(4)
            .any(|w| w == [0x07, 0x80, 0x04, 0x38]),
        "Updated init_segment must advertise new 1920x1080 dimensions"
    );
    assert!(
        !switched_chunk
            .windows(4)
            .any(|w| w == b"alaw" || w == b"soun"),
        "?mse=1 G.711 strip policy must be preserved after switch_codec_seamless"
    );

    for i in 1..=4i64 {
        let _ = tx.send(make_video_pkt(
            97_200 + i * 3_600,
            1_700_000_001_080 + i * 40,
            false,
            256,
            Some(codec_1080.clone()),
        ));
    }
    let next_frag = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .expect("post-switch fragment timeout")
        .expect("stream still alive after codec switch")
        .unwrap()
        .into_data()
        .unwrap();
    assert!(next_frag.windows(4).any(|w| w == b"moof"));

    drop(body);
    if let Some(h) = state.media_hubs.lock().await.remove(&cam_id) {
        h.stop().await;
    }
    state.writer.shutdown().await;
}

#[tokio::test]
async fn retina_ingest_source_backchannel_error_message_is_truthful() {
    let source = RetinaIngestSource::new(
        Url::parse("rtsp://127.0.0.1:554/stream1").unwrap(),
        "admin",
        "",
        "tcp",
        Arc::new(SessionGroup::default()),
    );
    let err = source
        .send_backchannel_audio(Bytes::from_static(b"\x55\x55"))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        !msg.contains("Giai đoạn 5"),
        "Outdated Phase 5 stub message must be removed: {msg}"
    );
    assert!(
        msg.contains("backchannel"),
        "Error message should point to dedicated backchannel channel: {msg}"
    );
}

#[tokio::test]
async fn whep_returns_503_when_go2rtc_plugin_is_disabled() {
    let (_dir, state, _app, _jwt) = setup_test_app().await;
    let cam_id = insert_camera(&state, "WhepDisabledCam", "go2rtc", "always");

    let offer_sdp = "\
v=0\r\n\
o=- 1 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
a=mid:0\r\n\
a=ice-ufrag:ufrg\r\n\
a=ice-pwd:password1234567890123456\r\n";

    let err = handle_whep_offer_with_ttl(
        &state,
        cam_id,
        "main",
        &admin_actor(),
        offer_sdp,
        GO2RTC_WHEP_SESSION_TTL,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        swatch::utils::api_response::AppError::ServiceUnavailable(_)
    ));
    assert!(err.to_string().contains("go2rtc"));
    assert!(state.whep_sessions.lock().await.is_empty());

    state.writer.shutdown().await;
}

#[tokio::test]
async fn whep_proxies_real_go2rtc_offer_delete_respects_u1_ttl_and_exposes_overview_flag() {
    assert_eq!(GO2RTC_WHEP_SESSION_TTL, Duration::from_secs(3600));
    let (_dir, state, app, jwt) = setup_test_app().await;
    let cam_id = insert_camera(&state, "Go2RtcWhepCam", "go2rtc", "always");

    let ov1 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/system/overview")
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ov1.status(), StatusCode::OK);
    let ov1_json: Value =
        serde_json::from_slice(&ov1.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(ov1_json["data"]["go2rtc_whep_available"], false);
    assert!(ov1_json["data"]["ffmpeg_available"].is_boolean());
    assert_eq!(ov1_json["data"]["offsite_s3_enabled"], false);

    let put_hits = Arc::new(AtomicUsize::new(0));
    let post_hits = Arc::new(AtomicUsize::new(0));
    let delete_hits = Arc::new(AtomicUsize::new(0));
    let put_c = put_hits.clone();
    let post_c = post_hits.clone();
    let del_c = delete_hits.clone();

    let mock_answer = "v=0\r\no=- 999 2 IN IP4 127.0.0.1\r\ns=MockGo2RtcAnswer\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=sendonly\r\n";
    let mock_app = Router::new()
        .route(
            "/api/streams",
            axum::routing::put(move || {
                let c = put_c.clone();
                async move {
                    c.fetch_add(1, Ordering::Relaxed);
                    (StatusCode::OK, r#"{"ok":true}"#)
                }
            }),
        )
        .route(
            "/api/webrtc",
            axum::routing::post(move || {
                let c = post_c.clone();
                async move {
                    c.fetch_add(1, Ordering::Relaxed);
                    axum::response::Response::builder()
                        .status(StatusCode::CREATED)
                        .header("content-type", "application/sdp")
                        .header("location", "/api/webrtc?id=mock-go2rtc-session-42")
                        .body(Body::from(mock_answer))
                        .unwrap()
                }
            })
            .delete(move || {
                let c = del_c.clone();
                async move {
                    c.fetch_add(1, Ordering::Relaxed);
                    StatusCode::NO_CONTENT
                }
            }),
        );

    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    let now_ms = unix_now_ms();
    let endpoint_url = format!("http://{mock_addr}");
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

    let ov2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/system/overview")
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ov2.status(), StatusCode::OK);
    let ov2_json: Value =
        serde_json::from_slice(&ov2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(ov2_json["data"]["go2rtc_whep_available"], true);
    assert_eq!(ov2_json["data"]["api_version"], "v1");

    let offer_sdp = "\
v=0\r\n\
o=- 1 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
a=mid:0\r\n\
a=ice-ufrag:clnt\r\n\
a=ice-pwd:password1234567890123456\r\n";

    let post_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/streams/{cam_id}/whep?stream=main"))
                .header("authorization", format!("Bearer {jwt}"))
                .header("content-type", "application/sdp")
                .body(Body::from(offer_sdp))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post_resp.status(), StatusCode::CREATED);
    assert_eq!(
        post_resp.headers().get("X-SWatch-WHEP-Mode").unwrap(),
        "go2rtc"
    );
    let location = post_resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let answer_bytes = post_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        String::from_utf8(answer_bytes.to_vec()).unwrap(),
        mock_answer
    );
    assert_eq!(put_hits.load(Ordering::Relaxed), 1);
    assert_eq!(post_hits.load(Ordering::Relaxed), 1);
    assert_eq!(state.whep_sessions.lock().await.len(), 1);

    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(&location)
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert_eq!(state.whep_sessions.lock().await.len(), 0);
    assert_eq!(delete_hits.load(Ordering::Relaxed), 1);

    let ttl_resp = handle_whep_offer_with_ttl(
        &state,
        cam_id,
        "main",
        &admin_actor(),
        offer_sdp,
        Duration::from_millis(60),
    )
    .await
    .unwrap();
    assert_eq!(ttl_resp.status(), StatusCode::CREATED);
    assert_eq!(state.whep_sessions.lock().await.len(), 1);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if state.whep_sessions.lock().await.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "go2rtc WHEP entry must be locally evicted on TTL expiry"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(
        delete_hits.load(Ordering::Relaxed),
        1,
        "U1: TTL eviction MUST NOT send DELETE to go2rtc (protect Kiosk / TV Wall >1h sessions)"
    );

    mock_handle.abort();
    state.writer.shutdown().await;
}

#[tokio::test]
async fn system_overview_capabilities_and_camera_host_port_update_work() {
    let (_dir, state, app, jwt) = setup_test_app().await;
    let cam_id = insert_camera(&state, "TailscaleCam", "retina", "always");
    let now_ms = unix_now_ms();

    // 1. Overview exposes ffmpeg_available (bool) and offsite_s3_enabled (false -> true when enabled)
    let ov_before = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/system/overview")
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ov_before.status(), StatusCode::OK);
    let ov_before_json: Value =
        serde_json::from_slice(&ov_before.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(ov_before_json["data"]["ffmpeg_available"].is_boolean());
    assert_eq!(ov_before_json["data"]["offsite_s3_enabled"], false);

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO plugins(name, plugin_type, enabled, endpoint_url, config_enc_json, timeout_ms, updated_at) \
                 VALUES('Mock S3', 's3_offsite', 1, 'http://192.168.1.200:9000', '{}', 5000, ?1)",
                params![now_ms],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let ov_after = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/system/overview")
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ov_after.status(), StatusCode::OK);
    let ov_after_json: Value =
        serde_json::from_slice(&ov_after.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(ov_after_json["data"]["ffmpeg_available"].is_boolean());
    assert_eq!(ov_after_json["data"]["offsite_s3_enabled"], true);

    // 2. PUT /api/v1/cameras/:id rejects unsafe public IP and out-of-range ports
    let bad_ip = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/cameras/{cam_id}"))
                .header("authorization", format!("Bearer {jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "ip_address": "8.8.8.8" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_ip.status(), StatusCode::FORBIDDEN);

    let bad_port = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/cameras/{cam_id}"))
                .header("authorization", format!("Bearer {jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "onvif_port": 70000 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_port.status(), StatusCode::BAD_REQUEST);

    // 3. PUT /api/v1/cameras/:id updates ip_address, onvif_port, rtsp_port, brand, model cleanly
    let update_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/cameras/{cam_id}"))
                .header("authorization", format!("Bearer {jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "ip_address": "192-168-1-61-via-1",
                        "onvif_port": 2020,
                        "rtsp_port": 554,
                        "brand": "TP-Link",
                        "model": "Tapo C200",
                        "main_rtsp_url": "rtsp://192-168-1-61-via-1:554/stream1",
                        "enabled": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(update_resp.status(), StatusCode::OK);
    let updated: Value =
        serde_json::from_slice(&update_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(updated["data"]["ip_address"], "192-168-1-61-via-1");
    assert_eq!(updated["data"]["onvif_port"], 2020);
    assert_eq!(updated["data"]["rtsp_port"], 554);
    assert_eq!(updated["data"]["brand"], "TP-Link");
    assert_eq!(updated["data"]["model"], "Tapo C200");
    assert_eq!(
        updated["data"]["main_rtsp_url"],
        "rtsp://192-168-1-61-via-1:554/stream1"
    );

    state.writer.shutdown().await;
}
