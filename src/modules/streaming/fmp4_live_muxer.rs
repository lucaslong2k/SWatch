use bytes::Bytes;

use crate::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use crate::modules::storage::micro_fmp4_writer::{
    Fmp4Sample, build_fmp4_fragment, build_fmp4_init_segment_with_options,
};

const VIDEO_TIMESCALE: u32 = 90_000;
const MAX_PENDING_AUDIO_WITHOUT_VIDEO: usize = 128;

/// Strict G.711 MSE Compatibility Firewall:
/// Returns `true` ONLY for AAC/Opus audio codecs that Chromium/Safari MSE `SourceBuffer` supports.
/// Never muxes G.711 (`pcma`/`pcmu`) into fMP4 segments sent over MSE/LL-HLS.
pub fn should_include_audio_in_mse(codec: &StreamCodecInfo) -> bool {
    matches!(
        codec.audio_codec,
        Some(AudioCodecType::Aac) | Some(AudioCodecType::Opus)
    )
}

/// Returns `"muxed_aac"`, `"muxed_opus"`, `"separated_pcm"` (for G.711), or `"none"`.
pub fn mse_audio_mode(codec: &StreamCodecInfo) -> &'static str {
    match codec.audio_codec {
        Some(AudioCodecType::Aac) => "muxed_aac",
        Some(AudioCodecType::Opus) => "muxed_opus",
        Some(AudioCodecType::Pcma) | Some(AudioCodecType::Pcmu) => "separated_pcm",
        None => "none",
    }
}

/// Builds an RFC 6381 `video/mp4; codecs="..."` MIME string matching the muxed tracks.
pub fn mse_mime_codec_string(codec: &StreamCodecInfo) -> String {
    let video_str = match codec.video_codec {
        VideoCodecType::H264 => {
            if let Some(avcc) = extract_sample_entry_subbox(&codec.video_sample_entry, b"avcC")
                && avcc.len() >= 4
            {
                format!("avc1.{:02X}{:02X}{:02X}", avcc[1], avcc[2], avcc[3])
            } else {
                "avc1.42E01E".to_string()
            }
        }
        VideoCodecType::H265 => {
            if let Some(hvcc) = extract_sample_entry_subbox(&codec.video_sample_entry, b"hvcC")
                && hvcc.len() >= 13
            {
                let profile_idc = hvcc[1] & 0x1F;
                let tier = if (hvcc[1] & 0x20) != 0 { 'H' } else { 'L' };
                let level_idc = hvcc[12];
                format!("hvc1.{profile_idc}.6.{tier}{level_idc}.B0")
            } else {
                "hvc1.1.6.L93.B0".to_string()
            }
        }
        VideoCodecType::Jpeg => "mp4v.20.8".to_string(),
    };

    if should_include_audio_in_mse(codec) {
        let audio_str = match codec.audio_codec {
            Some(AudioCodecType::Aac) => {
                let aot = codec
                    .audio_sample_entry
                    .as_deref()
                    .and_then(extract_aac_audio_object_type)
                    .unwrap_or(2);
                format!(",mp4a.40.{aot}")
            }
            Some(AudioCodecType::Opus) => ",opus".to_string(),
            _ => String::new(),
        };
        format!("video/mp4; codecs=\"{video_str}{audio_str}\"")
    } else {
        format!("video/mp4; codecs=\"{video_str}\"")
    }
}

fn extract_sample_entry_subbox<'a>(
    sample_entry: &'a [u8],
    target_tag: &[u8; 4],
) -> Option<&'a [u8]> {
    // VisualSampleEntry fixed body is 78 bytes after 8-byte box header = 86 bytes.
    if sample_entry.len() <= 94 {
        return None;
    }
    let mut pos = 86usize;
    while pos + 8 <= sample_entry.len() {
        let box_len = u32::from_be_bytes([
            sample_entry[pos],
            sample_entry[pos + 1],
            sample_entry[pos + 2],
            sample_entry[pos + 3],
        ]) as usize;
        if box_len < 8 || pos + box_len > sample_entry.len() {
            break;
        }
        if &sample_entry[pos + 4..pos + 8] == target_tag {
            return Some(&sample_entry[pos + 8..pos + box_len]);
        }
        pos += box_len;
    }
    None
}

