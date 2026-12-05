use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

use crate::modules::ingest::media_packet::{MediaPacket, StreamCodecInfo};
use crate::utils::api_response::AppError;

#[async_trait]
pub trait CameraIngestSource: Send + Sync {
    async fn connect(&mut self) -> Result<StreamCodecInfo, AppError>;
    async fn next_packet(&mut self) -> Result<Option<Arc<MediaPacket>>, AppError>;
    async fn send_backchannel_audio(&self, pcm_or_g711: Bytes) -> Result<(), AppError>;
    async fn disconnect(&mut self);
    fn engine_name(&self) -> &str;
    fn schema_path_hint(&self) -> Option<&Path> {
        None
    }
}
