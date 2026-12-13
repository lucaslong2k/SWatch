use std::time::{Duration, Instant};

use async_trait::async_trait;
use http::Method;
use serde::Deserialize;
use serde_json::Value;
use zune_jpeg::JpegDecoder;

use crate::extensions::event_detector_trait::{
    DetectedObject, EventDetectorPlugin, FrameDetectionRequest, PluginHealth,
};
use crate::utils::api_response::AppError;
use crate::utils::http_client::{build_multipart_form_body, send_http_request};
use crate::utils::ssrf_guard::validate_outbound_service_url;

use super::plugin_store::PluginRowDecrypted;

pub struct CodeProjectAiAdapter {
    plugin_id_str: String,
    endpoint_url: String,
    api_key: Option<String>,
    custom_model: Option<String>,
    timeout: Duration,
}

#[derive(Debug, Deserialize)]
struct RawPrediction {
    #[serde(default)]
    label: String,
    #[serde(default)]
    confidence: f32,
    #[serde(default)]
    x_min: f32,
    #[serde(default)]
    y_min: f32,
    #[serde(default)]
    x_max: f32,
    #[serde(default)]
    y_max: f32,
}

#[derive(Debug, Deserialize)]
struct VisionApiResponse {
    #[serde(default)]
    success: Option<bool>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    predictions: Vec<RawPrediction>,
    #[serde(default)]
    objects: Vec<RawPrediction>,
}

impl CodeProjectAiAdapter {
    pub fn from_plugin_row(row: &PluginRowDecrypted) -> Result<Self, AppError> {
        let validated = validate_outbound_service_url(&row.endpoint_url)?;
        let endpoint_url = validated.as_str().trim_end_matches('/').to_string();
        let api_key = row
            .config
            .get("api_key")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let custom_model = row
            .config
            .get("custom_model")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let timeout = Duration::from_millis(row.timeout_ms.clamp(200, 15_000) as u64);

        Ok(Self {
            plugin_id_str: format!("{}:{}", row.plugin_type, row.id),
            endpoint_url,
            api_key,
            custom_model,
            timeout,
        })
    }

    fn detection_url(&self) -> String {
        if self.endpoint_url.contains("/v1/vision/") {
            return self.endpoint_url.clone();
        }
        if let Some(ref model) = self.custom_model {
            let clean = model.trim_matches('/');
            if !clean.is_empty() {
                return format!("{}/v1/vision/custom/{clean}", self.endpoint_url);
            }
        }
        format!("{}/v1/vision/detection", self.endpoint_url)
    }

    fn auth_headers(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Some(ref key) = self.api_key {
            out.push(("x-api-key".to_string(), key.clone()));
            out.push(("authorization".to_string(), format!("Bearer {key}")));
        }
        out
    }

    fn jpeg_dimensions(jpeg: &[u8]) -> (f32, f32) {
        let mut dec = JpegDecoder::new(jpeg);
        if dec.decode_headers().is_ok()
            && let Some((w, h)) = dec.dimensions()
            && w > 0
            && h > 0
        {
            return (w as f32, h as f32);
        }
        (1920.0, 1080.0)
    }
}

#[async_trait]
impl EventDetectorPlugin for CodeProjectAiAdapter {
    fn plugin_id(&self) -> &str {
        &self.plugin_id_str
    }

    async fn detect_frame(
        &self,
        req: FrameDetectionRequest,
    ) -> Result<Vec<DetectedObject>, AppError> {
        let url = self.detection_url();
        let min_conf_str = format!("{:.2}", req.min_confidence.clamp(0.05, 0.99));
        let (ct, body) = build_multipart_form_body(
            &[("min_confidence", &min_conf_str)],
            Some(("image", "frame.jpg", "image/jpeg", &req.jpeg_bytes)),
        );

        let mut headers = vec![("content-type".to_string(), ct)];
        headers.extend(self.auth_headers());

        let resp = send_http_request(Method::POST, &url, &headers, body, self.timeout).await?;
        if !resp.status.is_success() {
            return Err(AppError::BadGateway(format!(
                "AI Vision endpoint trả về HTTP {}: {}",
                resp.status.as_u16(),
                resp.body.trim().chars().take(180).collect::<String>()
            )));
        }

        let parsed: VisionApiResponse = serde_json::from_str(&resp.body).map_err(|e| {
            AppError::BadGateway(format!("Phản hồi JSON từ AI Vision không hợp lệ: {e}"))
        })?;
        if parsed.success == Some(false) {
            return Err(AppError::BadGateway(format!(
                "AI Vision báo lỗi: {}",
                parsed.error.as_deref().unwrap_or("unknown error")
            )));
        }

        let raw_preds = if !parsed.predictions.is_empty() {
            parsed.predictions
        } else {
            parsed.objects
        };

        let (img_w, img_h) = Self::jpeg_dimensions(&req.jpeg_bytes);
        let mut out = Vec::with_capacity(raw_preds.len());
        for p in raw_preds {
            if p.label.trim().is_empty() {
                continue;
            }
            let needs_norm = p.x_min > 1.0 || p.y_min > 1.0 || p.x_max > 1.0 || p.y_max > 1.0;
            let (x_min, y_min, x_max, y_max) = if needs_norm {
                (
                    (p.x_min / img_w).clamp(0.0, 1.0),
                    (p.y_min / img_h).clamp(0.0, 1.0),
                    (p.x_max / img_w).clamp(0.0, 1.0),
                    (p.y_max / img_h).clamp(0.0, 1.0),
                )
            } else {
                (
                    p.x_min.clamp(0.0, 1.0),
                    p.y_min.clamp(0.0, 1.0),
                    p.x_max.clamp(0.0, 1.0),
                    p.y_max.clamp(0.0, 1.0),
                )
            };
            out.push(DetectedObject {
                label: p.label.trim().to_string(),
                confidence: p.confidence.clamp(0.0, 1.0),
                x_min,
                y_min,
                x_max,
                y_max,
            });
        }

        Ok(out)
    }

    async fn health_check(&self) -> Result<PluginHealth, AppError> {
        let base = if let Some(idx) = self.endpoint_url.find("/v1/vision") {
            &self.endpoint_url[..idx]
        } else {
            self.endpoint_url.as_str()
        };

        let candidates = [
            format!("{base}/v1/status/ping"),
            format!("{base}/v1/vision/list"),
            format!("{base}/health"),
            base.to_string(),
        ];

        let headers = self.auth_headers();
        let started = Instant::now();
        let mut last_err = String::from("Không thể kết nối tới AI server");

        for probe_url in candidates {
            match send_http_request(Method::GET, &probe_url, &headers, Vec::new(), self.timeout)
                .await
            {
                Ok(resp) if resp.status.is_success() => {
                    let latency_ms = started.elapsed().as_millis() as u64;
                    let detail = serde_json::from_str::<Value>(&resp.body)
                        .ok()
                        .and_then(|v| {
                            v.get("message")
                                .and_then(|m| m.as_str())
                                .map(ToString::to_string)
                        })
                        .unwrap_or_else(|| format!("OK ({probe_url})"));
                    return Ok(PluginHealth {
                        healthy: true,
                        latency_ms,
                        detail,
                    });
                }
                Ok(resp) => {
                    last_err = format!("HTTP {} từ {probe_url}", resp.status.as_u16());
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }

        Err(AppError::BadGateway(last_err))
    }
}