/// Extracts MPEG-4 `AudioObjectType` from an ISO BMFF `mp4a` `AudioSampleEntry`'s `esds` sub-box.
fn extract_aac_audio_object_type(sample_entry: &[u8]) -> Option<u8> {
    // AudioSampleEntry v0 fixed header is 8-byte box header + 28-byte body = 36 bytes.
    if sample_entry.len() <= 44 {
        return None;
    }
    let mut pos = 36usize;
    while pos + 8 <= sample_entry.len() {
        let box_len = u32::from_be_bytes([
            sample_entry[pos],
            sample_entry[pos + 1],
            sample_entry[pos + 2],
            sample_entry[pos + 3],
        ]) as usize;
        if box_len < 8 || pos + box_len > sample_entry.len() {
            break;
        }
        if &sample_entry[pos + 4..pos + 8] == b"esds" && box_len > 16 {
            let esds = &sample_entry[pos + 12..pos + box_len]; // skip 4-byte FullBox version/flags
            return parse_esds_audio_object_type(esds);
        }
        pos += box_len;
    }
    None
}

fn parse_esds_audio_object_type(esds: &[u8]) -> Option<u8> {
    fn read_desc_len(buf: &[u8], idx: &mut usize) -> Option<usize> {
        let mut len = 0usize;
        for _ in 0..4 {
            let b = *buf.get(*idx)?;
            *idx += 1;
            len = (len << 7) | usize::from(b & 0x7F);
            if (b & 0x80) == 0 {
                return Some(len);
            }
        }
        Some(len)
    }

    let mut i = 0usize;
    while i + 2 <= esds.len() {
        let tag = esds[i];
        i += 1;
        let dlen = read_desc_len(esds, &mut i)?;
        match tag {
            0x03 => {
                // ES_Descriptor: skip ES_ID(2) + flags(1) + optional fields
                if i + 3 > esds.len() {
                    return None;
                }
                let flags = esds[i + 2];
                i += 3;
                if (flags & 0x80) != 0 {
                    i = i.saturating_add(2);
                }
                if (flags & 0x40) != 0 {
                    let ulen = usize::from(*esds.get(i)?);
                    i = i.saturating_add(1 + ulen);
                }
                if (flags & 0x20) != 0 {
                    i = i.saturating_add(2);
                }
            }
            0x04 => {
                // DecoderConfigDescriptor: 13-byte fixed header before DecoderSpecificInfo
                i = i.saturating_add(13);
            }
            0x05 => {
                // DecoderSpecificInfo = AudioSpecificConfig
                let b0 = *esds.get(i)?;
                let aot = b0 >> 3;
                if aot == 31 {
                    let b1 = *esds.get(i + 1)?;
                    let ext = ((b0 & 0x07) << 3) | (b1 >> 5);
                    return Some(32u8.saturating_add(ext));
                }
                if aot > 0 {
                    return Some(aot);
                }
                return None;
            }
            _ => {
                i = i.saturating_add(dlen);
            }
        }
    }
    None
}

/// Shared zero-transcode fMP4 fragment muxer for both MSE WebSocket and LL-HLS `.m4s` delivery.
pub struct Fmp4LiveMuxer {
    codec: StreamCodecInfo,
    include_audio: bool,
    allow_all_audio_codecs: bool,
    audio_muted: bool,
    seq_num: u32,
    video_decode_time: u64,
    audio_decode_time: u64,
    last_video_pts: Option<i64>,
    last_audio_pts: Option<i64>,
    pending_video: Vec<Fmp4Sample>,
    pending_audio: Vec<Fmp4Sample>,
    pending_video_ticks: u64,
}

impl Fmp4LiveMuxer {
    pub fn new(codec: StreamCodecInfo) -> Self {
        let include_audio = should_include_audio_in_mse(&codec);
        Self {
            codec,
            include_audio,
            allow_all_audio_codecs: false,
            audio_muted: false,
            seq_num: 1,
            video_decode_time: 0,
            audio_decode_time: 0,
            last_video_pts: None,
            last_audio_pts: None,
            pending_video: Vec::with_capacity(64),
            pending_audio: Vec::with_capacity(64),
            pending_video_ticks: 0,
        }
    }

