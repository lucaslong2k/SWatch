use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use bytes::Bytes;
use http_body_util::BodyExt;
use rusqlite::params;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::cli::cli_command::UninstallOptions;
use swatch::cli::cli_runner::{
    CliCommand, UninstallPaths, UninstallPurgeSelection, parse_cli_invocation,
    run_uninstall_with_options,
};
use swatch::cli::install_manifest::{InstallManifest, ManifestPaths};
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::modules::ingest::bitstream_motion_detector::BitstreamMotionDetector;
use swatch::modules::ingest::ffmpeg_fallback_ingest::demux_fmp4_pipe_boxes;
use swatch::modules::ingest::media_hub::MediaHub;
use swatch::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use swatch::modules::notifications::mqtt_bridge::{
    MqttCameraRef, build_ha_discovery_configs, handle_inbound_mqtt_command,
};
use swatch::modules::playback::virtual_mp4_splicer::splice_clip_bytes_bounded;
use swatch::modules::storage::micro_fmp4_writer::{
    MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig,
};
use swatch::modules::streaming::rtsp_backchannel_client::{
    BackchannelError, RtspOnvifBackchannelClient,
};
use swatch::utils::crypto_helper::create_jwt;
use swatch::utils::time_formatter::unix_now_ms;

async fn setup_app() -> (TempDir, AppState, Router, String) {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let hw = HardwareProfile::detect();
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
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

fn synthetic_codec_h264_pcma() -> StreamCodecInfo {
    let entry = minimal_h264_avc1_box();
    StreamCodecInfo {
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
    }
}

fn avcc_nalu(nal: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(4 + nal.len());
    out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
    out.extend_from_slice(nal);
    Bytes::from(out)
}

fn parse_top_level_fourccs(buf: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]);
        let tag = String::from_utf8_lossy(&buf[pos + 4..pos + 8]).to_string();
        let box_len = if size32 == 1 && pos + 16 <= buf.len() {
            u64::from_be_bytes([
                buf[pos + 8],
                buf[pos + 9],
                buf[pos + 10],
                buf[pos + 11],
                buf[pos + 12],
                buf[pos + 13],
                buf[pos + 14],
                buf[pos + 15],
            ]) as usize
        } else {
            size32 as usize
        };
        if box_len < 8 || pos + box_len > buf.len() {
            break;
        }
        out.push(tag);
        pos += box_len;
    }
    out
}

