use std::pin::Pin;

use async_trait::async_trait;
use tokio::io::AsyncRead;

use crate::utils::api_response::AppError;

pub type BoxedAsyncRead = Pin<Box<dyn AsyncRead + Send>>;

#[async_trait]
pub trait OffsiteEvidenceUploader: Send + Sync {
    async fn upload_evidence(
        &self,
        key: &str,
        reader: BoxedAsyncRead,
        size_hint: u64,
    ) -> Result<String, AppError>;
}
