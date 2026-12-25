use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use portable_atomic::Ordering;
use retina::client::{
    Credentials, PlayOptions, Session, SessionGroup, SessionOptions, SetupOptions,
    TcpTransportOptions, TeardownPolicy, Transport,
};
use retina::codec::{CodecItem, FrameFormat};
use rusqlite::{OptionalExtension, params};
use tokio::sync::Mutex;
use url::Url;

use crate::app_state::AppState;
use crate::modules::ingest::sub_stream_coord::{SUB_UNAVAILABLE_COOLDOWN_MS, SubRtspActiveGuard};
use crate::modules::zones::privacy_mask_renderer::apply_privacy_masks_to_jpeg;
use crate::modules::zones::zone_service::get_cached_camera_zones;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::decrypt_secret;
use crate::utils::http_client::http_get_bytes_with_auth;
use crate::utils::polygon_math::NormPoint;
use crate::utils::ssrf_guard::{
    format_url_host, resolve_and_validate_probe_host, validate_probe_url,
};
use crate::utils::time_formatter::unix_now_ms;

const SNAPSHOT_TTL_MS: i64 = 2_000;
const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
/// TP-Link/Tapo MJPEG (`stream8`) occasionally emits a first frame that is
/// uniformly grey (sensor not yet exposed) or colour-shifted (partially
/// corrupt). Never trust the first frame blindly: inspect up to this many
/// frames and keep the first one that passes decode + quality checks.
const MAX_SNAPSHOT_FRAMES: usize = 5;
/// Luminance standard-deviation floor. A uniform grey/black/white frame
/// scores ~0-2; a real scene (even a dim IR night shot) is well above this.
const MIN_LUMA_STDDEV: f64 = 8.0;
/// Mean channel imbalance ceiling. The observed corrupt frames shift
/// cyan/green hard ((G+B)/2 - R ~= +35) while normal colour and IR-grey
/// scenes stay far below this.
const MAX_CHANNEL_CAST: f64 = 32.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FrameQuality {
    pub score: f64,
    pub acceptable: bool,
    pub luma_mean: f64,
    pub luma_stddev: f64,
    pub channel_cast: f64,
}

/// Pure pixel statistics over an RGB buffer (sampled, ~4k pixels max so a
/// 1 CPU / 1 GB box pays microseconds). Separated from JPEG decoding so the
/// frame-selection logic is unit-testable without a camera.
pub(crate) fn analyze_rgb_frame(rgb: &[u8], width: usize, height: usize) -> Option<FrameQuality> {
    let pixels = width.checked_mul(height)?;
    if pixels == 0 || rgb.len() < pixels * 3 {
        return None;
    }
    let step = (pixels / 4096).max(1);
    let (mut n, mut sum, mut sum_sq) = (0f64, 0f64, 0f64);
    let (mut sr, mut sg, mut sb) = (0f64, 0f64, 0f64);
    let mut i = 0usize;
    while i < pixels {
        let (r, g, b) = (
            rgb[i * 3] as f64,
            rgb[i * 3 + 1] as f64,
            rgb[i * 3 + 2] as f64,
        );
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;
        n += 1.0;
        sum += luma;
        sum_sq += luma * luma;
        sr += r;
        sg += g;
        sb += b;
        i += step;
    }
    if n == 0.0 {
        return None;
    }
    let mean = sum / n;
    let variance = (sum_sq / n - mean * mean).max(0.0);
    let stddev = variance.sqrt();
    let cast = ((sg + sb) / (2.0 * n) - sr / n)
        .abs()
        .max((sr / n - sg / n).abs())
        .max((sr / n - sb / n).abs());
    // Uniform grey (stddev ~0), blown-out / pitch-black, and hard colour
    // casts are rejected; everything else is a usable snapshot.
    let acceptable =
        stddev >= MIN_LUMA_STDDEV && (3.0..=252.0).contains(&mean) && cast <= MAX_CHANNEL_CAST;
    Some(FrameQuality {
        score: stddev - cast * 0.5,
        acceptable,
        luma_mean: mean,
        luma_stddev: stddev,
        channel_cast: cast,
    })
}