async fn write_synthetic_g711_segment(
    state: &AppState,
    data_dir: &Path,
) -> (i64, i64, i64, std::path::PathBuf) {
    let now_ms = unix_now_ms();
    let base_ms = now_ms - 60_000;
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, has_ptz, has_audio, has_two_way_audio, enabled, status, created_at)
         VALUES('cam-conv-1', 'Conv Cam', '192.0.2.10', 80, 554, 'Test', 'T1', 'admin', '', 'retina', 'rtsp://127.0.0.1:5999/main', 'rtsp://127.0.0.1:5999/sub', 1, 'tcp', 'always', '{}', 'main', 1, 0, 1, 1, 1, 'recording', ?1)",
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

    let mut writer = MicroFmp4Writer::new(
        state.pool.clone(),
        state.writer.clone(),
        state.event_bus.clone(),
        state.db_uuid.clone(),
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: "cam-conv-1".to_string(),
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

    let codec = Arc::new(synthetic_codec_h264_pcma());
    let mut dts_v = 0i64;
    let mut dts_a = 0i64;
    for gop in 0..2 {
        for frame in 0..50 {
            let wall = base_ms + (gop * 50 + frame) * 40;
            let nal = if frame == 0 {
                avcc_nalu(&[0x65, 0x88, 0x84, 0x21, 0xA0, 0x11, 0x22, 0x33])
            } else {
                avcc_nalu(&[0x41, 0x9A, 0x24, 0x11, 0x22])
            };
            writer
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
    }
    writer.flush_and_close().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;

    let rel_path: String = state
        .pool
        .read(|c| {
            Ok(c.query_row(
                "SELECT relative_path FROM recording_segments WHERE camera_id = ?1 LIMIT 1",
                params![cam_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let full_path = data_dir.join("recordings").join(rel_path);
    (cam_id, base_ms - 1_000, base_ms + 10_000, full_path)
}

#[tokio::test]
async fn ffmpeg_fallback_demuxer_parses_fmp4_pipe_boxes_into_media_packets() {
    let (dir, state, _app, _jwt) = setup_app().await;
    let (_cam_id, _from, _to, seg_path) = write_synthetic_g711_segment(&state, dir.path()).await;
    let raw = fs::read(&seg_path).expect("read synthetic micro-fmp4 segment");

    let (codec, packets) = demux_fmp4_pipe_boxes(&raw, 42).expect("demux fMP4 pipe boxes");
    assert_eq!(codec.video_codec, VideoCodecType::H264);
    assert_eq!(codec.audio_codec, Some(AudioCodecType::Pcma));
    assert_eq!(codec.width, 64);
    assert_eq!(codec.height, 64);
    let video_cnt = packets
        .iter()
        .filter(|p| p.track == PacketTrack::Video)
        .count();
    let audio_cnt = packets
        .iter()
        .filter(|p| p.track == PacketTrack::Audio)
        .count();
    assert_eq!(video_cnt, 100);
    assert!(audio_cnt > 0);
    assert!(
        packets
            .iter()
            .any(|p| p.track == PacketTrack::Video && p.is_keyframe)
    );
    assert!(packets.iter().all(|p| p.session_epoch == 42));
    state.writer.shutdown().await;
}

#[test]
fn bitstream_motion_detector_warms_up_triggers_on_three_spikes_and_respects_cooldown() {
    let detector = BitstreamMotionDetector::new();
    let make_pkt = |size: usize, is_keyframe: bool| MediaPacket {
        track: PacketTrack::Video,
        is_keyframe,
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 3_600,
        wall_clock_ms: 0,
        session_epoch: 1,
        rtp_loss: 0,
        data: Bytes::from(vec![0x11u8; size]),
        codec_info: None,
    };

    for i in 0..12 {
        assert!(
            detector
                .observe_packet(7, &make_pkt(400, false), 1_000 + i * 40)
                .is_none()
        );
    }
    assert!(
        detector
            .observe_packet(7, &make_pkt(25_000, true), 2_000)
            .is_none()
    );

    assert!(
        detector
            .observe_packet(7, &make_pkt(4_500, false), 2_040)
            .is_none()
    );
    assert!(
        detector
            .observe_packet(7, &make_pkt(4_600, false), 2_080)
            .is_none()
    );
    assert!(!detector.has_recent_activity(7, 5_000, 2_080));

    let conf = detector
        .observe_packet(7, &make_pkt(4_800, false), 2_120)
        .expect("3rd consecutive spike must trigger motion");
    assert!((0.55..=0.99).contains(&conf));
    assert!(detector.has_recent_activity(7, 5_000, 3_000));

    for step in 0..3 {
        assert!(
            detector
                .observe_packet(7, &make_pkt(5_000, false), 5_000 + step * 40)
                .is_none()
        );
    }

    assert!(
        detector
            .observe_packet(7, &make_pkt(5_000, false), 18_000)
            .is_none()
    );
    assert!(
        detector
            .observe_packet(7, &make_pkt(5_000, false), 18_040)
            .is_none()
    );
    assert!(
        detector
            .observe_packet(7, &make_pkt(5_000, false), 18_080)
            .is_some()
    );
}

#[tokio::test]
async fn standard_mp4_export_bounded_clip_wav_fallback_and_live_mse_gate_work() {
    let (dir, state, app, jwt) = setup_app().await;
    let (cam_id, from_ms, to_ms, _seg_path) =
        write_synthetic_g711_segment(&state, dir.path()).await;

    let resp_mp4 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/export.mp4?from={from_ms}&to={to_ms}&format=mp4"
                ))
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_mp4.status(), StatusCode::OK);
    assert_eq!(
        resp_mp4
            .headers()
            .get("x-swatch-container")
            .and_then(|v| v.to_str().ok()),
        Some("mp4")
    );
    let mp4_bytes = resp_mp4.into_body().collect().await.unwrap().to_bytes();
    let boxes = parse_top_level_fourccs(&mp4_bytes);
    assert_eq!(boxes, vec!["ftyp", "moov", "mdat"]);
    assert!(!mp4_bytes.windows(4).any(|w| w == b"mvex"));
    assert!(!mp4_bytes.windows(4).any(|w| w == b"moof"));
    assert!(mp4_bytes.windows(4).any(|w| w == b"co64"));
    assert!(mp4_bytes.windows(4).any(|w| w == b"stss"));
    assert!(mp4_bytes.windows(4).any(|w| w == b"fLaC"));

    let resp_range = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/export.mp4?from={from_ms}&to={to_ms}&format=mp4"
                ))
                .header("authorization", format!("Bearer {jwt}"))
                .header("range", "bytes=0-63")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_range.status(), StatusCode::PARTIAL_CONTENT);
    let range_bytes = resp_range.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(range_bytes.as_ref(), &mp4_bytes[..64]);

    let bounded = splice_clip_bytes_bounded(&state, cam_id, from_ms, to_ms, 12 * 1024 * 1024)
        .await
        .expect("bounded standard mp4 clip");
    assert_eq!(
        parse_top_level_fourccs(&bounded),
        vec!["ftyp", "moov", "mdat"]
    );

    let resp_wav = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/audio.wav?from={from_ms}&to={to_ms}"
                ))
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_wav.status(), StatusCode::OK);
    assert_eq!(
        resp_wav
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("audio/wav")
    );
    let wav_bytes = resp_wav.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");
    assert_eq!(&wav_bytes[36..40], b"data");
    assert!(wav_bytes.len() > 44);

    let resp_wav_206 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/audio.wav?from={from_ms}&to={to_ms}"
                ))
                .header("authorization", format!("Bearer {jwt}"))
                .header("range", "bytes=0-43")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_wav_206.status(), StatusCode::PARTIAL_CONTENT);
    let wav_hdr = resp_wav_206.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(wav_hdr.as_ref(), &wav_bytes[..44]);

    let share_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/share")
                .header("authorization", format!("Bearer {jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "camera_id": cam_id,
                        "start_time_ms": from_ms,
                        "end_time_ms": to_ms,
                        "expires_in_hours": 1
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(share_resp.status(), StatusCode::OK);
    let share_json: serde_json::Value =
        serde_json::from_slice(&share_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let token = share_json["token"].as_str().unwrap();
    let pub_wav = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/public/share/{token}/audio.wav"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pub_wav.status(), StatusCode::OK);
    let pub_wav_bytes = pub_wav.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&pub_wav_bytes[0..4], b"RIFF");

    let codec = synthetic_codec_h264_pcma();
    let (hub, _tx) = MediaHub::start_synthetic(cam_id, codec, Vec::new());
    state.media_hubs.lock().await.insert(cam_id, hub);
    let live_resp = app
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
    assert_eq!(live_resp.status(), StatusCode::OK);
    assert_eq!(
        live_resp
            .headers()
            .get("x-swatch-stream-target")
            .and_then(|v| v.to_str().ok()),
        Some("native-player")
    );
    assert_eq!(
        live_resp
            .headers()
            .get("x-swatch-g711-stripped")
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    if let Some(hub) = state.media_hubs.lock().await.remove(&cam_id) {
        hub.stop().await;
    }
    state.writer.shutdown().await;
}

#[tokio::test]
async fn direct_rtsp_onvif_backchannel_transmits_rtp_and_detects_551_unsupported() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let received_rtp_frames = Arc::new(std::sync::Mutex::new(0usize));
    let seen_teardown = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rtp_c = received_rtp_frames.clone();
    let td_c = seen_teardown.clone();

    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        let sdp = "v=0\r\nm=video 0 RTP/AVP 96\r\na=control:trackID=1\r\nm=audio 0 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendonly\r\na=control:trackID=back\r\n";

        loop {
            let n = sock.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);

            while !buf.is_empty() {
                if buf[0] == b'$' {
                    if buf.len() < 4 {
                        break;
                    }
                    let plen = u16::from_be_bytes([buf[2], buf[3]]) as usize;
                    if buf.len() < 4 + plen {
                        break;
                    }
                    assert_eq!(buf[1], 0);
                    assert_eq!(buf[4], 0x80);
                    assert_eq!(buf[5] & 0x7F, 0);
                    *rtp_c.lock().unwrap() += 1;
                    buf.drain(..4 + plen);
                } else if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let req = String::from_utf8_lossy(&buf[..pos]).to_string();
                    buf.drain(..pos + 4);
                    let cseq = req
                        .lines()
                        .find_map(|l| l.strip_prefix("CSeq:").map(|v| v.trim().to_string()))
                        .unwrap_or_else(|| "1".to_string());
                    if req.starts_with("DESCRIBE ") {
                        assert!(req.contains("Require: www.onvif.org/ver20/backchannel"));
                        let resp = format!(
                            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
                            sdp.len()
                        );
                        sock.write_all(resp.as_bytes()).await.unwrap();
                    } else if req.starts_with("SETUP ") {
                        assert!(req.contains("mode=play"));
                        let resp = format!(
                            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: SW12345;timeout=60\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;mode=play\r\n\r\n"
                        );
                        sock.write_all(resp.as_bytes()).await.unwrap();
                    } else if req.starts_with("PLAY ") {
                        let resp =
                            format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: SW12345\r\n\r\n");
                        sock.write_all(resp.as_bytes()).await.unwrap();
                    } else if req.starts_with("TEARDOWN ") {
                        td_c.store(true, std::sync::atomic::Ordering::SeqCst);
                        let resp = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n\r\n");
                        let _ = sock.write_all(resp.as_bytes()).await;
                        return;
                    }
                } else {
                    break;
                }
            }
        }
    });

    let mut client =
        RtspOnvifBackchannelClient::connect(&format!("rtsp://127.0.0.1:{port}/main"), "", "")
            .await
            .expect("connect mock ONVIF backchannel");
    assert_eq!(client.codec_name(), "pcmu");
    client
        .send_g711_audio(&[0xFFu8; 320])
        .await
        .expect("send 2 G.711 RTP frames");
    client.teardown().await;
    srv.await.unwrap();
    assert_eq!(*received_rtp_frames.lock().unwrap(), 2);
    assert!(seen_teardown.load(std::sync::atomic::Ordering::SeqCst));

    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener2.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"RTSP/1.0 551 Option Not Supported\r\nCSeq: 1\r\n\r\n")
                .await;
        }
    });
    let err =
        RtspOnvifBackchannelClient::connect(&format!("rtsp://127.0.0.1:{port2}/main"), "", "")
            .await
            .err()
            .expect("551 must return Unsupported error");
    assert!(matches!(err, BackchannelError::Unsupported(_)));
}

