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
use swatch::events::event_bus::EventBus;
use swatch::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use swatch::modules::storage::micro_fmp4_writer::{
    MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig,
};

fn make_h265_pcma_codec() -> StreamCodecInfo {
    StreamCodecInfo {
        video_codec: VideoCodecType::H265,
        width: 1920,
        height: 2160,
        fps: 15,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"h265-pcma-playback".to_vec(),
        audio_codec: Some(AudioCodecType::Pcma),
        audio_sample_rate: 8000,
        audio_channels: 1,
        audio_sample_entry: None,
    }
}

#[tokio::test]
async fn timeline_splice_mse_strip_export_and_share_link_lifecycle() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let admin_pwd = boot.initial_admin_password.clone().unwrap();
    let db_uuid = boot.db_uuid.clone();

    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool.clone(),
        writer.clone(),
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();

    let (vol_id, vol_uuid, mount_path): (i64, String, String) = pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let cam_uuid = "pb-cam-1";
    let cam_id = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES(?1, 'Driveway 4K', '192.168.1.60', 'rtsp://192.168.1.60/1', ?2, 0, 1000)",
                params![cam_uuid, vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let mut fmp4 = MicroFmp4Writer::new(
        pool.clone(),
        writer.clone(),
        EventBus::new(16),
        db_uuid,
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: cam_uuid.to_string(),
            stream_type: "main".into(),
            record_mode: "always".into(),
            record_schedule_json: "{}".into(),
            rotate_secs: 60,
            rotate_offset_sec: 0,
        },
        WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: vol_uuid,
            mount_path: mount_path.into(),
            min_free_percent: 0.0,
            reserved_free_bytes: 0,
        },
    );

    let base_ms = 1_764_200_000_000i64;
    let codec = Arc::new(make_h265_pcma_codec());
    for gop in 0..3i64 {
        let g_ms = base_ms + gop * 2_000;
        let g_pts = gop * 180_000;
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from(vec![0xBB; 4096]),
            pts_90k: g_pts,
            dts_90k: g_pts,
            duration_90k: 6000,
            wall_clock_ms: g_ms,
            is_keyframe: true,
            codec_info: if gop == 0 { Some(codec.clone()) } else { None },
            session_epoch: 1,
            rtp_loss: 0,
        })
        .unwrap();
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Audio,
            data: Bytes::from(vec![0x55; 320]),
            pts_90k: g_pts + 3000,
            dts_90k: g_pts + 3000,
            duration_90k: 320,
            wall_clock_ms: g_ms + 40,
            is_keyframe: true,
            codec_info: Some(codec.clone()),
            session_epoch: 1,
            rtp_loss: 0,
        })
        .unwrap();
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from(vec![0xCC; 2048]),
            pts_90k: g_pts + 6000,
            dts_90k: g_pts + 6000,
            duration_90k: 6000,
            wall_clock_ms: g_ms + 80,
            is_keyframe: false,
            codec_info: None,
            session_epoch: 1,
            rtp_loss: 0,
        })
        .unwrap();
    }
    fmp4.flush_and_close().unwrap();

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

    let tl_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/timeline?from={}&to={}",
                    base_ms - 10_000,
                    base_ms + 60_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tl_resp.status(), StatusCode::OK);
    let tl_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(tl_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(tl_json["segments"].as_array().unwrap().len(), 1);
    assert_eq!(tl_json["bands"].as_array().unwrap().len(), 1);

    let play_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/play.mp4?from={}&to={}&mse=1",
                    base_ms,
                    base_ms + 10_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(play_resp.status(), StatusCode::OK);
    assert_eq!(play_resp.headers().get("accept-ranges").unwrap(), "bytes");
    assert_eq!(
        play_resp.headers().get("X-SWatch-Audio-Codec").unwrap(),
        "flac"
    );
    assert_eq!(
        play_resp.headers().get("X-SWatch-G711-Remuxed").unwrap(),
        "flac"
    );
    assert_eq!(
        play_resp.headers().get("X-SWatch-G711-Stripped").unwrap(),
        "0"
    );
    let play_content_len: usize = play_resp
        .headers()
        .get("content-length")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let play_bytes = axum::body::to_bytes(play_resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(play_content_len, play_bytes.len());
    assert!(play_bytes.windows(4).any(|w| w == b"ftyp"));
    assert!(play_bytes.windows(4).any(|w| w == b"moov"));
    assert!(play_bytes.windows(4).any(|w| w == b"moof"));
    assert!(play_bytes.windows(4).any(|w| w == b"soun"));
    assert!(play_bytes.windows(4).any(|w| w == b"fLaC"));
    assert!(play_bytes.windows(4).any(|w| w == b"dfLa"));
    assert!(!play_bytes.windows(4).any(|w| w == b"alaw" || w == b"ulaw"));

    let mut reconstructed = Vec::with_capacity(play_bytes.len());
    let mid = (play_bytes.len() / 2).max(512);
    for (range_hdr, expected_len) in [
        ("bytes=0-511".to_string(), 512usize),
        (format!("bytes=512-{}", mid - 1), mid - 512),
        (format!("bytes={mid}-"), play_bytes.len() - mid),
    ] {
        let part_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/recordings/{cam_id}/play.mp4?from={}&to={}&mse=1",
                        base_ms,
                        base_ms + 10_000
                    ))
                    .header("authorization", format!("Bearer {admin_tok}"))
                    .header("range", range_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(part_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert!(part_resp.headers().get("content-range").is_some());
        let part_bytes = axum::body::to_bytes(part_resp.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(part_bytes.len(), expected_len);
        reconstructed.extend_from_slice(&part_bytes);
    }
    assert_eq!(reconstructed, play_bytes.as_ref());

    let oob_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/play.mp4?from={}&to={}&mse=1",
                    base_ms,
                    base_ms + 10_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("range", "bytes=999999999-")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(oob_resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    let strip_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/play.mp4?from={}&to={}&audio=strip",
                    base_ms,
                    base_ms + 10_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(strip_resp.status(), StatusCode::OK);
    assert_eq!(
        strip_resp.headers().get("X-SWatch-G711-Stripped").unwrap(),
        "1"
    );
    let strip_bytes = axum::body::to_bytes(strip_resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    assert!(
        !strip_bytes
            .windows(4)
            .any(|w| w == b"soun" || w == b"alaw" || w == b"fLaC")
    );

    let exp_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/export.mp4?from={}&to={}",
                    base_ms,
                    base_ms + 10_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(exp_resp.status(), StatusCode::OK);
    let disp = exp_resp
        .headers()
        .get("content-disposition")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(disp.starts_with("attachment; filename=\"swatch_cam"));
    let exp_content_len: usize = exp_resp
        .headers()
        .get("content-length")
        .expect("export.mp4 must expose exact Content-Length header")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let exp_bytes = axum::body::to_bytes(exp_resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(exp_content_len, exp_bytes.len());
    assert!(exp_bytes.windows(4).any(|w| w == b"soun"));
    assert!(exp_bytes.windows(4).any(|w| w == b"sidx"));

    let mut top_boxes = Vec::new();
    let mut off = 0usize;
    while off + 8 <= exp_bytes.len() {
        let sz = u32::from_be_bytes(exp_bytes[off..off + 4].try_into().unwrap()) as usize;
        assert!(sz >= 8 && off + sz <= exp_bytes.len());
        top_boxes.push(String::from_utf8_lossy(&exp_bytes[off + 4..off + 8]).to_string());
        off += sz;
    }
    assert_eq!(off, exp_bytes.len());
    assert_eq!(&top_boxes[..3], &["ftyp", "moov", "sidx"]);
    assert_eq!(top_boxes.last().map(String::as_str), Some("mfra"));

    let exp_seek =
        swatch::modules::storage::micro_fmp4_writer::inspect_fmp4_seek_metadata(&exp_bytes)
            .expect("export.mp4 must contain full mvhd/mehd/mfra seek metadata");
    assert!(exp_seek.mvhd_duration > 0);
    assert!(exp_seek.mehd_fragment_duration > 0);
    assert_eq!(
        u64::from(exp_seek.mvhd_duration),
        exp_seek.mehd_fragment_duration
    );
    assert!(exp_seek.mfra_box_size > 0);
    assert_eq!(exp_seek.mfro_parent_size, exp_seek.mfra_box_size);
    assert!(!exp_seek.tfra_video_entries.is_empty());
    for &(_t, moof_off) in &exp_seek.tfra_video_entries {
        let idx = moof_off as usize;
        assert_eq!(&exp_bytes[idx + 4..idx + 8], b"moof");
    }

    let create_share = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/share")
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "camera_id": cam_id,
                        "start_time_ms": base_ms,
                        "end_time_ms": base_ms + 10_000,
                        "expires_in_secs": 3600,
                        "password": "ClipSecret!99"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_share.status(), StatusCode::OK);
    let share_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(create_share.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let link_id = share_json["id"].as_i64().unwrap();
    let share_token = share_json["token"].as_str().unwrap().to_string();
    assert!(share_token.starts_with("sws_"));

    let locked_vid = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/public/share/{share_token}/video.mp4"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(locked_vid.status(), StatusCode::UNAUTHORIZED);

    let bad_unlock = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/public/share/{share_token}/unlock"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"password": "wrong"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_unlock.status(), StatusCode::UNAUTHORIZED);

    let ok_unlock = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/public/share/{share_token}/unlock"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"password": "ClipSecret!99"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_unlock.status(), StatusCode::OK);
    let unlock_tok = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(ok_unlock.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()["unlock_token"]
        .as_str()
        .unwrap()
        .to_string();

    let ok_vid = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/public/share/{share_token}/video.mp4?unlock={unlock_tok}&mse=1"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_vid.status(), StatusCode::OK);
    assert_eq!(
        ok_vid.headers().get("X-SWatch-Audio-Codec").unwrap(),
        "flac"
    );
    let share_bytes = axum::body::to_bytes(ok_vid.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    assert!(share_bytes.windows(4).any(|w| w == b"fLaC"));
    assert!(share_bytes.windows(4).any(|w| w == b"dfLa"));
    assert!(!share_bytes.windows(4).any(|w| w == b"alaw"));

    let revoke_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/share/{link_id}"))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoke_resp.status(), StatusCode::OK);

    let after_revoke = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/public/share/{share_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_revoke.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn multi_segment_splice_handles_video_only_then_pcma_audio_segment_cleanly() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let admin_pwd = boot.initial_admin_password.clone().unwrap();
    let db_uuid = boot.db_uuid.clone();

    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool.clone(),
        writer.clone(),
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();

    let (vol_id, vol_uuid, mount_path): (i64, String, String) = pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let cam_uuid = "pb-mixed-audio-cam";
    let cam_id = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES(?1, 'Mixed Cam', '192.168.1.61', 'rtsp://192.168.1.61/1', ?2, 0, 1000)",
                params![cam_uuid, vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let mut fmp4 = MicroFmp4Writer::new(
        pool.clone(),
        writer.clone(),
        EventBus::new(16),
        db_uuid,
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: cam_uuid.to_string(),
            stream_type: "main".into(),
            record_mode: "always".into(),
            record_schedule_json: "{}".into(),
            rotate_secs: 60,
            rotate_offset_sec: 0,
        },
        WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: vol_uuid,
            mount_path: mount_path.into(),
            min_free_percent: 0.0,
            reserved_free_bytes: 0,
        },
    );

    let base_ms = 1_764_300_000_000i64;

    let mut video_only = make_h265_pcma_codec();
    video_only.param_fingerprint = b"h265-video-only".to_vec();
    video_only.audio_codec = None;
    video_only.audio_sample_rate = 0;
    video_only.audio_channels = 0;
    let video_only = Arc::new(video_only);

    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(vec![0xAA; 2048]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 90_000,
        wall_clock_ms: base_ms,
        is_keyframe: true,
        codec_info: Some(video_only.clone()),
        session_epoch: 1,
        rtp_loss: 0,
    })
    .unwrap();
    fmp4.flush_and_close().unwrap();

    let mut with_audio = make_h265_pcma_codec();
    with_audio.param_fingerprint = b"h265-pcma-16k".to_vec();
    with_audio.audio_sample_rate = 16_000;
    let with_audio = Arc::new(with_audio);

    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(vec![0xBB; 2048]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 90_000,
        wall_clock_ms: base_ms + 2_000,
        is_keyframe: true,
        codec_info: Some(with_audio.clone()),
        session_epoch: 2,
        rtp_loss: 0,
    })
    .unwrap();
    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Audio,
        data: Bytes::from(vec![0x55; 16_000]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 16_000,
        wall_clock_ms: base_ms + 2_040,
        is_keyframe: true,
        codec_info: Some(with_audio),
        session_epoch: 2,
        rtp_loss: 0,
    })
    .unwrap();
    fmp4.flush_and_close().unwrap();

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

    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/play.mp4?from={}&to={}&mse=1",
                    base_ms,
                    base_ms + 10_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("X-SWatch-Audio-Codec").unwrap(), "flac");
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    assert!(bytes.windows(4).any(|w| w == b"fLaC"));
    assert!(bytes.windows(4).any(|w| w == b"dfLa"));
    assert!(!bytes.windows(4).any(|w| w == b"alaw"));
    let seek = swatch::modules::storage::micro_fmp4_writer::inspect_fmp4_seek_metadata(&bytes)
        .expect("mixed splice must produce valid fMP4 seek metadata");
    assert_eq!(seek.tfra_video_entries.len(), 2);
    assert_eq!(seek.tfra_audio_entries.len(), 2);
}

fn sum_mp4_trun_durations(mp4: &[u8]) -> (u64, u64, usize, usize) {
    let mut pos = 0usize;
    let mut v_ticks = 0u64;
    let mut a_ticks = 0u64;
    let mut v_moofs = 0usize;
    let mut a_moofs = 0usize;
    while pos + 8 <= mp4.len() {
        let sz = u32::from_be_bytes(mp4[pos..pos + 4].try_into().unwrap()) as usize;
        if sz < 8 || pos + sz > mp4.len() {
            break;
        }
        if &mp4[pos + 4..pos + 8] == b"moof" {
            let m = &mp4[pos + 8..pos + sz];
            let mut mp = 0usize;
            while mp + 8 <= m.len() {
                let csz = u32::from_be_bytes(m[mp..mp + 4].try_into().unwrap()) as usize;
                if csz < 8 || mp + csz > m.len() {
                    break;
                }
                if &m[mp + 4..mp + 8] == b"traf" {
                    let t = &m[mp + 8..mp + csz];
                    let mut tp = 0usize;
                    let mut tid = 0u32;
                    let mut tdur = 0u64;
                    while tp + 8 <= t.len() {
                        let tsz = u32::from_be_bytes(t[tp..tp + 4].try_into().unwrap()) as usize;
                        if tsz < 8 || tp + tsz > t.len() {
                            break;
                        }
                        let tb = &t[tp + 8..tp + tsz];
                        if &t[tp + 4..tp + 8] == b"tfhd" && tb.len() >= 8 {
                            tid = u32::from_be_bytes(tb[4..8].try_into().unwrap());
                        } else if &t[tp + 4..tp + 8] == b"trun" && tb.len() >= 8 {
                            let flags =
                                u32::from_be_bytes(tb[0..4].try_into().unwrap()) & 0x00FF_FFFF;
                            let cnt = u32::from_be_bytes(tb[4..8].try_into().unwrap()) as usize;
                            let mut off = 8
                                + if flags & 0x1 != 0 { 4 } else { 0 }
                                + if flags & 0x4 != 0 { 4 } else { 0 };
                            let step = if flags & 0x100 != 0 { 4 } else { 0 }
                                + if flags & 0x200 != 0 { 4 } else { 0 }
                                + if flags & 0x400 != 0 { 4 } else { 0 }
                                + if flags & 0x800 != 0 { 4 } else { 0 };
                            for _ in 0..cnt {
                                if off + 4 <= tb.len() && (flags & 0x100 != 0) {
                                    tdur += u64::from(u32::from_be_bytes(
                                        tb[off..off + 4].try_into().unwrap(),
                                    ));
                                }
                                off += step;
                            }
                        }
                        tp += tsz;
                    }
                    if tid == 1 {
                        v_ticks += tdur;
                        v_moofs += 1;
                    } else if tid == 2 {
                        a_ticks += tdur;
                        a_moofs += 1;
                    }
                }
                mp += csz;
            }
        }
        pos += sz;
    }
    (v_ticks, a_ticks, v_moofs, a_moofs)
}

#[tokio::test]
async fn splicer_handles_live_seg_186_discontinuity_and_29s_gop_in_playback_and_export() {
    use swatch::modules::storage::micro_fmp4_writer::{
        Fmp4Sample, build_fmp4_fragment, build_fmp4_init_segment,
    };

    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let hw = HardwareProfile::detect();
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let admin_pwd = boot.initial_admin_password.clone().unwrap();
    let state = AppState::from_bootstrap(dir.path().to_path_buf(), pool, writer, boot, hw).unwrap();

    let (vol_id, mount_path): (i64, String) = state
        .pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, mount_path FROM storage_volumes WHERE is_default = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let cam_id = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE storage_volumes SET min_free_percent = 0.0, reserved_free_bytes = 0 WHERE id = ?1",
                params![vol_id],
            )?;
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                 VALUES('cam-splicer-186', 'Cam 186 Splice', '192.168.1.186', 'rtsp://192.168.1.186/1', ?1, 1000)",
                params![vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let mut codec = make_h265_pcma_codec();
    codec.audio_sample_rate = 16_000;
    let init = build_fmp4_init_segment(&codec);

    let v1_samples: Vec<Fmp4Sample> = (0..204)
        .map(|i| Fmp4Sample {
            data: Bytes::from_static(&[0xAA; 64]),
            duration_ticks: 8_991,
            is_keyframe: i == 0,
        })
        .collect();
    let v1_ticks: u64 = v1_samples.iter().map(|s| u64::from(s.duration_ticks)).sum();
    let a1_samples_total = ((u128::from(v1_ticks) * 16_000) / 90_000) as u64;
    let mut a1_samples = Vec::new();
    let mut rem = a1_samples_total;
    while rem > 0 {
        let c = rem.min(512) as u32;
        a1_samples.push(Fmp4Sample {
            data: Bytes::from(vec![0x55; c as usize]),
            duration_ticks: c,
            is_keyframe: true,
        });
        rem -= u64::from(c);
    }
    let moof1 = build_fmp4_fragment(1, 0, &v1_samples, true, 0, &a1_samples);

    let v2_samples: Vec<Fmp4Sample> = (0..292)
        .map(|i| Fmp4Sample {
            data: Bytes::from_static(&[0xBB; 64]),
            duration_ticks: 8_994,
            is_keyframe: i == 0,
        })
        .collect();
    let v2_ticks: u64 = v2_samples.iter().map(|s| u64::from(s.duration_ticks)).sum();

    let moof2 = build_fmp4_fragment(2, v1_ticks, &v2_samples, true, a1_samples_total, &[]);

    let rel_path = "cam-splicer-186/2026-11-30/live_seg_186.mp4";
    let abs_path = std::path::PathBuf::from(&mount_path).join(rel_path);
    std::fs::create_dir_all(abs_path.parent().unwrap()).unwrap();
    let mut file_bytes = Vec::with_capacity(init.len() + moof1.len() + moof2.len());
    file_bytes.extend_from_slice(&init);
    let off1 = file_bytes.len() as u64;
    file_bytes.extend_from_slice(&moof1);
    let off2 = file_bytes.len() as u64;
    file_bytes.extend_from_slice(&moof2);
    std::fs::write(&abs_path, &file_bytes).unwrap();

    let mut gop_blob = Vec::new();
    gop_blob.extend_from_slice(&off1.to_le_bytes());
    gop_blob.extend_from_slice(&(moof1.len() as u32).to_le_bytes());
    gop_blob.extend_from_slice(&20_380u16.to_le_bytes());
    gop_blob.extend_from_slice(&1u16.to_le_bytes());
    gop_blob.extend_from_slice(&off2.to_le_bytes());
    gop_blob.extend_from_slice(&(moof2.len() as u32).to_le_bytes());
    gop_blob.extend_from_slice(&29_181u16.to_le_bytes());
    gop_blob.extend_from_slice(&1u16.to_le_bytes());

    let base_ms = 1_796_020_000_000i64;
    let total_dur_ms = (((v1_ticks + v2_ticks) * 1_000) / 90_000) as i64;
    let fsize = file_bytes.len() as i64;
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO recording_segments(camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, duration_ms, size_bytes, video_codec, audio_codec, width, height, fps, status, gop_index_blob, created_at) \
                 VALUES(?1, ?2, 'main', ?3, ?4, ?5, ?6, ?7, 'h265', 'pcma', 1920, 2160, 10.0, 'completed', ?8, ?4)",
                params![cam_id, vol_id, rel_path, base_ms, base_ms + total_dur_ms, total_dur_ms, fsize, gop_blob],
            )?;
            Ok(())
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
    let admin_tok = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(login_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    let play_uri = format!(
        "/api/v1/recordings/{cam_id}/play.mp4?from={}&to={}&mse=1",
        base_ms,
        base_ms + total_dur_ms + 1_000
    );
    let play_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&play_uri)
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(play_resp.status(), StatusCode::OK);
    assert_eq!(
        play_resp.headers().get("X-SWatch-Audio-Codec").unwrap(),
        "flac"
    );
    let play_bytes = axum::body::to_bytes(play_resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let (pv, pa, pvm, pam) = sum_mp4_trun_durations(&play_bytes);
    assert_eq!((pvm, pam), (2, 2));
    let pv_s = pv as f64 / 90_000.0;
    let pa_s = pa as f64 / 16_000.0;
    assert!(
        (pv_s - pa_s).abs() * 1000.0 <= 40.0,
        "Playback LIVE_SEG 186 drift too high: v={pv_s:.3}s a={pa_s:.3}s"
    );

    let exp_uri = format!(
        "/api/v1/recordings/{cam_id}/export.mp4?from={}&to={}",
        base_ms,
        base_ms + total_dur_ms + 1_000
    );
    let exp_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&exp_uri)
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(exp_resp.status(), StatusCode::OK);
    assert_eq!(
        exp_resp.headers().get("X-SWatch-Audio-Codec").unwrap(),
        "pcma"
    );
    let exp_bytes = axum::body::to_bytes(exp_resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let (ev, ea, evm, eam) = sum_mp4_trun_durations(&exp_bytes);
    assert_eq!((evm, eam), (2, 2));
    let ev_s = ev as f64 / 90_000.0;
    let ea_s = ea as f64 / 16_000.0;
    assert!(
        (ev_s - ea_s).abs() * 1000.0 <= 40.0,
        "Export LIVE_SEG 186 drift too high: v={ev_s:.3}s a={ea_s:.3}s"
    );

    let tail_start = exp_bytes.len() - 4096;
    let tail_end = exp_bytes.len() - 1;
    let rng_resp = app
        .oneshot(
            Request::builder()
                .uri(&exp_uri)
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("range", format!("bytes={tail_start}-{tail_end}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rng_resp.status(), StatusCode::PARTIAL_CONTENT);
    let rng_bytes = axum::body::to_bytes(rng_resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    assert_eq!(rng_bytes.as_ref(), &exp_bytes[tail_start..=tail_end]);
}

#[tokio::test]
async fn public_share_max_views_allows_final_viewer_range_continuation() {
    use swatch::modules::storage::micro_fmp4_writer::{
        Fmp4Sample, build_fmp4_fragment, build_fmp4_init_segment,
    };

    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let hw = HardwareProfile::detect();
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let admin_pwd = boot.initial_admin_password.clone().unwrap();
    let state = AppState::from_bootstrap(dir.path().to_path_buf(), pool, writer, boot, hw).unwrap();

    let (vol_id, mount_path): (i64, String) = state
        .pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, mount_path FROM storage_volumes WHERE is_default = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let cam_id = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                 VALUES('cam-share-maxv', 'Cam Share MaxViews', '192.168.1.187', 'rtsp://192.168.1.187/1', ?1, 1000)",
                params![vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let codec = make_h265_pcma_codec();
    let init = build_fmp4_init_segment(&codec);
    let v_samples = vec![Fmp4Sample {
        data: Bytes::from(vec![0xAA; 16_384]),
        duration_ticks: 90_000,
        is_keyframe: true,
    }];
    let a_samples = vec![Fmp4Sample {
        data: Bytes::from(vec![0x55; 8_000]),
        duration_ticks: 8_000,
        is_keyframe: true,
    }];
    let moof = build_fmp4_fragment(1, 0, &v_samples, true, 0, &a_samples);

    let rel_path = "cam-share-maxv/2026-11-30/seg1.mp4";
    let abs_path = std::path::PathBuf::from(&mount_path).join(rel_path);
    std::fs::create_dir_all(abs_path.parent().unwrap()).unwrap();
    let mut file_bytes = Vec::with_capacity(init.len() + moof.len());
    file_bytes.extend_from_slice(&init);
    let off = file_bytes.len() as u64;
    file_bytes.extend_from_slice(&moof);
    std::fs::write(&abs_path, &file_bytes).unwrap();

    let mut gop_blob = Vec::new();
    gop_blob.extend_from_slice(&off.to_le_bytes());
    gop_blob.extend_from_slice(&(moof.len() as u32).to_le_bytes());
    gop_blob.extend_from_slice(&1_000u16.to_le_bytes());
    gop_blob.extend_from_slice(&1u16.to_le_bytes());

    let base_ms = 1_796_030_000_000i64;
    let fsize = file_bytes.len() as i64;
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO recording_segments(camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, duration_ms, size_bytes, video_codec, audio_codec, width, height, fps, status, gop_index_blob, created_at) \
                 VALUES(?1, ?2, 'main', ?3, ?4, ?5, 1000, ?6, 'h265', 'pcma', 1920, 1080, 10.0, 'completed', ?7, ?4)",
                params![cam_id, vol_id, rel_path, base_ms, base_ms + 1_000, fsize, gop_blob],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let app = build_router(state);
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

    let create_share = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/share")
                .header("authorization", format!("Bearer {admin_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "camera_id": cam_id,
                        "start_time_ms": base_ms,
                        "end_time_ms": base_ms + 2_000,
                        "expires_in_secs": 3600,
                        "max_views": 1
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_share.status(), StatusCode::OK);
    let share_tok = serde_json::from_slice::<serde_json::Value>(
        &axum::body::to_bytes(create_share.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let spoof = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/public/share/{share_tok}/video.mp4?mse=1"))
                .header("range", "bytes=4096-8191")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(spoof.status(), StatusCode::FORBIDDEN);

    let info1 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/public/share/{share_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(info1.status(), StatusCode::OK);

    let r0 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/public/share/{share_tok}/video.mp4?mse=1"))
                .header("range", "bytes=0-4095")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r0.status(), StatusCode::PARTIAL_CONTENT);

    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/public/share/{share_tok}/video.mp4?mse=1"))
                .header("range", "bytes=4096-8191")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::PARTIAL_CONTENT);

    let info2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/public/share/{share_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(info2.status(), StatusCode::FORBIDDEN);

    let r2 = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/public/share/{share_tok}/video.mp4?mse=1"))
                .header("range", "bytes=0-4095")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn splice_stops_cleanly_at_stsd_change_and_sets_actual_end_ms() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let admin_pwd = boot.initial_admin_password.clone().unwrap();
    let db_uuid = boot.db_uuid.clone();

    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool.clone(),
        writer.clone(),
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();

    let (vol_id, vol_uuid, mount_path): (i64, String, String) = pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let cam_uuid = "pb-stsd-boundary";
    let cam_id = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES(?1, 'Boundary Cam', '10.20.30.1', 'rtsp://10.20.30.1/stream1', ?2, 0, 1000)",
                params![cam_uuid, vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let mut fmp4 = MicroFmp4Writer::new(
        pool.clone(),
        writer.clone(),
        EventBus::new(16),
        db_uuid,
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: cam_uuid.to_string(),
            stream_type: "main".into(),
            record_mode: "always".into(),
            record_schedule_json: "{}".into(),
            rotate_secs: 60,
            rotate_offset_sec: 0,
        },
        WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: vol_uuid,
            mount_path: mount_path.into(),
            min_free_percent: 0.0,
            reserved_free_bytes: 0,
        },
    );

    let base_ms = 1_796_100_000_000i64;
    let h264_1080_pcma = Arc::new(StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 1920,
        height: 1080,
        fps: 15,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"h264-1080-pcma".to_vec(),
        audio_codec: Some(AudioCodecType::Pcma),
        audio_sample_rate: 8000,
        audio_channels: 1,
        audio_sample_entry: None,
    });
    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(vec![0xAA; 2048]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 90_000,
        wall_clock_ms: base_ms,
        is_keyframe: true,
        codec_info: Some(h264_1080_pcma.clone()),
        session_epoch: 1,
        rtp_loss: 0,
    })
    .unwrap();
    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Audio,
        data: Bytes::from(vec![0x55; 8000]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 8000,
        wall_clock_ms: base_ms + 40,
        is_keyframe: true,
        codec_info: Some(h264_1080_pcma),
        session_epoch: 1,
        rtp_loss: 0,
    })
    .unwrap();
    fmp4.flush_and_close().unwrap();

    let h264_1080_video_only = Arc::new(StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 1920,
        height: 1080,
        fps: 15,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"h264-1080-noaudio".to_vec(),
        audio_codec: None,
        audio_sample_rate: 0,
        audio_channels: 0,
        audio_sample_entry: None,
    });
    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(vec![0xBB; 2048]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 90_000,
        wall_clock_ms: base_ms + 2_000,
        is_keyframe: true,
        codec_info: Some(h264_1080_video_only),
        session_epoch: 2,
        rtp_loss: 0,
    })
    .unwrap();
    fmp4.flush_and_close().unwrap();

    let h264_720_pcma = Arc::new(StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 1280,
        height: 720,
        fps: 15,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"h264-720-pcma".to_vec(),
        audio_codec: Some(AudioCodecType::Pcma),
        audio_sample_rate: 8000,
        audio_channels: 1,
        audio_sample_entry: None,
    });
    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(vec![0xCC; 2048]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 90_000,
        wall_clock_ms: base_ms + 4_000,
        is_keyframe: true,
        codec_info: Some(h264_720_pcma.clone()),
        session_epoch: 3,
        rtp_loss: 0,
    })
    .unwrap();
    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Audio,
        data: Bytes::from(vec![0x55; 8000]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 8000,
        wall_clock_ms: base_ms + 4_040,
        is_keyframe: true,
        codec_info: Some(h264_720_pcma),
        session_epoch: 3,
        rtp_loss: 0,
    })
    .unwrap();
    fmp4.flush_and_close().unwrap();

    let app = build_router(state);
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

    let play_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/play.mp4?from={}&to={}&mse=1",
                    base_ms,
                    base_ms + 10_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(play_resp.status(), StatusCode::OK);
    assert_eq!(
        play_resp.headers().get("X-SWatch-Audio-Codec").unwrap(),
        "flac"
    );
    let actual_end_ms: i64 = play_resp
        .headers()
        .get("X-SWatch-Actual-End-Ms")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        actual_end_ms < base_ms + 4_000,
        "splice must stop before incompatible 720p stsd segment, got actual_end_ms={actual_end_ms}"
    );
    let body = axum::body::to_bytes(play_resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let moof_count = body.windows(4).filter(|w| *w == b"moof").count();
    assert_eq!(moof_count, 2);

    let play_after_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/play.mp4?from={}&to={}&mse=1",
                    base_ms + 4_000,
                    base_ms + 10_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(play_after_resp.status(), StatusCode::OK);
    let body_after = axum::body::to_bytes(play_after_resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(body_after.windows(4).filter(|w| *w == b"moof").count(), 1);

    let export_resp = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/export.mp4?from={}&to={}&format=mp4",
                    base_ms,
                    base_ms + 10_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(export_resp.status(), StatusCode::OK);
    let export_bytes = axum::body::to_bytes(export_resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    assert!(export_bytes.windows(4).any(|w| w == b"ftyp"));
    assert!(export_bytes.windows(4).any(|w| w == b"moov"));
    assert!(export_bytes.windows(4).any(|w| w == b"mdat"));
    assert!(!export_bytes.windows(4).any(|w| w == b"moof"));
}

#[tokio::test]
async fn timeline_filters_missing_disk_files_and_falls_back_to_alternate_stream() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let admin_pwd = boot.initial_admin_password.clone().unwrap();
    let db_uuid = boot.db_uuid.clone();

    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool.clone(),
        writer.clone(),
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();

    let (vol_id, vol_uuid, mount_path): (i64, String, String) = pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let cam_uuid = "pb-phantom-fallback";
    let cam_id = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES(?1, 'Fallback Cam', '10.20.30.2', 'rtsp://10.20.30.2/onvif1', ?2, 0, 1000)",
                params![cam_uuid, vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let base_ms = 1_796_200_000_000i64;
    let empty_rel = format!("{cam_uuid}/2026-12-01/empty.mp4");
    let empty_abs = std::path::Path::new(&mount_path).join(&empty_rel);
    std::fs::create_dir_all(empty_abs.parent().unwrap()).unwrap();
    std::fs::write(&empty_abs, b"").unwrap();

    let missing_rel = format!("{cam_uuid}/2026-12-01/missing.mp4");
    writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO recording_segments(camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, duration_ms, size_bytes, video_codec, audio_codec, width, height, fps, status, gop_index_blob, created_at) \
                 VALUES(?1, ?2, 'main', ?3, ?4, ?5, 5000, 99999, 'h265', 'pcma', 1920, 2160, 15.0, 'completed', X'', ?4)",
                params![cam_id, vol_id, missing_rel, base_ms, base_ms + 5_000],
            )?;
            conn.execute(
                "INSERT INTO recording_segments(camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, duration_ms, size_bytes, video_codec, audio_codec, width, height, fps, status, gop_index_blob, created_at) \
                 VALUES(?1, ?2, 'main', ?3, ?4, ?5, 5000, 1000, 'h265', 'pcma', 1920, 2160, 15.0, 'completed', X'', ?4)",
                params![cam_id, vol_id, empty_rel, base_ms + 6_000, base_ms + 11_000],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let mut sub_writer = MicroFmp4Writer::new(
        pool.clone(),
        writer.clone(),
        EventBus::new(16),
        db_uuid,
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: cam_uuid.to_string(),
            stream_type: "sub".into(),
            record_mode: "always".into(),
            record_schedule_json: "{}".into(),
            rotate_secs: 60,
            rotate_offset_sec: 0,
        },
        WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: vol_uuid,
            mount_path: mount_path.into(),
            min_free_percent: 0.0,
            reserved_free_bytes: 0,
        },
    );
    let sub_codec = Arc::new(StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 1280,
        height: 720,
        fps: 15,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"sub-h264-720".to_vec(),
        audio_codec: Some(AudioCodecType::Pcma),
        audio_sample_rate: 8000,
        audio_channels: 1,
        audio_sample_entry: None,
    });
    sub_writer
        .write_packet(&MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from(vec![0xDD; 2048]),
            pts_90k: 0,
            dts_90k: 0,
            duration_90k: 90_000,
            wall_clock_ms: base_ms + 2_000,
            is_keyframe: true,
            codec_info: Some(sub_codec.clone()),
            session_epoch: 1,
            rtp_loss: 0,
        })
        .unwrap();
    sub_writer
        .write_packet(&MediaPacket {
            track: PacketTrack::Audio,
            data: Bytes::from(vec![0x55; 8000]),
            pts_90k: 0,
            dts_90k: 0,
            duration_90k: 8000,
            wall_clock_ms: base_ms + 2_040,
            is_keyframe: true,
            codec_info: Some(sub_codec),
            session_epoch: 1,
            rtp_loss: 0,
        })
        .unwrap();
    sub_writer.flush_and_close().unwrap();

    let app = build_router(state);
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

    let tl_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/timeline?from={}&to={}&stream=main",
                    base_ms - 5_000,
                    base_ms + 30_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tl_resp.status(), StatusCode::OK);
    let tl_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(tl_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(tl_json["stream"].as_str(), Some("sub"));
    assert_eq!(tl_json["bands"].as_array().unwrap().len(), 1);
    assert_eq!(tl_json["segments"].as_array().unwrap().len(), 1);
    assert_eq!(tl_json["segments"][0]["width"].as_i64(), Some(1280));
    assert_eq!(tl_json["segments"][0]["height"].as_i64(), Some(720));

    let play_resp = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/recordings/{cam_id}/play.mp4?from={}&to={}&stream=main&mse=1",
                    base_ms,
                    base_ms + 20_000
                ))
                .header("authorization", format!("Bearer {admin_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(play_resp.status(), StatusCode::OK);
}