/// Decode a JPEG and grade it. `None` = undecodable / not really a JPEG.
pub(crate) fn grade_jpeg_frame(bytes: &[u8]) -> Option<FrameQuality> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut decoder = zune_jpeg::JpegDecoder::new(bytes);
    decoder.decode_headers().ok()?;
    let (width, height) = decoder.dimensions()?;
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return None;
    }
    let pixels = decoder.decode().ok()?;
    let count = width * height;
    let rgb: Vec<u8> = if pixels.len() >= count * 3 && pixels.len() < count * 4 {
        pixels[..count * 3].to_vec()
    } else if pixels.len() >= count * 4 {
        let mut out = Vec::with_capacity(count * 3);
        for chunk in pixels[..count * 4].as_chunks::<4>().0 {
            out.extend_from_slice(&chunk[..3]);
        }
        out
    } else if pixels.len() >= count {
        let mut out = Vec::with_capacity(count * 3);
        for &g in &pixels[..count] {
            out.extend_from_slice(&[g, g, g]);
        }
        out
    } else {
        return None;
    };
    analyze_rgb_frame(&rgb, width, height)
}

/// Final quality gate for alert images. Returns the JPEG only when it
/// decodes and passes the same scene checks used for MJPEG frame
/// selection; uniform grey/black/white, hard colour-cast and undecodable
/// bytes return `None` so callers fall back to a text-only alert instead
/// of sending a broken photo. Decode runs off the async runtime.
pub async fn validated_alert_jpeg(bytes: Bytes) -> Option<Bytes> {
    if bytes.is_empty() || bytes.len() > MAX_SNAPSHOT_BYTES {
        return None;
    }
    let probe = bytes.clone();
    let quality = tokio::task::spawn_blocking(move || grade_jpeg_frame(&probe))
        .await
        .ok()??;
    quality.acceptable.then_some(bytes)
}

/// Fetch a fresh snapshot and apply the alert quality gate. A flawed
/// best-effort frame from the MJPEG selector is still rejected here:
/// alerts must never carry a grey or colour-shifted photo.
pub async fn fetch_validated_camera_snapshot(state: &AppState, camera_id: i64) -> Option<Bytes> {
    let bytes = fetch_camera_snapshot(state, camera_id).await.ok()?;
    validated_alert_jpeg(bytes).await
}

/// Pick the first acceptable frame; if none is acceptable, fall back to the
/// best-scoring decodable frame (a flawed photo beats no photo for an alert,
/// but a uniform grey frame must never win over a real scene). `None` only
/// when nothing decoded at all.
pub(crate) fn choose_best_frame_index(qualities: &[Option<FrameQuality>]) -> Option<usize> {
    if let Some(idx) = qualities
        .iter()
        .position(|q| q.map(|q| q.acceptable).unwrap_or(false))
    {
        return Some(idx);
    }
    qualities
        .iter()
        .enumerate()
        .filter_map(|(i, q)| q.map(|q| (i, q.score)))
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(i, _)| i)
}

async fn fetch_rtsp_mjpeg_snapshot(
    url: &Url,
    username: &str,
    password: &str,
    timeout: Duration,
) -> Result<Bytes, AppError> {
    let creds = if username.is_empty() {
        None
    } else {
        Some(Credentials {
            username: username.to_string(),
            password: password.to_string(),
        })
    };
    let group = Arc::new(SessionGroup::default());
    let fut = async {
        let opts = SessionOptions::default()
            .creds(creds)
            .session_group(group.clone())
            .user_agent("SWatch-NVR/1.0".to_string())
            .teardown(TeardownPolicy::Auto);
        let mut session = Session::describe(url.clone(), opts).await.map_err(|e| {
            AppError::BadGateway(format!("Không mở được luồng MJPEG snapshot: {e}"))
        })?;

        let jpeg_idx = session
            .streams()
            .iter()
            .position(|s| {
                matches!(s.media(), "video" | "image")
                    && s.encoding_name().eq_ignore_ascii_case("jpeg")
            })
            .ok_or_else(|| {
                AppError::NotFound("Luồng RTSP không chứa khung hình JPEG/MJPEG".into())
            })?;

        session
            .setup(
                jpeg_idx,
                SetupOptions::default()
                    .transport(Transport::Tcp(TcpTransportOptions::default()))
                    .frame_format(FrameFormat::SIMPLE),
            )
            .await
            .map_err(|e| AppError::BadGateway(format!("Lỗi SETUP luồng MJPEG snapshot: {e}")))?;

        let mut demuxed = session
            .play(PlayOptions::default())
            .await
            .map_err(|e| AppError::BadGateway(format!("Lỗi PLAY luồng MJPEG snapshot: {e}")))?
            .demuxed()
            .map_err(|e| AppError::BadGateway(format!("Lỗi demux luồng MJPEG snapshot: {e}")))?;

        // Inspect up to MAX_SNAPSHOT_FRAMES frames: the first MJPEG frame
        // from some cameras is uniformly grey or colour-shifted even though
        // the stream itself is healthy. Return the first frame that decodes
        // and passes quality checks; otherwise the best frame seen.
        let mut candidates: Vec<Bytes> = Vec::new();
        let mut qualities: Vec<Option<FrameQuality>> = Vec::new();
        while candidates.len() < MAX_SNAPSHOT_FRAMES {
            let Some(item_res) = demuxed.next().await else {
                break;
            };
            let item = item_res
                .map_err(|e| AppError::BadGateway(format!("Lỗi đọc khung MJPEG snapshot: {e}")))?;
            if let CodecItem::VideoFrame(vf) = item {
                let data = vf.into_data();
                if data.len() > MAX_SNAPSHOT_BYTES {
                    continue;
                }
                if data.len() < 2 || data[0] != 0xFF || data[1] != 0xD8 {
                    continue;
                }
                let bytes = Bytes::from(data);
                // JPEG decode is CPU work; keep it off the async runtime.
                let graded = {
                    let probe = bytes.clone();
                    tokio::task::spawn_blocking(move || grade_jpeg_frame(&probe))
                        .await
                        .unwrap_or(None)
                };
                let acceptable = graded.map(|q| q.acceptable).unwrap_or(false);
                candidates.push(bytes);
                qualities.push(graded);
                if acceptable {
                    break;
                }
            }
        }
        drop(demuxed);
        let _ = tokio::time::timeout(Duration::from_millis(500), group.await_teardown()).await;
        match choose_best_frame_index(&qualities) {
            Some(idx) => Ok(candidates.swap_remove(idx)),
            None => Err(AppError::BadGateway(
                "Không nhận được khung ảnh JPEG hợp lệ nào từ luồng MJPEG".into(),
            )),
        }
    };

    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| AppError::BadGateway("Hết thời gian chờ khung ảnh MJPEG snapshot".into()))?
}