    pub fn new_with_audio_policy(codec: StreamCodecInfo, include_audio: bool) -> Self {
        let resolved_audio = include_audio && codec.audio_codec.is_some();
        Self {
            codec,
            include_audio: resolved_audio,
            allow_all_audio_codecs: include_audio,
            audio_muted: !include_audio,
            seq_num: 1,
            video_decode_time: 0,
            audio_decode_time: 0,
            last_video_pts: None,
            last_audio_pts: None,
            pending_video: Vec::with_capacity(64),
            pending_audio: Vec::with_capacity(64),
            pending_video_ticks: 0,
        }
    }

    /// Creates a muxer for `/api/v1/streams/{id}/live.mp4` preserving `?audio=0` mute
    /// and `?mse=1` G.711 stripping policies across mid-stream codec switches.
    pub fn new_live_http(codec: StreamCodecInfo, include_audio: bool, mse_mode: bool) -> Self {
        let (resolved_audio, allow_all, muted) = if !include_audio {
            (false, false, true)
        } else if mse_mode {
            (should_include_audio_in_mse(&codec), false, false)
        } else {
            (codec.audio_codec.is_some(), true, false)
        };
        Self {
            codec,
            include_audio: resolved_audio,
            allow_all_audio_codecs: allow_all,
            audio_muted: muted,
            seq_num: 1,
            video_decode_time: 0,
            audio_decode_time: 0,
            last_video_pts: None,
            last_audio_pts: None,
            pending_video: Vec::with_capacity(64),
            pending_audio: Vec::with_capacity(64),
            pending_video_ticks: 0,
        }
    }

    pub fn codec(&self) -> &StreamCodecInfo {
        &self.codec
    }

    pub fn include_audio(&self) -> bool {
        self.include_audio
    }

    pub fn pending_audio_len(&self) -> usize {
        self.pending_audio.len()
    }

    pub fn decode_times(&self) -> (u64, u64) {
        (self.video_decode_time, self.audio_decode_time)
    }

    pub fn init_segment(&self) -> Bytes {
        Bytes::from(build_fmp4_init_segment_with_options(&self.codec, self.include_audio).bytes)
    }

    /// Discards any incomplete video/audio buffers on `RecvError::Lagged` or RTSP session epoch
    /// reset WITHOUT incrementing `seq_num` or desynchronizing `tfdt`. Re-anchors `audio_decode_time`
    /// directly to `video_decode_time` so playback resumes cleanly on the next keyframe.
    pub fn discard_pending_for_resync(&mut self) {
        self.pending_video.clear();
        self.pending_audio.clear();
        self.pending_video_ticks = 0;
        self.last_video_pts = None;
        self.last_audio_pts = None;
        self.align_audio_decode_time_to_video();
    }

    /// Switches codec parameters mid-stream while preserving monotonic `seq_num` and `tfdt`.
    pub fn switch_codec_seamless(&mut self, new_codec: StreamCodecInfo) {
        self.include_audio = if self.audio_muted {
            false
        } else if self.allow_all_audio_codecs {
            new_codec.audio_codec.is_some()
        } else {
            should_include_audio_in_mse(&new_codec)
        };
        self.codec = new_codec;
        self.discard_pending_for_resync();
    }

    fn align_audio_decode_time_to_video(&mut self) {
        if !self.include_audio {
            return;
        }
        let rate = u64::from(self.codec.audio_sample_rate.max(8_000));
        self.audio_decode_time = ((u128::from(self.video_decode_time) * u128::from(rate))
            / u128::from(VIDEO_TIMESCALE)) as u64;
    }

    /// Buffers packets and emits one keyframe-aligned GOP fragment (used for MSE join & LL-HLS).
    pub fn push_packet_gop(&mut self, pkt: &MediaPacket) -> Option<(Bytes, f64)> {
        let mut emitted = None;
        if pkt.track == PacketTrack::Video && pkt.is_keyframe && !self.pending_video.is_empty() {
            emitted = self.flush();
        }
        self.buffer_packet(pkt);
        emitted
    }

