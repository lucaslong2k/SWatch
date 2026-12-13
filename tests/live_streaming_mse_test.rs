use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use bytes::Bytes;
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
use swatch::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use swatch::modules::streaming::fmp4_live_muxer::{
    Fmp4LiveMuxer, mse_audio_mode, mse_mime_codec_string, should_include_audio_in_mse,
};
use swatch::modules::streaming::live_fmp4_http_handler::mux_live_fmp4_bootstrap;
use swatch::modules::streaming::ll_hls_service::{HlsSegment, render_m3u8_playlist};
use swatch::utils::g711_decoder::{decode_alaw_to_pcm16_le, decode_ulaw_to_pcm16_le};

fn make_h265_pcma_codec() -> StreamCodecInfo {
    StreamCodecInfo {
        video_codec: VideoCodecType::H265,
        width: 1920,
        height: 2160,
        fps: 15,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"h265-pcma-1920x2160".to_vec(),
        audio_codec: Some(AudioCodecType::Pcma),
        audio_sample_rate: 8000,
        audio_channels: 1,
        audio_sample_entry: None,
    }
}

fn make_h264_aac_codec() -> StreamCodecInfo {
    StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 1280,
        height: 720,
        fps: 25,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"h264-aac-720p".to_vec(),
        audio_codec: Some(AudioCodecType::Aac),
        audio_sample_rate: 44100,
        audio_channels: 2,
        audio_sample_entry: None,
    }
}

#[test]
fn g711_firewall_strips_pcma_from_mse_fmp4_while_keeping_aac() {
    let h265_pcma = make_h265_pcma_codec();
    assert!(!should_include_audio_in_mse(&h265_pcma));
    assert_eq!(mse_audio_mode(&h265_pcma), "separated_pcm");
    let mime = mse_mime_codec_string(&h265_pcma);
    assert!(mime.contains("hvc1"));
    assert!(!mime.contains("alaw") && !mime.contains("pcma"));

    let mut muxer = Fmp4LiveMuxer::new(h265_pcma.clone());
    assert!(!muxer.include_audio());
    let init = muxer.init_segment();
    assert!(
        !init
            .windows(4)
            .any(|w| w == b"soun" || w == b"alaw" || w == b"ulaw")
    );
    assert!(init.windows(4).any(|w| w == b"vide"));

    let h265_pcma_arc = Arc::new(h265_pcma.clone());
    let v1 = MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(vec![0x11; 1024]),
        pts_90k: 90_000,
        dts_90k: 90_000,
        duration_90k: 6000,
        wall_clock_ms: 1_700_000_001_000,
        is_keyframe: true,
        codec_info: Some(h265_pcma_arc.clone()),
        session_epoch: 1,
        rtp_loss: 0,
    };
    let a1 = MediaPacket {
        track: PacketTrack::Audio,
        data: Bytes::from(vec![0x55; 160]),
        pts_90k: 90_000,
        dts_90k: 90_000,
        duration_90k: 160,
        wall_clock_ms: 1_700_000_001_020,
        is_keyframe: true,
        codec_info: Some(h265_pcma_arc),
        session_epoch: 1,
        rtp_loss: 0,
    };
    let v2 = MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(vec![0x22; 512]),
        pts_90k: 96_000,
        dts_90k: 96_000,
        duration_90k: 6000,
        wall_clock_ms: 1_700_000_001_066,
        is_keyframe: false,
        codec_info: None,
        session_epoch: 1,
        rtp_loss: 0,
    };

    assert!(muxer.push_packet_low_latency(&v1, 2).is_none());
    assert!(muxer.push_packet_low_latency(&a1, 2).is_none());
    let (frag, dur) = muxer
        .push_packet_low_latency(&v2, 2)
        .expect("fragment emitted");
    assert!(dur > 0.05);
    assert!(frag.windows(4).any(|w| w == b"moof"));
    assert!(frag.windows(4).any(|w| w == b"mdat"));
    let traf_count = frag.windows(4).filter(|w| *w == b"traf").count();
    assert_eq!(traf_count, 1);

    let h264_aac = make_h264_aac_codec();
    assert!(should_include_audio_in_mse(&h264_aac));
    assert_eq!(mse_audio_mode(&h264_aac), "muxed_aac");
    let aac_muxer = Fmp4LiveMuxer::new(h264_aac);
    let aac_init = aac_muxer.init_segment();
    assert!(aac_init.windows(4).any(|w| w == b"soun"));
}