pub async fn validate_and_resolve_snapshot_url(raw_url: &str) -> Result<Url, AppError> {
    let url = validate_probe_url(raw_url)?;
    if let Some(host) = url.host_str() {
        resolve_and_validate_probe_host(host).await?;
    }
    Ok(url)
}

/// Fetches a raw JPEG snapshot from the camera's HTTP `snapshot_url` or RTSP MJPEG fallback profile
/// (without privacy masks).
pub async fn fetch_raw_camera_snapshot(
    state: &AppState,
    camera_id: i64,
) -> Result<Bytes, AppError> {
    let row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT snapshot_url, brand, ip_address, rtsp_port, username, password_enc FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()
        .map_err(AppError::from)
    })?;

    let Some((snap_url_opt, brand, ip_address, rtsp_port, username, password_enc)) = row else {
        return Err(AppError::NotFound(format!("Camera #{camera_id} not found")));
    };
    let password = decrypt_secret(&state.master_enc_key, &password_enc)?;

    let effective_url_raw = match snap_url_opt.filter(|s| !s.trim().is_empty()) {
        Some(raw) => raw,
        None => {
            let brand_low = brand.to_ascii_lowercase();
            if brand_low.contains("tp-link") || brand_low.contains("tapo") {
                let port = rtsp_port.clamp(1, 65535);
                let url_host = format_url_host(&ip_address);
                format!("rtsp://{url_host}:{port}/stream8")
            } else {
                return Err(AppError::NotFound(
                    "Camera không hỗ trợ chụp ảnh tĩnh trực tiếp (thiếu ONVIF Snapshot / luồng MJPEG)"
                        .into(),
                ));
            }
        }
    };

    let url = validate_and_resolve_snapshot_url(&effective_url_raw).await?;
    let bytes = match url.scheme() {
        "http" | "https" => {
            http_get_bytes_with_auth(
                &url,
                &username,
                &password,
                Duration::from_secs(4),
                MAX_SNAPSHOT_BYTES,
            )
            .await?
        }
        "rtsp" | "rtsps" => {
            let coord = state.sub_coord(camera_id);
            if coord.sub_unavailable_until_ms.load(Ordering::Relaxed) > unix_now_ms() {
                return Err(AppError::Conflict(
                    "Camera đơn phiên đang tạm khóa phiên RTSP phụ để bảo vệ âm thanh luồng chính"
                        .into(),
                ));
            }
            let _sub_guard = SubRtspActiveGuard::acquire(coord.clone());
            match fetch_rtsp_mjpeg_snapshot(&url, &username, &password, Duration::from_secs(4))
                .await
            {
                Ok(jpg) => jpg,
                Err(err) => {
                    if coord.primary_online.load(Ordering::Relaxed) {
                        coord.sub_unavailable_until_ms.store(
                            unix_now_ms() + SUB_UNAVAILABLE_COOLDOWN_MS,
                            Ordering::Relaxed,
                        );
                    }
                    return Err(err);
                }
            }
        }
        _ => {
            return Err(AppError::NotFound(
                "Camera không hỗ trợ chụp ảnh tĩnh trực tiếp (thiếu ONVIF Snapshot / luồng MJPEG)"
                    .into(),
            ));
        }
    };

    if bytes.is_empty() {
        return Err(AppError::BadGateway(
            "Camera trả về ảnh snapshot rỗng".into(),
        ));
    }
    Ok(bytes)
}

