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

        while let Some(item_res) = demuxed.next().await {
            let item = item_res
                .map_err(|e| AppError::BadGateway(format!("Lỗi đọc khung MJPEG snapshot: {e}")))?;
            if let CodecItem::VideoFrame(vf) = item {
                let data = vf.into_data();
                if data.len() > MAX_SNAPSHOT_BYTES {
                    return Err(AppError::BadGateway(
                        "Khung ảnh MJPEG vượt quá giới hạn dung lượng".into(),
                    ));
                }
                if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
                    drop(demuxed);
                    let _ =
                        tokio::time::timeout(Duration::from_millis(500), group.await_teardown())
                            .await;
                    return Ok(Bytes::from(data));
                }
            }
        }
        Err(AppError::BadGateway(
            "Không nhận được khung ảnh JPEG nào từ luồng MJPEG".into(),
        ))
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
    use super::validate_and_resolve_snapshot_url;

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
}
