use std::path::Path;
use std::pin::Pin;

use async_trait::async_trait;
use futures_util::Stream;

use crate::utils::api_response::AppError;

pub type BoxedByteStream = Pin<Box<dyn Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send>>;

#[derive(Debug, Clone)]
pub struct EncodedFragment {
    pub data: bytes::Bytes,
    pub start_time_ms: i64,
    pub duration_ms: u32,
    pub has_keyframe: bool,
}

#[derive(Debug, Clone)]
pub struct FragmentLocation {
    pub offset: u64,
    pub size: u32,
}

#[derive(Debug, Clone)]
pub struct SegmentFinalizeMeta {
    pub segment_id: i64,
    pub end_time_ms: i64,
    pub duration_ms: i64,
    pub size_bytes: i64,
}

#[derive(Debug, Clone)]
pub struct RecoveredSegment {
    pub duration_ms: i64,
    pub size_bytes: i64,
    pub gop_index_blob: Vec<u8>,
}

#[async_trait]
pub trait StorageVolumeProvider: Send + Sync {
    async fn append_fragment(
        &mut self,
        frag: &EncodedFragment,
    ) -> Result<FragmentLocation, AppError>;
    async fn finalize_segment(&mut self, meta: SegmentFinalizeMeta) -> Result<(), AppError>;
    async fn recover_orphan(&self, path: &Path) -> Result<Option<RecoveredSegment>, AppError>;
    async fn open_byte_range(
        &self,
        path: &Path,
        offset: u64,
        len: u64,
    ) -> Result<BoxedByteStream, AppError>;
    async fn delete_segment_file(&self, path: &Path) -> Result<(), AppError>;
}
