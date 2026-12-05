use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::utils::api_response::AppError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchAlertPayload {
    pub camera_id: i64,
    pub camera_name: String,
    pub title: String,
    pub message: String,
    pub snapshot_path: Option<String>,
    pub clip_path: Option<String>,
    pub timestamp_ms: i64,
}

#[async_trait]
pub trait NotificationChannel: Send + Sync {
    fn channel_type(&self) -> &str;
    async fn send_event_alert(&self, alert: &DispatchAlertPayload) -> Result<(), AppError>;
}
