use std::time::Duration;

use async_trait::async_trait;
use http::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use bytes::Bytes;

use crate::modules::streaming::snapshot_service::validated_alert_jpeg;
use crate::utils::api_response::AppError;
use crate::utils::http_client::{
    build_multipart_form_body, escape_html_caption, send_http_request,
};
use crate::utils::ssrf_guard::validate_outbound_service_url;

use super::notifier_trait::{DispatchAlertPayload, NotificationChannel};

const TELEGRAM_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_TELEGRAM_CLIP_BYTES: usize = 12 * 1024 * 1024;
/// Error prefix marking that the photo/text leg already reached Telegram and
/// only the video leg failed. Callers must not retry the whole alert, or the
/// photo would be delivered again.
pub const PARTIAL_DELIVERY_PREFIX: &str = "partial_delivery:";

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramChannelConfig {
    pub bot_token: String,
    pub chat_id: String,
    #[serde(default)]
    pub message_thread_id: Option<i64>,
    #[serde(default)]
    pub parse_mode: Option<String>,
    #[serde(default)]
    pub api_base_url: Option<String>,
}

pub struct TelegramNotifier {
    cfg: TelegramChannelConfig,
    api_base: String,
}

impl TelegramNotifier {
    pub fn from_config_json(val: &Value) -> Result<Self, AppError> {
        let cfg: TelegramChannelConfig = serde_json::from_value(val.clone())
            .map_err(|e| AppError::BadRequest(format!("Cấu hình Telegram không hợp lệ: {e}")))?;
        if cfg.bot_token.trim().is_empty() || cfg.chat_id.trim().is_empty() {
            return Err(AppError::BadRequest(
                "Kênh Telegram yêu cầu đầy đủ bot_token và chat_id".into(),
            ));
        }
        let base_raw = cfg
            .api_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("https://api.telegram.org");
        let parsed = validate_outbound_service_url(base_raw)?;
        let api_base = parsed.as_str().trim_end_matches('/').to_string();
        Ok(Self { cfg, api_base })
    }

    fn build_caption(&self, alert: &DispatchAlertPayload) -> (String, String) {
        let parse_mode = self
            .cfg
            .parse_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("HTML")
            .to_string();
        let caption = if parse_mode.eq_ignore_ascii_case("HTML") {
            format!(
                "<b>{}</b>\n📷 {}\n{}",
                escape_html_caption(&alert.title),
                escape_html_caption(&alert.camera_name),
                escape_html_caption(&alert.message),
            )
        } else {
            format!(
                "{}\n[{}]\n{}",
                alert.title, alert.camera_name, alert.message
            )
        };
        (parse_mode, caption)
    }

