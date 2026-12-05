use std::sync::{Arc, RwLock};

use portable_atomic::{AtomicBool, AtomicUsize};

use crate::modules::notifications::alert_mode_snapshot::AlertModeSnapshot;
use crate::modules::storage::micro_fmp4_writer::{WriterCameraConfig, WriterVolumeConfig};

use super::bitstream_motion_detector::BitstreamMotionDetector;
use super::sub_stream_coord::SubStreamCoord;

#[derive(Debug, Clone)]
pub struct CameraWorkerConfig {
    pub camera_id: i64,
    pub camera_uuid: String,
    pub rtsp_url: String,
    pub username: String,
    pub password: String,
    pub master_enc_key: String,
    pub onvif_xaddr: Option<String>,
    pub sync_time_onvif: bool,
    pub rtsp_transport: String,
    pub prefer_udp_initial: bool,
    pub ingest_engine: String,
    pub detect_source: String,
    pub post_record_secs: i64,
    pub prerecord_secs: u64,
    pub prerecord_ram_limit_pct: u8,
    pub ram_total_mb: u64,
    pub enable_storage: bool,
    pub sub_coord: Arc<SubStreamCoord>,
    pub bitstream_motion: Arc<BitstreamMotionDetector>,
    pub eco_power_save: Arc<AtomicBool>,
    pub active_events_only_cams: Arc<AtomicUsize>,
    pub alert_mode_cache: Arc<RwLock<AlertModeSnapshot>>,
    pub writer_cam: WriterCameraConfig,
    pub writer_vol: WriterVolumeConfig,
}
