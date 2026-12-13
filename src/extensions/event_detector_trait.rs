use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::utils::api_response::AppError;

#[derive(Debug, Clone)]
pub struct FrameDetectionRequest {
    pub camera_id: i64,
    pub jpeg_bytes: bytes::Bytes,
    pub min_confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedObject {
    pub label: String,
    pub confidence: f32,
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginHealth {
    pub healthy: bool,
    pub latency_ms: u64,
    pub detail: String,
}

#[async_trait]
pub trait EventDetectorPlugin: Send + Sync {
    fn plugin_id(&self) -> &str;
    async fn detect_frame(
        &self,
        req: FrameDetectionRequest,
    ) -> Result<Vec<DetectedObject>, AppError>;
    async fn health_check(&self) -> Result<PluginHealth, AppError>;
}
