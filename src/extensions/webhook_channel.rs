use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use http::Method;
use serde_json::{Value, json};

use bytes::Bytes;

use crate::modules::streaming::snapshot_service::validated_alert_jpeg;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::hmac_sha256_hex;
use crate::utils::http_client::{build_multipart_form_body, send_http_request};
use crate::utils::ssrf_guard::validate_outbound_service_url;

use super::notifier_trait::{DispatchAlertPayload, NotificationChannel};

const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookKind {
    Discord,
    Webhook,
}

impl WebhookKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            WebhookKind::Discord => "discord",
            WebhookKind::Webhook => "webhook",
        }
    }
}

pub struct WebhookChannel {
    kind: WebhookKind,
    url: String,
    cfg: Value,
}

impl WebhookChannel {
    pub fn from_channel_and_config(channel_type: &str, cfg: &Value) -> Result<Self, AppError> {
        let kind = if channel_type.eq_ignore_ascii_case("discord") {
            WebhookKind::Discord
        } else {
            WebhookKind::Webhook
        };
        let raw_url = cfg
            .get("webhook_url")
            .or_else(|| cfg.get("url"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if raw_url.is_empty() {
            return Err(AppError::BadRequest(format!(
                "Kênh {} yêu cầu URL webhook hợp lệ",
                kind.as_str()
            )));
        }
        let validated = validate_outbound_service_url(raw_url)?;
        Ok(Self {
            kind,
            url: validated.to_string(),
            cfg: cfg.clone(),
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
        match self.kind {
            WebhookKind::Discord => self.send_discord(alert, jpeg_bytes).await,
            WebhookKind::Webhook => self.send_generic_webhook(alert, jpeg_bytes).await,
        }
    }

    async fn send_discord(
        &self,
        alert: &DispatchAlertPayload,
        jpeg_bytes: Option<&[u8]>,
    ) -> Result<(), AppError> {
        let username = self
            .cfg
            .get("username")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("SWatch NVR");

        let mut embed = json!({
            "title": alert.title,
            "description": alert.message,
            "color": 15_158_332,
            "footer": {
                "text": format!("SWatch • {}", alert.camera_name),
            }
        });

        let resp = if let Some(photo) = jpeg_bytes.filter(|b| !b.is_empty()) {
            embed["image"] = json!({ "url": "attachment://snapshot.jpg" });
            let payload_str = json!({
                "username": username,
                "embeds": [embed],
            })
            .to_string();
            let (ct, body) = build_multipart_form_body(
                &[("payload_json", &payload_str)],
                Some(("files[0]", "snapshot.jpg", "image/jpeg", photo)),
            );
            send_http_request(
                Method::POST,
                &self.url,
                &[("content-type".to_string(), ct)],
                body,
                WEBHOOK_TIMEOUT,
            )
            .await?
        } else {
            let payload = json!({
                "username": username,
                "embeds": [embed],
            })
            .to_string()
            .into_bytes();
            send_http_request(
                Method::POST,
                &self.url,
                &[("content-type".to_string(), "application/json".to_string())],
                payload,
                WEBHOOK_TIMEOUT,
            )
            .await?
        };

        if !resp.status.is_success() {
            return Err(AppError::BadGateway(format!(
                "Discord webhook thất bại [HTTP {}]: {}",
                resp.status.as_u16(),
                resp.body.trim().chars().take(200).collect::<String>()
            )));
        }
        Ok(())
    }

    async fn send_generic_webhook(
        &self,
        alert: &DispatchAlertPayload,
        jpeg_bytes: Option<&[u8]>,
    ) -> Result<(), AppError> {
        let snap_b64 = jpeg_bytes.filter(|b| !b.is_empty()).map(|b| B64.encode(b));
        let payload_bytes = json!({
            "event": "swatch.alert",
            "camera_id": alert.camera_id,
            "camera_name": alert.camera_name,
            "title": alert.title,
            "message": alert.message,
            "timestamp_ms": alert.timestamp_ms,
            "has_snapshot": snap_b64.is_some(),
            "snapshot_base64": snap_b64,
        })
        .to_string()
        .into_bytes();

        let mut headers = vec![("content-type".to_string(), "application/json".to_string())];

        if let Some(secret) = self
            .cfg
            .get("secret")
            .or_else(|| self.cfg.get("hmac_secret"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let sig = hmac_sha256_hex(secret.as_bytes(), &payload_bytes);
            headers.push(("X-SWatch-Signature".to_string(), format!("sha256={sig}")));
        }

        if let Some(custom) = self.cfg.get("custom_headers").and_then(|v| v.as_object()) {
            for (k, v) in custom {
                if let Some(val_str) = v.as_str() {
                    let clean_k = k.trim();
                    if !clean_k.is_empty() && !clean_k.eq_ignore_ascii_case("content-length") {
                        headers.push((clean_k.to_string(), val_str.to_string()));
                    }
                }
            }
        }

        let resp = send_http_request(
            Method::POST,
            &self.url,
            &headers,
            payload_bytes,
            WEBHOOK_TIMEOUT,
        )
        .await?;

        if !resp.status.is_success() {
            return Err(AppError::BadGateway(format!(
                "Webhook thất bại [HTTP {}]: {}",
                resp.status.as_u16(),
                resp.body.trim().chars().take(200).collect::<String>()
            )));
        }
        Ok(())
    }
}

#[async_trait]
impl NotificationChannel for WebhookChannel {
    fn channel_type(&self) -> &str {
        self.kind.as_str()
    }

    async fn send_event_alert(&self, alert: &DispatchAlertPayload) -> Result<(), AppError> {
        let jpeg = match alert.snapshot_path.as_deref() {
            Some(p) if !p.is_empty() => tokio::fs::read(p).await.ok(),
            _ => None,
        };
        self.send_alert_with_snapshot(alert, jpeg.as_deref()).await
    }
}
