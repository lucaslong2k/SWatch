use std::time::Duration;

use rusqlite::OptionalExtension;
use url::Url;

use crate::db::sqlite_pool::SqlitePool;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{decrypt_secret, redact_url_credentials};
use crate::utils::http_client::send_http_request;

#[derive(Debug, Clone)]
pub struct Go2RtcSidecarConfig {
    pub endpoint_url: String,
    pub rtsp_port: u16,
    pub timeout_ms: u64,
}

pub fn load_enabled_go2rtc_config(
    pool: &SqlitePool,
    master_enc_key: &str,
) -> Result<Option<Go2RtcSidecarConfig>, AppError> {
    let row: Option<(String, String, i64)> = pool.read(|conn| {
        conn.query_row(
            "SELECT endpoint_url, config_enc_json, timeout_ms \
             FROM plugins \
             WHERE plugin_type = 'go2rtc_sidecar' AND enabled = 1 \
             ORDER BY id ASC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(AppError::from)
    })?;

    let Some((endpoint_url, config_enc_json, timeout_ms)) = row else {
        return Ok(None);
    };
    let mut cfg_json: serde_json::Value = serde_json::json!({});
    if !config_enc_json.trim().is_empty() && config_enc_json.trim() != "{}" {
        if let Ok(plain) = decrypt_secret(master_enc_key, &config_enc_json) {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&plain) {
                cfg_json = parsed;
            }
        } else if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&config_enc_json) {
            cfg_json = parsed;
        }
    }

    let endpoint = cfg_json
        .get("endpoint_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(endpoint_url.trim())
        .trim_end_matches('/')
        .to_string();
    if endpoint.is_empty() {
        return Ok(None);
    }

    let rtsp_port = cfg_json
        .get("rtsp_port")
        .and_then(|v| v.as_u64())
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(8554);

    Ok(Some(Go2RtcSidecarConfig {
        endpoint_url: endpoint,
        rtsp_port,
        timeout_ms: timeout_ms.clamp(500, 10_000) as u64,
    }))
}

pub fn is_go2rtc_whep_available(pool: &SqlitePool, master_enc_key: &str) -> bool {
    load_enabled_go2rtc_config(pool, master_enc_key)
        .ok()
        .flatten()
        .is_some()
}

pub fn go2rtc_stream_name(camera_id: i64) -> String {
    format!("swatch_cam_{camera_id}")
}

pub fn go2rtc_stream_name_for_kind(
    camera_id: i64,
    stream_kind: &str,
    record_stream: &str,
) -> String {
    if stream_kind == record_stream || !stream_kind.eq_ignore_ascii_case("sub") {
        go2rtc_stream_name(camera_id)
    } else {
        format!("swatch_cam_{camera_id}_sub")
    }
}

pub fn build_go2rtc_rtsp_url(
    cfg: &Go2RtcSidecarConfig,
    camera_id: i64,
) -> Result<String, AppError> {
    let parsed = Url::parse(&cfg.endpoint_url)
        .map_err(|e| AppError::BadRequest(format!("endpoint_url go2rtc không hợp lệ: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| AppError::BadRequest("go2rtc endpoint thiếu host".into()))?;
    let name = go2rtc_stream_name(camera_id);
    Ok(format!("rtsp://{host}:{}/{name}", cfg.rtsp_port))
}

fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for &b in raw.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{b:02X}"));
            }
        }
    }
    out
}

pub fn inject_rtsp_credentials(raw_url: &str, username: &str, password: &str) -> String {
    if username.is_empty() {
        return raw_url.to_string();
    }
    let Ok(mut parsed) = Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    if parsed.username().is_empty() {
        let _ = parsed.set_username(username);
        if !password.is_empty() {
            let _ = parsed.set_password(Some(password));
        }
    }
    parsed.to_string()
}

pub async fn register_camera_stream_named(
    cfg: &Go2RtcSidecarConfig,
    stream_name: &str,
    upstream_source_url: &str,
) -> Result<(), AppError> {
    let url = format!(
        "{}/api/streams?src={}&name={}",
        cfg.endpoint_url.trim_end_matches('/'),
        percent_encode_query(upstream_source_url),
        percent_encode_query(stream_name)
    );
    let resp = send_http_request(
        http::Method::PUT,
        &url,
        &[("Accept".to_string(), "application/json".to_string())],
        Vec::new(),
        Duration::from_millis(cfg.timeout_ms),
    )
    .await
    .map_err(|e| AppError::BadGateway(format!("Không thể đăng ký stream lên go2rtc: {e}")))?;

    if !resp.status.is_success() {
        return Err(AppError::BadGateway(format!(
            "go2rtc PUT /api/streams trả HTTP {}: {}",
            resp.status.as_u16(),
            resp.body.chars().take(180).collect::<String>()
        )));
    }
    Ok(())
}

pub async fn register_camera_stream(
    cfg: &Go2RtcSidecarConfig,
    camera_id: i64,
    upstream_source_url: &str,
) -> Result<String, AppError> {
    let stream_name = go2rtc_stream_name(camera_id);
    register_camera_stream_named(cfg, &stream_name, upstream_source_url).await?;
    build_go2rtc_rtsp_url(cfg, camera_id)
}

