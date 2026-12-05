use std::sync::Arc;

use bytes::Bytes;
use retina::codec::{AudioParameters, VideoParameters, VideoParametersCodec};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoCodecType {
    H264,
    H265,
    Jpeg,
}

impl VideoCodecType {
    pub fn as_str(&self) -> &'static str {
        match self {
            VideoCodecType::H264 => "h264",
            VideoCodecType::H265 => "h265",
            VideoCodecType::Jpeg => "jpeg",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioCodecType {
    Aac,
    Opus,
    Pcmu,
    Pcma,
}

impl AudioCodecType {
    pub fn as_str(&self) -> &'static str {
        match self {
            AudioCodecType::Aac => "aac",
            AudioCodecType::Opus => "opus",
            AudioCodecType::Pcmu => "pcmu",
            AudioCodecType::Pcma => "pcma",
        }
    }
}

/// Immutable codec initialization description for a stream (used to build `moov` and detect `SPS/PPS/VPS` changes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamCodecInfo {
    pub video_codec: VideoCodecType,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Pre-built ISO BMFF `VisualSampleEntry` (`avc1`/`hvc1` box bytes including size & type).
    pub video_sample_entry: Vec<u8>,
    /// Pixel aspect ratio `(h_spacing, v_spacing)` if anamorphic.
    pub pixel_aspect_ratio: Option<(u32, u32)>,
    /// Raw parameter-set fingerprint (`SPS/PPS/VPS` + resolution + fps) used to trigger immediate segment split.
    pub param_fingerprint: Vec<u8>,
    pub audio_codec: Option<AudioCodecType>,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    /// Optional pre-built ISO BMFF `AudioSampleEntry` (e.g. `mp4a` from retina for AAC).
    pub audio_sample_entry: Option<Vec<u8>>,
}

impl StreamCodecInfo {
    /// Builds `StreamCodecInfo` directly from `retina` video and optional audio parameters.
    pub fn from_retina(
        video: &VideoParameters,
        audio: Option<(&str, &AudioParameters)>,
    ) -> Self {
        let (width, height) = video.pixel_dimensions();
        let fps = video
            .frame_rate()
            .and_then(|(num, den)| den.checked_div(num).map(|v| v.max(1)))
            .unwrap_or(25);
        let par = video.pixel_aspect_ratio();
        let mut entry_builder = video.mp4_sample_entry();
        if let Some((h, v)) = par
            && let (Ok(h16), Ok(v16)) = (u16::try_from(h), u16::try_from(v))
        {
            entry_builder = entry_builder.with_aspect_ratio((h16, v16));
        }
        let video_sample_entry = entry_builder.build().unwrap_or_default();

        let (video_codec, mut fp) = match video.codec_params() {
            VideoParametersCodec::H264 { sps, pps } => {
                let mut f = Vec::with_capacity(sps.len() + pps.len() + 16);
                f.extend_from_slice(b"h264:");
                f.extend_from_slice(sps);
                f.push(0xFF);
                f.extend_from_slice(pps);
                (VideoCodecType::H264, f)
            }
            VideoParametersCodec::H265 { vps, sps, pps } => {
                let mut f = Vec::with_capacity(vps.len() + sps.len() + pps.len() + 16);
                f.extend_from_slice(b"h265:");
                f.extend_from_slice(vps);
                f.push(0xFF);
                f.extend_from_slice(sps);
                f.push(0xFF);
                f.extend_from_slice(pps);
                (VideoCodecType::H265, f)
            }
            _ => (VideoCodecType::Jpeg, b"jpeg".to_vec()),
        };
        fp.extend_from_slice(&width.to_be_bytes());
        fp.extend_from_slice(&height.to_be_bytes());
        fp.extend_from_slice(&fps.to_be_bytes());

        let (audio_codec, audio_sample_rate, audio_channels, audio_sample_entry) = match audio {
            Some((enc_name, ap)) => {
                let kind = match enc_name.to_ascii_lowercase().as_str() {
                    "mpeg4-generic" | "aac" | "mp4a-latm" => Some(AudioCodecType::Aac),
                    "opus" => Some(AudioCodecType::Opus),
                    "pcmu" => Some(AudioCodecType::Pcmu),
                    "pcma" => Some(AudioCodecType::Pcma),
                    _ => None,
                };
                let sample_entry = ap.mp4_sample_entry().build().ok();
                (kind, ap.clock_rate(), ap.channels().get(), sample_entry)
            }
            None => (None, 0, 0, None),
        };

        Self {
            video_codec,
            width,
            height,
            fps,
            video_sample_entry,
            pixel_aspect_ratio: par,
            param_fingerprint: fp,
            audio_codec,
            audio_sample_rate,
            audio_channels,
            audio_sample_entry,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketTrack {
    Video = 1,
    Audio = 2,
}

/// Zero-copy media packet shared across `PreRecordRingBuffer`, `MicroFmp4Writer`, and `MediaHub` consumers.
#[derive(Debug, Clone)]
pub struct MediaPacket {
    pub track: PacketTrack,
    pub data: Bytes,
    pub pts_90k: i64,
    pub dts_90k: i64,
    pub duration_90k: u32,
    pub wall_clock_ms: i64,
    pub is_keyframe: bool,
    pub codec_info: Option<Arc<StreamCodecInfo>>,
    pub session_epoch: u64,
    pub rtp_loss: u16,
}
