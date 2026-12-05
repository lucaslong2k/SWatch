use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct CameraRuntimeStats {
    pub status: String,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u64,
    pub frames_received: u64,
    pub bytes_received: u64,
}