#[tokio::test]
async fn mqtt_host_telemetry_discovery_and_snooze_60m_unsnooze_commands_work() {
    let (_dir, state, _app, _jwt) = setup_app().await;
    let configs = build_ha_discovery_configs(
        &state.db_uuid,
        "swatch",
        "homeassistant",
        &[MqttCameraRef {
            id: 1,
            name: "Yard".into(),
            brand: "ONVIF".into(),
            model: "Cam".into(),
            status: "online".into(),
        }],
    );

    for suffix in [
        "/ac_power/config",
        "/battery_pct/config",
        "/eco_mode/config",
        "/cpu_temp/config",
        "/storage_free_pct/config",
        "/snooze_60m/config",
        "/unsnooze/config",
    ] {
        assert!(
            configs.iter().any(|c| c.topic.ends_with(suffix)),
            "missing HA discovery topic ending with {suffix}"
        );
    }

    let r60 = handle_inbound_mqtt_command(&state, "swatch", "swatch/alerts/snooze_60m", "60")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r60, ("swatch/system/snooze".to_string(), "ON".to_string()));

    let run = handle_inbound_mqtt_command(&state, "swatch", "swatch/alerts/unsnooze", "0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run, ("swatch/system/snooze".to_string(), "OFF".to_string()));
    state.writer.shutdown().await;
}