    pub async fn send_alert_with_media(
        &self,
        alert: &DispatchAlertPayload,
        jpeg_bytes: Option<&[u8]>,
        mp4_clip: Option<&[u8]>,
    ) -> Result<(), AppError> {
        // Final quality gate: a broken/grey photo degrades to text-only.
        let validated_photo = match jpeg_bytes.filter(|b| !b.is_empty()) {
            Some(bytes) => validated_alert_jpeg(Bytes::copy_from_slice(bytes)).await,
            None => None,
        };
        let jpeg_bytes = validated_photo.as_deref();
        let (parse_mode, caption) = self.build_caption(alert);
        let thread_str = self.cfg.message_thread_id.map(|id| id.to_string());
        let token = self.cfg.bot_token.trim();

        if let Some(photo) = jpeg_bytes.filter(|b| !b.is_empty()) {
            let url = format!("{}/bot{token}/sendPhoto", self.api_base);
            let mut fields = vec![
                ("chat_id", self.cfg.chat_id.trim()),
                ("caption", caption.as_str()),
                ("parse_mode", parse_mode.as_str()),
            ];
            if let Some(ref tid) = thread_str {
                fields.push(("message_thread_id", tid.as_str()));
            }
            let (ct, body) = build_multipart_form_body(
                &fields,
                Some(("photo", "snapshot.jpg", "image/jpeg", photo)),
            );
            let resp = send_http_request(
                Method::POST,
                &url,
                &[("content-type".to_string(), ct)],
                body,
                TELEGRAM_TIMEOUT,
            )
            .await?;
            check_telegram_response("sendPhoto", resp.status, &resp.body)?;
        } else {
            let url = format!("{}/bot{token}/sendMessage", self.api_base);
            let mut payload = json!({
                "chat_id": self.cfg.chat_id.trim(),
                "text": caption,
                "parse_mode": parse_mode,
            });
            if let Some(tid) = self.cfg.message_thread_id {
                payload["message_thread_id"] = json!(tid);
            }
            let resp = send_http_request(
                Method::POST,
                &url,
                &[("content-type".to_string(), "application/json".to_string())],
                payload.to_string().into_bytes(),
                TELEGRAM_TIMEOUT,
            )
            .await?;
            check_telegram_response("sendMessage", resp.status, &resp.body)?;
        }

        if let Some(clip) = mp4_clip.filter(|c| !c.is_empty() && c.len() <= MAX_TELEGRAM_CLIP_BYTES)
        {
            let url = format!("{}/bot{token}/sendVideo", self.api_base);
            let mut fields = vec![
                ("chat_id", self.cfg.chat_id.trim()),
                ("caption", caption.as_str()),
                ("supports_streaming", "true"),
            ];
            if let Some(ref tid) = thread_str {
                fields.push(("message_thread_id", tid.as_str()));
            }
            let (ct, body) = build_multipart_form_body(
                &fields,
                Some(("video", "evidence.mp4", "video/mp4", clip)),
            );
            // Retry only the video leg: the photo/text above already landed,
            // so a whole-alert retry would duplicate it.
            let mut last_err: Option<AppError> = None;
            for attempt in 0..3u8 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                match send_http_request(
                    Method::POST,
                    &url,
                    &[("content-type".to_string(), ct.clone())],
                    body.clone(),
                    TELEGRAM_TIMEOUT,
                )
                .await
                {
                    Ok(resp) => match check_telegram_response("sendVideo", resp.status, &resp.body)
                    {
                        Ok(()) => {
                            last_err = None;
                            break;
                        }
                        Err(e) => last_err = Some(e),
                    },
                    Err(e) => last_err = Some(e),
                }
            }
            if let Some(e) = last_err {
                return Err(AppError::BadGateway(format!(
                    "{PARTIAL_DELIVERY_PREFIX} ảnh/chữ đã gửi, video thất bại: {e}"
                )));
            }
        }

        Ok(())
    }
}

fn check_telegram_response(op: &str, status: http::StatusCode, body: &str) -> Result<(), AppError> {
    if !status.is_success() {
        return Err(AppError::BadGateway(format!(
            "Telegram {op} thất bại [HTTP {}]: {}",
            status.as_u16(),
            body.trim().chars().take(200).collect::<String>()
        )));
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(body)
        && parsed.get("ok").and_then(|v| v.as_bool()) == Some(false)
    {
        let desc = parsed
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown error");
        return Err(AppError::BadGateway(format!(
            "Telegram {op} từ chối: {desc}"
        )));
    }
    Ok(())
}

#[async_trait]
impl NotificationChannel for TelegramNotifier {
    fn channel_type(&self) -> &str {
        "telegram"
    }

    async fn send_event_alert(&self, alert: &DispatchAlertPayload) -> Result<(), AppError> {
        let jpeg = match alert.snapshot_path.as_deref() {
            Some(p) if !p.is_empty() => tokio::fs::read(p).await.ok(),
            _ => None,
        };
        let clip = match alert.clip_path.as_deref() {
            Some(p) if !p.is_empty() => tokio::fs::read(p).await.ok(),
            _ => None,
        };
        self.send_alert_with_media(alert, jpeg.as_deref(), clip.as_deref())
            .await
    }
}
