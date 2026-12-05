use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct WriterVolumeConfig {
    pub volume_id: i64,
    pub volume_uuid: String,
    pub mount_path: PathBuf,
    pub min_free_percent: f64,
    pub reserved_free_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct WriterCameraConfig {
    pub camera_id: i64,
    pub camera_uuid: String,
    pub stream_type: String,
    pub record_mode: String,
    pub record_schedule_json: String,
    pub rotate_secs: i64,
    pub rotate_offset_sec: i64,
}

#[derive(Debug, Clone)]
pub struct Fmp4Sample {
    pub data: bytes::Bytes,
    pub duration_ticks: u32,
    pub is_keyframe: bool,
}

#[derive(Debug, Clone)]
pub struct InitSegmentLayout {
    pub bytes: Vec<u8>,
    pub mvhd_duration_offset: u64,
    pub mehd_duration_offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fmp4SeekMetadata {
    pub mvhd_duration: u32,
    pub mehd_fragment_duration: u64,
    pub mfra_box_size: u32,
    pub mfro_parent_size: u32,
    pub tfra_video_entries: Vec<(u64, u64)>,
    pub tfra_audio_entries: Vec<(u64, u64)>,
}