#[test]
fn g711_lut_decoder_and_ll_hls_playlist_work() {
    let alaw_pcm = decode_alaw_to_pcm16_le(&[0x55, 0xD5, 0x2A, 0xAA]);
    assert_eq!(alaw_pcm.len(), 8);
    let ulaw_pcm = decode_ulaw_to_pcm16_le(&[0xFF, 0x7F, 0x00, 0x80]);
    assert_eq!(ulaw_pcm.len(), 8);

    let m3u8 = render_m3u8_playlist(
        2,
        10,
        "sub",
        &[
            HlsSegment {
                seq: 10,
                filename: "seg_10.m4s".into(),
                duration_secs: 2.0,
                data: Bytes::from_static(b"moofmdat"),
            },
            HlsSegment {
                seq: 11,
                filename: "seg_11.m4s".into(),
                duration_secs: 2.0,
                data: Bytes::from_static(b"moofmdat"),
            },
        ],
    );
    assert!(m3u8.contains("#EXTM3U"));
    assert!(m3u8.contains("#EXT-X-VERSION:7"));
    assert!(m3u8.contains("#EXT-X-MEDIA-SEQUENCE:10"));
    assert!(m3u8.contains("#EXT-X-MAP:URI=\"init.mp4?stream=sub\""));
    assert!(m3u8.contains("seg_10.m4s?stream=sub"));
}

#[tokio::test]
async fn live_stream_endpoints_enforce_per_camera_rbac_and_query_token_auth() {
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
    let cam_id = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES('cam-live-1', 'Gate', '192.168.1.99', 'rtsp://127.0.0.1:65500/live', ?1, 0, 1000)",
                params![vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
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
    let login_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(login_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let admin_tok = login_json["data"]["token"].as_str().unwrap().to_string();

    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/streams/{cam_id}/snapshot.jpg"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let u_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/users")
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username":"noperm","password":"NoPerm!123","role":"viewer"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(u_resp.status(), StatusCode::OK);

    let v_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username":"noperm","password":"NoPerm!123"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let v_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(v_login.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let viewer_tok = v_json["data"]["token"].as_str().unwrap().to_string();

    let rejected_query_tok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam_id}/snapshot.jpg?token={admin_tok}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rejected_query_tok.status(), StatusCode::UNAUTHORIZED);

    let denied_hls = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/streams/{cam_id}/hls/index.m3u8"))
                .header("authorization", format!("Bearer {viewer_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied_hls.status(), StatusCode::FORBIDDEN);

    let ticket_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/stream-ticket")
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "scope_path_prefix": format!("/api/v1/streams/{cam_id}/") })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ticket_resp.status(), StatusCode::OK);
    let ticket_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(ticket_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let admin_ticket = ticket_json["data"]["ticket"].as_str().unwrap().to_string();

    let admin_snap = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam_id}/snapshot.jpg?ticket={admin_ticket}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(admin_snap.status(), StatusCode::NOT_FOUND);

    let reused_ticket = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam_id}/snapshot.jpg?ticket={admin_ticket}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reused_ticket.status(), StatusCode::UNAUTHORIZED);

    let unauth_live = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/streams/{cam_id}/live.mp4"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_live.status(), StatusCode::UNAUTHORIZED);

    let denied_live = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/streams/{cam_id}/live.mp4?stream=sub"))
                .header("authorization", format!("Bearer {viewer_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied_live.status(), StatusCode::FORBIDDEN);
}

#[test]
fn native_live_mp4_preserves_original_g711_audio_and_builds_ftyp_moov_moof_mdat() {
    let h265_pcma = make_h265_pcma_codec();
    let h265_pcma_arc = Arc::new(h265_pcma.clone());
    let gop = vec![
        Arc::new(MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from(vec![0x11; 512]),
            pts_90k: 90_000,
            dts_90k: 90_000,
            duration_90k: 6_000,
            wall_clock_ms: 1_700_000_001_000,
            is_keyframe: true,
            codec_info: Some(h265_pcma_arc.clone()),
            session_epoch: 1,
            rtp_loss: 0,
        }),
        Arc::new(MediaPacket {
            track: PacketTrack::Audio,
            data: Bytes::from(vec![0x55; 160]),
            pts_90k: 90_000,
            dts_90k: 90_000,
            duration_90k: 160,
            wall_clock_ms: 1_700_000_001_020,
            is_keyframe: true,
            codec_info: Some(h265_pcma_arc),
            session_epoch: 1,
            rtp_loss: 0,
        }),
    ];

    let (muxer_with_audio, bytes_with_audio) = mux_live_fmp4_bootstrap(&h265_pcma, &gop, true);
    assert!(muxer_with_audio.include_audio());
    assert!(bytes_with_audio.windows(4).any(|w| w == b"ftyp"));
    assert!(bytes_with_audio.windows(4).any(|w| w == b"moov"));
    assert!(bytes_with_audio.windows(4).any(|w| w == b"moof"));
    assert!(bytes_with_audio.windows(4).any(|w| w == b"mdat"));
    assert!(bytes_with_audio.windows(4).any(|w| w == b"soun"));
    assert!(bytes_with_audio.windows(4).any(|w| w == b"alaw"));

    let (muxer_muted, bytes_muted) = mux_live_fmp4_bootstrap(&h265_pcma, &gop, false);
    assert!(!muxer_muted.include_audio());
    assert!(bytes_muted.windows(4).any(|w| w == b"moov"));
    assert!(bytes_muted.windows(4).any(|w| w == b"moof"));
    assert!(!bytes_muted.windows(4).any(|w| w == b"soun"));
    assert!(!bytes_muted.windows(4).any(|w| w == b"alaw"));
}