    /// Buffers packets and flushes small micro-fragments for sub-200ms MSE WebSocket delivery.
    pub fn push_packet_low_latency(
        &mut self,
        pkt: &MediaPacket,
        batch_video_frames: usize,
    ) -> Option<(Bytes, f64)> {
        let mut emitted = None;
        if pkt.track == PacketTrack::Video && pkt.is_keyframe && !self.pending_video.is_empty() {
            emitted = self.flush();
        }
        self.buffer_packet(pkt);
        if emitted.is_none() && self.pending_video.len() >= batch_video_frames.max(1) {
            emitted = self.flush();
        }
        emitted
    }

    fn buffer_packet(&mut self, pkt: &MediaPacket) {
        match pkt.track {
            PacketTrack::Video => {
                let default_ticks = VIDEO_TIMESCALE / self.codec.fps.clamp(1, 60);
                let dur = if let Some(prev) = self.last_video_pts {
                    let delta = pkt.pts_90k - prev;
                    if (300..=180_000).contains(&delta) {
                        delta as u32
                    } else {
                        default_ticks
                    }
                } else if pkt.duration_90k > 0 {
                    pkt.duration_90k
                } else {
                    default_ticks
                };
                self.last_video_pts = Some(pkt.pts_90k);
                self.pending_video_ticks += u64::from(dur);
                self.pending_video.push(Fmp4Sample {
                    data: pkt.data.clone(),
                    duration_ticks: dur,
                    is_keyframe: pkt.is_keyframe,
                });
            }
            PacketTrack::Audio => {
                if !self.include_audio {
                    return;
                }
                if self.pending_video.is_empty()
                    && self.pending_audio.len() >= MAX_PENDING_AUDIO_WITHOUT_VIDEO
                {
                    let trim = self.pending_audio.len() / 2;
                    self.pending_audio.drain(..trim);
                }
                let sample_rate = self.codec.audio_sample_rate.max(8_000);
                let dur = if pkt.duration_90k > 0 {
                    pkt.duration_90k
                } else if let Some(prev) = self.last_audio_pts {
                    let delta_90k = (pkt.pts_90k - prev).clamp(80, 90_000) as u64;
                    let delta = (delta_90k * u64::from(sample_rate)) / u64::from(VIDEO_TIMESCALE);
                    delta.max(1) as u32
                } else {
                    1024
                };
                self.last_audio_pts = Some(pkt.pts_90k);
                self.pending_audio.push(Fmp4Sample {
                    data: pkt.data.clone(),
                    duration_ticks: dur.max(1),
                    is_keyframe: true,
                });
            }
        }
    }

    pub fn flush(&mut self) -> Option<(Bytes, f64)> {
        if self.pending_video.is_empty() {
            return None;
        }
        let frag = build_fmp4_fragment(
            self.seq_num,
            self.video_decode_time,
            &self.pending_video,
            self.include_audio,
            self.audio_decode_time,
            &self.pending_audio,
        );
        self.seq_num = self.seq_num.saturating_add(1);
        self.video_decode_time = self
            .video_decode_time
            .saturating_add(self.pending_video_ticks);
        let audio_ticks: u64 = self
            .pending_audio
            .iter()
            .map(|s| u64::from(s.duration_ticks))
            .sum();
        self.audio_decode_time = self.audio_decode_time.saturating_add(audio_ticks);

        // Keep live audio/video tfdt drift bounded within <= 80 ms on RTP loss or silence gaps
        if self.include_audio {
            let rate = u64::from(self.codec.audio_sample_rate.max(8_000));
            let expected = ((u128::from(self.video_decode_time) * u128::from(rate))
                / u128::from(VIDEO_TIMESCALE)) as u64;
            let drift_threshold = (rate / 12).max(160); // ~83 ms
            if self.audio_decode_time.abs_diff(expected) > drift_threshold {
                self.audio_decode_time = expected;
            }
        }

        let dur_secs = self.pending_video_ticks as f64 / f64::from(VIDEO_TIMESCALE);
        self.pending_video.clear();
        self.pending_audio.clear();
        self.pending_video_ticks = 0;

        Some((frag.freeze(), dur_secs.max(0.033)))
    }
}
