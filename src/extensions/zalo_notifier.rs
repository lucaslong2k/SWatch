use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use http::Method;
use serde_json::{Value, json};

use bytes::Bytes;

use crate::modules::streaming::snapshot_service::validated_alert_jpeg;
use crate::utils::api_response::AppError;
use crate::utils::http_client::send_http_request;
use crate::utils::ssrf_guard::validate_outbound_service_url;

use super::notifier_trait::{DispatchAlertPayload, NotificationChannel};

const ZALO_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_ZALO_OA_URL: &str = "https://openapi.zalo.me/v3.0/oa/message/cs";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZaloMode {
    Bot,
    Oa,
    Bridge,
}

impl ZaloMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ZaloMode::Bot => "zalo_bot",
            ZaloMode::Oa => "zalo_oa",
            ZaloMode::Bridge => "zalo_bridge",
        }
    }
}

pub struct ZaloNotifier {
    mode: ZaloMode,
    cfg: Value,
    target_url: String,
}

impl ZaloNotifier {
    pub fn from_channel_and_config(channel_type: &str, cfg: &Value) -> Result<Self, AppError> {
        let mode_raw = cfg
            .get("zalo_mode")
            .and_then(|v| v.as_str())
            .unwrap_or(channel_type)
            .trim()
            .to_ascii_lowercase();

        let mode = match mode_raw.as_str() {
            "zalo_oa" => ZaloMode::Oa,
            "zalo_bridge" => ZaloMode::Bridge,
            _ => ZaloMode::Bot,
        };

        let raw_url = match mode {
            ZaloMode::Bot => cfg
                .get("webhook_url")
                .or_else(|| cfg.get("url"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim(),
            ZaloMode::Oa => cfg
                .get("api_url")
                .or_else(|| cfg.get("endpoint_url"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_ZALO_OA_URL),
            ZaloMode::Bridge => cfg
                .get("bridge_url")
                .or_else(|| cfg.get("webhook_url"))
                .or_else(|| cfg.get("url"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim(),
        };

        if raw_url.is_empty() {
            return Err(AppError::BadRequest(format!(
                "Kênh {} thiếu URL đích",
                mode.as_str()
            )));
        }
        let validated = validate_outbound_service_url(raw_url)?;

        match mode {
            ZaloMode::Oa => {
                let token = cfg
                    .get("access_token")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let recipient = cfg
                    .get("recipient_id")
                    .or_else(|| cfg.get("recipient_user_id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if token.is_empty() || recipient.is_empty() {
                    return Err(AppError::BadRequest(
                        "Kênh Zalo OA v3 yêu cầu đầy đủ access_token và recipient_id".into(),
                    ));
                }
            }
            ZaloMode::Bot | ZaloMode::Bridge => {}
        }

        Ok(Self {
            mode,
            cfg: cfg.clone(),
            target_url: validated.to_string(),
        })
    }

    pub async fn send_alert_with_snapshot(
        &self,
        alert: &DispatchAlertPayload,
        jpeg_bytes: Option<&[u8]>,
    ) -> Result<(), AppError> {
        // Final quality gate: a broken/grey photo degrades to text-only.
        let validated_photo = match jpeg_bytes.filter(|b| !b.is_empty()) {
            Some(bytes) => validated_alert_jpeg(Bytes::copy_from_slice(bytes)).await,
            None => None,
        };
        let jpeg_bytes = validated_photo.as_deref();
        let text = format!(
            "{}\n[{}]\n{}",
            alert.title, alert.camera_name, alert.message
        );
        let snap_b64 = jpeg_bytes.filter(|b| !b.is_empty()).map(|b| B64.encode(b));

        let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
        let body = match self.mode {
            ZaloMode::Bot => {
                if let Some(tok) = self
                    .cfg
                    .get("auth_token")
                    .or_else(|| self.cfg.get("bot_token"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    headers.push(("authorization".to_string(), format!("Bearer {tok}")));
                }
                json!({
                    "mode": "zalo_bot",
                    "chat_id": self.cfg.get("chat_id").and_then(|v| v.as_str()).unwrap_or(""),
                    "title": alert.title,
                    "text": text,
                    "camera_id": alert.camera_id,
                    "camera_name": alert.camera_name,
                    "timestamp_ms": alert.timestamp_ms,
                    "snapshot_base64": snap_b64,
                })
            }
            ZaloMode::Oa => {
                let token = self
                    .cfg
                    .get("access_token")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let recipient = self
                    .cfg
                    .get("recipient_id")
                    .or_else(|| self.cfg.get("recipient_user_id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                headers.push(("access_token".to_string(), token.to_string()));
                json!({
                    "recipient": { "user_id": recipient },
                    "message": { "text": text }
                })
            }
            ZaloMode::Bridge => {
                if let Some(tok) = self
                    .cfg
                    .get("bridge_token")
                    .or_else(|| self.cfg.get("auth_token"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    headers.push(("x-bridge-token".to_string(), tok.to_string()));
                    headers.push(("authorization".to_string(), format!("Bearer {tok}")));
                }
                json!({
                    "mode": "zalo_bridge",
                    "recipient_id": self.cfg.get("recipient_id").and_then(|v| v.as_str()).unwrap_or(""),
                    "title": alert.title,
                    "message": alert.message,
                    "text": text,
                    "camera_id": alert.camera_id,
                    "camera_name": alert.camera_name,
                    "timestamp_ms": alert.timestamp_ms,
                    "snapshot_base64": snap_b64,
                })
            }
        };

        let resp = send_http_request(
            Method::POST,
            &self.target_url,
            &headers,
            body.to_string().into_bytes(),
            ZALO_TIMEOUT,
        )
        .await?;

        if !resp.status.is_success() {
            return Err(AppError::BadGateway(format!(
                "{} thất bại [HTTP {}]: {}",
                self.mode.as_str(),
                resp.status.as_u16(),
                resp.body.trim().chars().take(200).collect::<String>()
            )));
        }

        if self.mode == ZaloMode::Oa
            && let Ok(parsed) = serde_json::from_str::<Value>(&resp.body)
            && let Some(err_code) = parsed.get("error").and_then(|v| v.as_i64())
            && err_code != 0
        {
            let msg = parsed
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Zalo OA error");
            return Err(AppError::BadGateway(format!(
                "Zalo OA trả về lỗi {err_code}: {msg}"
            )));
        }

        Ok(())
    }
}

#[async_trait]
impl NotificationChannel for ZaloNotifier {
    fn channel_type(&self) -> &str {
        self.mode.as_str()
    }

    async fn send_event_alert(&self, alert: &DispatchAlertPayload) -> Result<(), AppError> {
        let jpeg = match alert.snapshot_path.as_deref() {
            Some(p) if !p.is_empty() => tokio::fs::read(p).await.ok(),
            _ => None,
        };
        self.send_alert_with_snapshot(alert, jpeg.as_deref()).await
    }
}