#[tokio::test]
async fn live_mp4_http_endpoint_streams_ftyp_moov_moof_mdat_preserving_g711() {
    use http_body_util::BodyExt;
    use swatch::modules::ingest::media_hub::MediaHub;
    use swatch::utils::crypto_helper::create_jwt;

    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let hw = HardwareProfile::detect();
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
        .await
        .unwrap();
    let state = AppState::from_bootstrap(dir.path().to_path_buf(), pool, writer, boot, hw).unwrap();
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, enabled, status, created_at)
         VALUES('live-mp4-cam', 'Native Client Cam', '192.168.1.99', 80, 554, 'Dahua', 'N', 'admin', '', 'retina', 'rtsp://192.168.1.99:554/main', 1, 'tcp', 'always', '{}', 'main', 1, 1, 'online', 1)",
        [],
    )
    .unwrap();
    let cam_id = conn.last_insert_rowid();
    drop(conn);

    let codec = make_h265_pcma_codec();
    let codec_arc = Arc::new(codec.clone());
    let gop = vec![
        Arc::new(MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from(vec![0x11; 512]),
            pts_90k: 90_000,
            dts_90k: 90_000,
            duration_90k: 6_000,
            wall_clock_ms: 1_700_000_001_000,
            is_keyframe: true,
            codec_info: Some(codec_arc.clone()),
            session_epoch: 1,
            rtp_loss: 0,
        }),
        Arc::new(MediaPacket {
            track: PacketTrack::Audio,
            data: Bytes::from(vec![0x55; 160]),
            pts_90k: 90_000,
            dts_90k: 90_000,
            duration_90k: 160,
            wall_clock_ms: 1_700_000_001_020,
            is_keyframe: true,
            codec_info: Some(codec_arc),
            session_epoch: 1,
            rtp_loss: 0,
        }),
    ];
    let (hub, _tx) = MediaHub::start_synthetic(cam_id, codec, gop);
    state.media_hubs.lock().await.insert(cam_id, hub);

    let admin_jwt = create_jwt(&state.jwt_secret, 1, "admin", "admin", 3600).unwrap();
    let app = build_router(state.clone());

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/streams/{cam_id}/live.mp4?stream=main"))
                .header("authorization", format!("Bearer {admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("content-type").unwrap(), "video/mp4");
    assert_eq!(resp.headers().get("cache-control").unwrap(), "no-store");

    let mut body = resp.into_body();
    let first_chunk = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
        .await
        .expect("bootstrap chunk timeout")
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();

    assert!(first_chunk.windows(4).any(|w| w == b"ftyp"));
    assert!(first_chunk.windows(4).any(|w| w == b"moov"));
    assert!(first_chunk.windows(4).any(|w| w == b"moof"));
    assert!(first_chunk.windows(4).any(|w| w == b"mdat"));
    assert!(first_chunk.windows(4).any(|w| w == b"soun"));
    assert!(first_chunk.windows(4).any(|w| w == b"alaw"));

    if let Some(h) = state.media_hubs.lock().await.remove(&cam_id) {
        h.stop().await;
    }
}

#[test]
fn fmp4_live_muxer_lagged_resync_reanchors_av_tfdt_and_caps_pending_audio() {
    let codec = make_h264_aac_codec();
    let codec_arc = Arc::new(codec.clone());
    let mut muxer = Fmp4LiveMuxer::new(codec);

    for i in 0..50i64 {
        let v = MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from(vec![0x11; 256]),
            pts_90k: i * 3_600,
            dts_90k: i * 3_600,
            duration_90k: 3_600,
            wall_clock_ms: 1_700_000_000_000 + i * 40,
            is_keyframe: i % 25 == 0,
            codec_info: Some(codec_arc.clone()),
            session_epoch: 1,
            rtp_loss: 0,
        };
        let _ = muxer.push_packet_low_latency(&v, 2);
        if i < 10 {
            let a = MediaPacket {
                track: PacketTrack::Audio,
                data: Bytes::from(vec![0x22; 128]),
                pts_90k: i * 3_600,
                dts_90k: i * 3_600,
                duration_90k: 1024,
                wall_clock_ms: 1_700_000_000_000 + i * 40,
                is_keyframe: true,
                codec_info: Some(codec_arc.clone()),
                session_epoch: 1,
                rtp_loss: 0,
            };
            let _ = muxer.push_packet_low_latency(&a, 2);
        }
    }

    muxer.discard_pending_for_resync();
    let (v_tfdt, a_tfdt) = muxer.decode_times();
    let v_sec = v_tfdt as f64 / 90_000.0;
    let a_sec = a_tfdt as f64 / 44_100.0;
    assert!(
        (v_sec - a_sec).abs() <= 0.05,
        "Expected re-anchored A/V tfdt after resync: v={v_sec:.3}s a={a_sec:.3}s"
    );

    for i in 0..300i64 {
        let a = MediaPacket {
            track: PacketTrack::Audio,
            data: Bytes::from(vec![0x33; 128]),
            pts_90k: 500_000 + i * 2_000,
            dts_90k: 500_000 + i * 2_000,
            duration_90k: 1024,
            wall_clock_ms: 1_700_000_010_000 + i * 23,
            is_keyframe: true,
            codec_info: Some(codec_arc.clone()),
            session_epoch: 2,
            rtp_loss: 0,
        };
        let _ = muxer.push_packet_low_latency(&a, 2);
    }
    assert!(
        muxer.pending_audio_len() <= 128,
        "pending_audio grew unbounded: {}",
        muxer.pending_audio_len()
    );
}