#[test]
fn cli_uninstall_keep_db_flag_and_single_command_runner_invariant_hold() {
    let args: Vec<String> = ["swatch", "uninstall", "--keep-db", "--yes"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let parsed = parse_cli_invocation(&args).unwrap();
    assert!(parsed.assume_yes);
    assert!(matches!(
        parsed.cmd,
        CliCommand::Uninstall(UninstallOptions {
            purge_videos: false,
            keep_db: true,
            ..
        })
    ));

    let sandbox = TempDir::new().unwrap();
    let data_dir = sandbox.path().join("data");
    fs::create_dir_all(data_dir.join("recordings")).unwrap();
    fs::write(data_dir.join("swatch.db"), b"sqlite-placeholder").unwrap();
    fs::write(
        data_dir.join("recordings").join("clip.mp4"),
        b"mp4-placeholder",
    )
    .unwrap();

    let mut manifest = InstallManifest::new("test", 8080, &data_dir);
    manifest.paths = ManifestPaths {
        binary_path: sandbox.path().join("swatch"),
        prev_binary_path: sandbox.path().join("swatch.prev"),
        symlink_path: sandbox.path().join("sw"),
        systemd_units: vec![sandbox.path().join("swatch.service")],
        legacy_cleanup_paths: vec![sandbox.path().join("sudoers")],
        data_dir: data_dir.clone(),
        staged_update_dir: data_dir.join("staged"),
        config_backups_dir: data_dir.join("backups"),
        log_dir: sandbox.path().join("logs"),
        lock_files: Vec::new(),
    };
    let paths = UninstallPaths::from_manifest(manifest, false, true);
    let selection = UninstallPurgeSelection {
        keep_db: true,
        ..UninstallPurgeSelection::default()
    };
    let outcome = run_uninstall_with_options(&paths, selection, true, false).unwrap();
    assert!(outcome.preserved_db);
    assert!(data_dir.join("swatch.db").exists());
    assert!(data_dir.join("recordings").join("clip.mp4").exists());

    fn scan_dir(dir: &Path, hits: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan_dir(&path, hits);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                let text = fs::read_to_string(&path).unwrap();
                if text.contains("Command::new") {
                    hits.push(path.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    let mut hits = Vec::new();
    scan_dir(Path::new("src"), &mut hits);
    assert_eq!(hits, vec!["src/utils/command_runner.rs"]);
}

#[tokio::test]
async fn standard_mp4_real_h264_g711_decodes_cleanly_in_ffmpeg() {
    let Ok(check) = std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
    else {
        return;
    };
    if !check.status.success() {
        return;
    }
    let has_x264 = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| {
            o.status.success() && String::from_utf8_lossy(&o.stdout).contains("libx264")
        });
    let has_lavfi = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-formats"])
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("lavfi"));
    if !has_x264 || !has_lavfi {
        return;
    }

    let (dir, state, app, jwt) = setup_app().await;
    let src_fmp4 = dir.path().join("real_src.mp4");
    let gen_out = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x120:rate=25:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=8000:duration=3",
            "-c:v",
            "libx264",
            "-profile:v",
            "baseline",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "25",
            "-c:a",
            "pcm_alaw",
            "-f",
            "mov",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
        ])
        .arg(&src_fmp4)
        .output()
        .expect("run ffmpeg generator");
    assert!(
        gen_out.status.success(),
        "ffmpeg generator failed: {}",
        String::from_utf8_lossy(&gen_out.stderr)
    );

    let raw_pipe = fs::read(&src_fmp4).unwrap();
    let (_codec, packets) = demux_fmp4_pipe_boxes(&raw_pipe, 1).expect("demux real ffmpeg fMP4");
    assert!(!packets.is_empty());

    let now_ms = unix_now_ms();
    let base_ms = now_ms - 30_000;
    let conn = state.pool.open_writer_conn().unwrap();
    conn.execute(
        "INSERT INTO cameras(uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, record_stream, storage_volume_id, has_ptz, has_audio, has_two_way_audio, enabled, status, created_at)
         VALUES('cam-real-ff', 'Real FF Cam', '192.0.2.11', 80, 554, 'Test', 'T2', 'admin', '', 'ffmpeg_fallback', 'rtsp://127.0.0.1:5999/main', NULL, 1, 'tcp', 'always', '{}', 'main', 1, 0, 1, 0, 1, 'recording', ?1)",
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

    let mut writer = MicroFmp4Writer::new(
        state.pool.clone(),
        state.writer.clone(),
        state.event_bus.clone(),
        state.db_uuid.clone(),
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: "cam-real-ff".to_string(),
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

    for (idx, pkt) in packets.into_iter().enumerate() {
        let mut p = (*pkt).clone();
        p.wall_clock_ms = base_ms + (idx as i64) * 15;
        writer.write_packet(&p).unwrap();
    }
    writer.flush_and_close().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/export.mp4?from={}&to={}&format=mp4",
                    base_ms - 1_000,
                    base_ms + 30_000
                ))
                .header("authorization", format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let out_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        parse_top_level_fourccs(&out_bytes),
        vec!["ftyp", "moov", "mdat"]
    );

    let out_mp4 = dir.path().join("exported_standard.mp4");
    fs::write(&out_mp4, &out_bytes).unwrap();
    let decode = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&out_mp4)
        .args(["-f", "null", "-"])
        .output()
        .expect("run ffmpeg decode verification");
    let stderr = String::from_utf8_lossy(&decode.stderr);
    assert!(
        decode.status.success() && stderr.trim().is_empty(),
        "ffmpeg decode of Standard Unfragmented MP4 failed: status={:?} stderr={stderr}",
        decode.status
    );
    state.writer.shutdown().await;
}