/// Fetches a fresh or cached (`<= 2s` TTL) JPEG snapshot from the camera's `snapshot_url`,
/// serializing concurrent requests per camera (single-flight) and redacting enabled `privacy_mask` zones.
pub async fn fetch_camera_snapshot(state: &AppState, camera_id: i64) -> Result<Bytes, AppError> {
    let now_ms = unix_now_ms();
    {
        let cache = state.snapshot_cache.lock().await;
        if let Some((cached_at, data)) = cache.get(&camera_id)
            && now_ms - *cached_at < SNAPSHOT_TTL_MS
        {
            return Ok(data.clone());
        }
    }

    let cam_lock = {
        let mut locks = state.snapshot_locks.lock().await;
        if locks.len() > 64 {
            locks.retain(|_, v| Arc::strong_count(v) > 1);
        }
        Arc::clone(
            locks
                .entry(camera_id)
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    };
    let _guard = cam_lock.lock().await;

    // Re-check cache after winning the per-camera single-flight lock.
    let now_ms = unix_now_ms();
    {
        let cache = state.snapshot_cache.lock().await;
        if let Some((cached_at, data)) = cache.get(&camera_id)
            && now_ms - *cached_at < SNAPSHOT_TTL_MS
        {
            return Ok(data.clone());
        }
    }

    let raw_bytes = fetch_raw_camera_snapshot(state, camera_id).await?;

    let privacy_masks: Vec<Vec<NormPoint>> = get_cached_camera_zones(state, camera_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|z| z.enabled && z.zone_type == "privacy_mask")
        .map(|z| z.polygon_norm)
        .collect();

    let bytes = if privacy_masks.is_empty() {
        raw_bytes
    } else {
        tokio::task::spawn_blocking(move || apply_privacy_masks_to_jpeg(&raw_bytes, &privacy_masks))
            .await
            .map_err(|e| AppError::Internal(format!("Lỗi tác vụ đóng dấu vùng riêng tư: {e}")))??
    };

    state
        .snapshot_cache
        .lock()
        .await
        .insert(camera_id, (unix_now_ms(), bytes.clone()));

    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::{
        Bytes, FrameQuality, analyze_rgb_frame, choose_best_frame_index, grade_jpeg_frame,
        validate_and_resolve_snapshot_url, validated_alert_jpeg,
    };

    #[tokio::test]
    async fn snapshot_url_validation_resolves_dns_and_blocks_ssrf_targets() {
        assert!(
            validate_and_resolve_snapshot_url("http://192.168.1.50/snap.jpg")
                .await
                .is_ok()
        );
        assert!(
            validate_and_resolve_snapshot_url("rtsp://10.20.30.1:554/stream8")
                .await
                .is_ok()
        );

        assert!(
            validate_and_resolve_snapshot_url("http://127.0.0.1/snap.jpg")
                .await
                .is_err()
        );
        assert!(
            validate_and_resolve_snapshot_url("http://169.254.169.254/latest/meta-data")
                .await
                .is_err()
        );
        assert!(
            validate_and_resolve_snapshot_url("http://8.8.8.8/snap.jpg")
                .await
                .is_err()
        );
        assert!(
            validate_and_resolve_snapshot_url("http://localhost/snap.jpg")
                .await
                .is_err()
        );
        // Must execute async DNS resolution and fail rather than accepting arbitrary hostnames syntactically
        assert!(
            validate_and_resolve_snapshot_url("http://nonexistent-ssrf-check.invalid/snap.jpg")
                .await
                .is_err()
        );
    }
    fn solid_rgb(width: usize, height: usize, rgb: [u8; 3]) -> Vec<u8> {
        rgb.iter()
            .copied()
            .cycle()
            .take(width * height * 3)
            .collect()
    }

    fn scene_rgb(width: usize, height: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            for x in 0..width {
                out.extend_from_slice(&[
                    ((x * 255) / width.max(1)) as u8,
                    ((y * 255) / height.max(1)) as u8,
                    128,
                ]);
            }
        }
        out
    }

    fn encode_jpeg(rgb: &[u8], width: u16, height: u16) -> Vec<u8> {
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 90)
            .encode(rgb, width, height, jpeg_encoder::ColorType::Rgb)
            .expect("encode test jpeg");
        out
    }

    #[test]
    fn uniform_grey_frame_is_rejected() {
        let q = analyze_rgb_frame(&solid_rgb(64, 64, [128, 128, 128]), 64, 64).unwrap();
        assert!(!q.acceptable, "grey frame must not pass: {q:?}");
        assert!(q.luma_stddev < 1.0);
    }

    #[test]
    fn black_and_white_frames_are_rejected() {
        for v in [0u8, 255] {
            let q = analyze_rgb_frame(&solid_rgb(32, 32, [v, v, v]), 32, 32).unwrap();
            assert!(!q.acceptable, "solid {v} must not pass");
        }
    }

    #[test]
    fn real_scene_frame_is_accepted() {
        let q = analyze_rgb_frame(&scene_rgb(128, 72), 128, 72).unwrap();
        assert!(q.acceptable, "scene must pass: {q:?}");
    }

    #[test]
    fn cyan_shifted_corrupt_frame_is_rejected() {
        // Observed corrupt stream8 frame: lower half hard cyan shift.
        let (w, h) = (128usize, 72usize);
        let mut rgb = scene_rgb(w, h);
        for y in h / 2..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                rgb[i] = 90;
                rgb[i + 1] = 210;
                rgb[i + 2] = 220;
            }
        }
        let q = analyze_rgb_frame(&rgb, w, h).unwrap();
        assert!(!q.acceptable, "cyan cast must not pass: {q:?}");
        assert!(q.channel_cast > 32.0);
    }

    #[test]
    fn grade_jpeg_roundtrip_and_garbage() {
        let grey = encode_jpeg(&solid_rgb(64, 64, [128, 128, 128]), 64, 64);
        assert!(!grade_jpeg_frame(&grey).unwrap().acceptable);
        let scene = encode_jpeg(&scene_rgb(128, 72), 128, 72);
        assert!(grade_jpeg_frame(&scene).unwrap().acceptable);
        assert!(grade_jpeg_frame(b"not a jpeg at all").is_none());
        assert!(grade_jpeg_frame(&[0xFF, 0xD8, 0x00, 0x01]).is_none());
        assert!(grade_jpeg_frame(&[]).is_none());
    }

    fn quality(score: f64, acceptable: bool) -> Option<FrameQuality> {
        Some(FrameQuality {
            score,
            acceptable,
            luma_mean: 100.0,
            luma_stddev: score.max(0.0),
            channel_cast: 0.0,
        })
    }

    #[test]
    fn choose_first_acceptable_frame() {
        let qs = [
            quality(0.0, false),
            quality(40.0, true),
            quality(60.0, true),
        ];
        assert_eq!(choose_best_frame_index(&qs), Some(1));
    }

    #[test]
    fn choose_best_scoring_when_none_acceptable() {
        let qs = [
            quality(0.0, false),
            None,
            quality(12.0, false),
            quality(5.0, false),
        ];
        assert_eq!(choose_best_frame_index(&qs), Some(2));
    }

    #[test]
    fn choose_none_when_nothing_decoded() {
        assert_eq!(choose_best_frame_index(&[None, None]), None);
        assert_eq!(choose_best_frame_index(&[]), None);
    }

    #[tokio::test]
    async fn alert_gate_accepts_scene_and_rejects_broken_frames() {
        let scene = encode_jpeg(&scene_rgb(128, 72), 128, 72);
        assert_eq!(
            validated_alert_jpeg(Bytes::from(scene.clone())).await,
            Some(Bytes::from(scene))
        );

        let grey = encode_jpeg(&solid_rgb(64, 64, [128, 128, 128]), 64, 64);
        assert!(validated_alert_jpeg(Bytes::from(grey)).await.is_none());

        let (w, h) = (128usize, 72usize);
        let mut cyan = scene_rgb(w, h);
        for y in h / 2..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                cyan[i] = 90;
                cyan[i + 1] = 210;
                cyan[i + 2] = 220;
            }
        }
        let cyan = encode_jpeg(&cyan, w as u16, h as u16);
        assert!(validated_alert_jpeg(Bytes::from(cyan)).await.is_none());
        assert!(
            validated_alert_jpeg(Bytes::from_static(b"not a jpeg"))
                .await
                .is_none()
        );
        assert!(validated_alert_jpeg(Bytes::new()).await.is_none());
    }
}