pub async fn proxy_go2rtc_whep_offer(
    cfg: &Go2RtcSidecarConfig,
    stream_name: &str,
    offer_sdp: &str,
) -> Result<(String, Option<String>), AppError> {
    let url = format!(
        "{}/api/webrtc?src={}",
        cfg.endpoint_url.trim_end_matches('/'),
        percent_encode_query(stream_name)
    );
    let resp = send_http_request(
        http::Method::POST,
        &url,
        &[
            ("Content-Type".to_string(), "application/sdp".to_string()),
            ("Accept".to_string(), "application/sdp".to_string()),
        ],
        offer_sdp.as_bytes().to_vec(),
        Duration::from_millis(cfg.timeout_ms),
    )
    .await
    .map_err(|e| AppError::BadGateway(format!("Chuyển tiếp WHEP tới go2rtc thất bại: {e}")))?;

    if !resp.status.is_success() || resp.body.trim().is_empty() {
        return Err(AppError::BadGateway(format!(
            "go2rtc WHEP trả HTTP {}: {}",
            resp.status.as_u16(),
            resp.body.chars().take(180).collect::<String>()
        )));
    }

    let upstream_delete_url = resp
        .headers
        .get(http::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|loc| {
            let base = Url::parse(&url).ok()?;
            let resolved = base.join(loc).ok()?;
            if resolved.host_str() == base.host_str()
                && resolved.port_or_known_default() == base.port_or_known_default()
            {
                Some(resolved.to_string())
            } else {
                None
            }
        });

    Ok((resp.body, upstream_delete_url))
}

pub async fn proxy_go2rtc_whep_delete(delete_url: &str, timeout_ms: u64) -> Result<(), AppError> {
    let resp = send_http_request(
        http::Method::DELETE,
        delete_url,
        &[],
        Vec::new(),
        Duration::from_millis(timeout_ms.clamp(500, 10_000)),
    )
    .await
    .map_err(|e| AppError::BadGateway(format!("Đóng phiên WHEP trên go2rtc thất bại: {e}")))?;

    if !resp.status.is_success() {
        tracing::debug!(
            "go2rtc WHEP DELETE {} trả HTTP {}",
            redact_url_credentials(delete_url),
            resp.status.as_u16()
        );
    }
    Ok(())
}

pub async fn resolve_or_register_go2rtc_stream(
    pool: &SqlitePool,
    master_enc_key: &str,
    camera_id: i64,
    raw_source_url: &str,
    username: &str,
    password: &str,
) -> Result<(String, bool), AppError> {
    let Some(cfg) = load_enabled_go2rtc_config(pool, master_enc_key)? else {
        return Ok((raw_source_url.to_string(), false));
    };
    let upstream = inject_rtsp_credentials(raw_source_url, username, password);
    let rtsp_url = register_camera_stream(&cfg, camera_id, &upstream).await?;
    Ok((rtsp_url, true))
}

pub async fn forward_backchannel_audio(
    pool: &SqlitePool,
    master_enc_key: &str,
    camera_id: i64,
    codec: &str,
    g711_bytes: &[u8],
) -> Result<(), AppError> {
    let Some(cfg) = load_enabled_go2rtc_config(pool, master_enc_key)? else {
        return Ok(());
    };
    let stream_name = go2rtc_stream_name(camera_id);
    let url = format!(
        "{}/api/streams?dst={}&codec={}",
        cfg.endpoint_url.trim_end_matches('/'),
        percent_encode_query(&stream_name),
        percent_encode_query(codec),
    );
    let resp = send_http_request(
        http::Method::POST,
        &url,
        &[(
            "Content-Type".to_string(),
            "application/octet-stream".to_string(),
        )],
        g711_bytes.to_vec(),
        Duration::from_millis(cfg.timeout_ms.min(2000)),
    )
    .await
    .map_err(|e| AppError::BadGateway(format!("Chuyển tiếp âm thanh go2rtc thất bại: {e}")))?;
    if !resp.status.is_success() {
        tracing::debug!(
            "go2rtc backchannel forward camera #{} HTTP {}",
            camera_id,
            resp.status.as_u16()
        );
    }
    Ok(())
}

pub async fn probe_go2rtc_health(endpoint_url: &str, timeout_ms: u64) -> Result<u64, String> {
    let base = endpoint_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("Thiếu endpoint_url của go2rtc sidecar".to_string());
    }
    let started = crate::utils::time_formatter::unix_now_ms();
    let probe_url = format!("{base}/api");
    let resp = send_http_request(
        http::Method::GET,
        &probe_url,
        &[("Accept".to_string(), "application/json".to_string())],
        Vec::new(),
        Duration::from_millis(timeout_ms.clamp(500, 10_000)),
    )
    .await
    .map_err(|e| format!("Kết nối go2rtc thất bại: {e}"))?;
    if !resp.status.is_success() {
        return Err(format!(
            "go2rtc /api trả mã lỗi HTTP {}",
            resp.status.as_u16()
        ));
    }
    Ok((crate::utils::time_formatter::unix_now_ms() - started).max(0) as u64)
}