#[tokio::test]
async fn subscribe_camera_stream_sub_single_flight_prevents_duplicate_hubs() {
    use swatch::modules::cameras::camera_service::subscribe_camera_stream;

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

    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, enabled, status, created_at)
         VALUES('sf-sub-cam', 'Single Flight Cam', '127.0.0.1', 80, 65501, 'Test', 'S', 'admin', '', 'retina', 'rtsp://127.0.0.1:65501/main', 'rtsp://127.0.0.1:65501/sub', 0, 'tcp', 'always', '{}', 'main', 1, 0, 'offline', 1)",
        [],
    )
    .unwrap();
    let cam_id = conn.last_insert_rowid();
    drop(conn);

    let mut handles = Vec::new();
    for _ in 0..10 {
        let st = state.clone();
        handles.push(tokio::spawn(async move {
            subscribe_camera_stream(&st, cam_id, "sub").await.unwrap()
        }));
    }
    let mut subs = Vec::new();
    for h in handles {
        subs.push(h.await.unwrap());
    }

    let sub_hubs = state.sub_media_hubs.lock().await;
    assert_eq!(sub_hubs.len(), 1, "Must create exactly 1 sub MediaHub");
    assert_eq!(
        sub_hubs.get(&cam_id).unwrap().viewer_count(),
        10,
        "All 10 subscribers must attach to the single shared sub MediaHub"
    );
    drop(sub_hubs);
    drop(subs);

    if let Some(h) = state.sub_media_hubs.lock().await.remove(&cam_id) {
        h.stop().await;
    }
}
