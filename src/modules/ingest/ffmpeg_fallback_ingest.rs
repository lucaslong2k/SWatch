use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, ChildStdout};
use tokio::task::JoinHandle;
use url::Url;

use crate::extensions::camera_ingest_trait::CameraIngestSource;
use crate::utils::api_response::AppError;
use crate::utils::command_runner::spawn_piped_async_child;
use crate::utils::crypto_helper::redact_url_credentials;
use crate::utils::time_formatter::unix_now_ms;

use super::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};

const MAX_PIPE_BOX_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_TAIL_BYTES: usize = 4096;
const FFMPEG_INIT_TIMEOUT: Duration = Duration::from_secs(12);
const FFMPEG_READ_TIMEOUT: Duration = Duration::from_secs(15);
const VIDEO_TIMESCALE_90K: u64 = 90_000;

fn spawn_stderr_drain(stderr: Option<ChildStderr>) -> Option<JoinHandle<String>> {
    let err_pipe = stderr?;
    Some(tokio::spawn(drain_stderr_tail(err_pipe)))
}

async fn drain_stderr_tail<R: tokio::io::AsyncRead + Unpin>(mut err_pipe: R) -> String {
    let mut tail = Vec::with_capacity(MAX_STDERR_TAIL_BYTES);
    let mut buf = [0u8; 1024];
    loop {
        match err_pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tail.len() + n > MAX_STDERR_TAIL_BYTES {
                    let overflow = (tail.len() + n) - MAX_STDERR_TAIL_BYTES;
                    if overflow >= tail.len() {
                        tail.clear();
                    } else {
                        tail.drain(..overflow);
                    }
                }
                let take = n.min(MAX_STDERR_TAIL_BYTES);
                tail.extend_from_slice(&buf[n - take..n]);
            }
        }
    }
    String::from_utf8_lossy(&tail).trim().to_string()
}

async fn kill_and_reap_child(mut child: Child, stderr_task: Option<JoinHandle<String>>) -> String {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    if let Some(handle) = stderr_task {
        tokio::time::timeout(Duration::from_millis(300), handle)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    } else {
        String::new()
    }
}

#[derive(Debug, Clone)]
pub struct FfmpegTrackMap {
    pub video_track_id: u32,
    pub video_timescale: u32,
    pub audio_track_id: Option<u32>,
    pub audio_timescale: u32,
    pub codec_info: StreamCodecInfo,
}

/// Zero-transcode (`-c copy`) FFmpeg fallback RTSP ingest source for non-compliant IP cameras
/// that reject `retina` RTSP handshakes. Pipes fragmented MP4 (`moof+mdat`) from stdout and
/// emits standard `MediaPacket` frames directly into `MediaHub`.
pub struct FfmpegFallbackIngestSource {
    rtsp_url: Url,
    username: String,
    password: String,
    transport_pref: String,
    session_epoch: u64,
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    stderr_task: Option<JoinHandle<String>>,
    track_map: Option<FfmpegTrackMap>,
    codec_arc: Option<Arc<StreamCodecInfo>>,
    pending_moof: Option<Vec<u8>>,
    packet_queue: VecDeque<Arc<MediaPacket>>,
}

impl FfmpegFallbackIngestSource {
    pub fn new(rtsp_url: Url, username: &str, password: &str, transport_pref: &str) -> Self {
        Self {
            rtsp_url,
            username: username.to_string(),
            password: password.to_string(),
            transport_pref: transport_pref.to_string(),
            session_epoch: 0,
            child: None,
            stdout: None,
            stderr_task: None,
            track_map: None,
            codec_arc: None,
            pending_moof: None,
            packet_queue: VecDeque::new(),
        }
    }

    pub fn set_session_epoch(&mut self, epoch: u64) {
        self.session_epoch = epoch;
    }

    fn build_authed_url(&self) -> String {
        let mut url = self.rtsp_url.clone();
        if !self.username.is_empty() && url.username().is_empty() {
            let _ = url.set_username(&self.username);
            if !self.password.is_empty() {
                let _ = url.set_password(Some(&self.password));
            }
        }
        url.to_string()
    }

    fn kill_child_sync(&mut self) {
        self.stdout = None;
        if let Some(handle) = self.stderr_task.take() {
            handle.abort();
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = child.try_wait();
        }
    }
}

impl Drop for FfmpegFallbackIngestSource {
    fn drop(&mut self) {
        self.kill_child_sync();
    }
}

#[async_trait]
impl CameraIngestSource for FfmpegFallbackIngestSource {
    async fn connect(&mut self) -> Result<StreamCodecInfo, AppError> {
        self.disconnect().await;

        let authed_url = self.build_authed_url();
        let transport = if self.transport_pref.eq_ignore_ascii_case("udp") {
            "udp"
        } else {
            "tcp"
        };
        let args: Vec<String> = [
            "-nostdin",
            "-loglevel",
            "error",
            "-rtsp_transport",
            transport,
            "-i",
            &authed_url,
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-c",
            "copy",
            "-f",
            "mov",
            "-movflags",
            "frag_keyframe+empty_moov+default_base_moof",
            "-flush_packets",
            "1",
            "pipe:1",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let mut child = spawn_piped_async_child("ffmpeg", &args).map_err(|e| {
            AppError::BadGateway(format!(
                "Không thể khởi chạy ffmpeg_fallback (kiểm tra binary ffmpeg): {e}"
            ))
        })?;
        let stderr_task = spawn_stderr_drain(child.stderr.take());
        let Some(mut stdout) = child.stdout.take() else {
            let _ = kill_and_reap_child(child, stderr_task).await;
            return Err(AppError::BadGateway(
                "ffmpeg_fallback không mở được stdout pipe".into(),
            ));
        };

        let init_deadline = tokio::time::Instant::now() + FFMPEG_INIT_TIMEOUT;
        let track_map =
            loop {
                let read_res =
                    match tokio::time::timeout_at(init_deadline, read_next_mp4_box(&mut stdout))
                        .await
                    {
                        Ok(res) => res,
                        Err(_) => {
                            let _ = kill_and_reap_child(child, stderr_task).await;
                            return Err(AppError::BadGateway(
                                "ffmpeg_fallback quá thời gian chờ header moov".into(),
                            ));
                        }
                    };
                let box_opt = match read_res {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = kill_and_reap_child(child, stderr_task).await;
                        return Err(err);
                    }
                };
                let Some((fourcc, body)) = box_opt else {
                    let stderr_tail = kill_and_reap_child(child, stderr_task).await;
                    let detail = if stderr_tail.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", redact_url_credentials(&stderr_tail))
                    };
                    return Err(AppError::BadGateway(format!(
                        "ffmpeg_fallback kết thúc trước khi gửi header moov{detail}"
                    )));
                };
                if &fourcc == b"moov" {
                    match parse_init_moov_codec_info(&body) {
                        Ok(tm) => break tm,
                        Err(err) => {
                            let _ = kill_and_reap_child(child, stderr_task).await;
                            return Err(err);
                        }
                    }
                }
            };

        let codec = track_map.codec_info.clone();
        self.child = Some(child);
        self.stdout = Some(stdout);
        self.stderr_task = stderr_task;
        self.codec_arc = Some(Arc::new(codec.clone()));
        self.track_map = Some(track_map);
        Ok(codec)
    }

    async fn next_packet(&mut self) -> Result<Option<Arc<MediaPacket>>, AppError> {
        if let Some(pkt) = self.packet_queue.pop_front() {
            return Ok(Some(pkt));
        }

        let Some(ref mut stdout) = self.stdout else {
            return Ok(None);
        };
        let (Some(track_map), Some(codec_arc)) = (&self.track_map, &self.codec_arc) else {
            return Ok(None);
        };

        loop {
            let box_res = tokio::time::timeout(FFMPEG_READ_TIMEOUT, read_next_mp4_box(stdout))
                .await
                .map_err(|_| {
                    AppError::BadGateway("Luồng ffmpeg_fallback đứng quá 15 giây".into())
                })?;
            let Some((fourcc, body)) = box_res? else {
                return Ok(None);
            };
            match &fourcc {
                b"moof" => {
                    self.pending_moof = Some(body);
                }
                b"mdat" => {
                    if let Some(moof_body) = self.pending_moof.take() {
                        let now_ms = unix_now_ms();
                        let pkts = demux_moof_mdat_packets(
                            &moof_body,
                            &body,
                            track_map,
                            codec_arc,
                            self.session_epoch,
                            now_ms,
                        );
                        self.packet_queue.extend(pkts);
                        if let Some(first) = self.packet_queue.pop_front() {
                            return Ok(Some(first));
                        }
                    }
                }
                _ => continue,
            }
        }
    }

    async fn send_backchannel_audio(&self, _pcm_or_g711: Bytes) -> Result<(), AppError> {
        Err(AppError::Unprocessable(
            "Backchannel audio không truyền qua pipe ffmpeg_fallback".into(),
        ))
    }

    async fn disconnect(&mut self) {
        self.stdout = None;
        self.pending_moof = None;
        self.packet_queue.clear();
        self.track_map = None;
        self.codec_arc = None;
        let stderr_task = self.stderr_task.take();
        if let Some(child) = self.child.take() {
            let _ = kill_and_reap_child(child, stderr_task).await;
        } else if let Some(handle) = stderr_task {
            handle.abort();
        }
    }

    fn engine_name(&self) -> &str {
        "ffmpeg_fallback"
    }
}

async fn read_next_mp4_box(
    stdout: &mut ChildStdout,
) -> Result<Option<([u8; 4], Vec<u8>)>, AppError> {
    let mut hdr = [0u8; 8];
    match stdout.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => {
            return Err(AppError::BadGateway(format!(
                "Lỗi đọc pipe ffmpeg_fallback: {e}"
            )));
        }
    }

    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let fourcc = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let body_len = if size32 == 1 {
        let mut ext = [0u8; 8];
        stdout
            .read_exact(&mut ext)
            .await
            .map_err(|e| AppError::BadGateway(format!("Lỗi đọc extended size MP4: {e}")))?;
        let total = u64::from_be_bytes(ext);
        let body_u64 = total.checked_sub(16).ok_or_else(|| {
            AppError::BadGateway("Extended box size < 16 từ ffmpeg_fallback".into())
        })?;
        if body_u64 > MAX_PIPE_BOX_BYTES as u64 {
            return Err(AppError::BadGateway(format!(
                "Box MP4 từ ffmpeg_fallback vượt giới hạn an toàn ({body_u64} bytes)"
            )));
        }
        body_u64 as usize
    } else if size32 >= 8 {
        (size32 - 8) as usize
    } else {
        return Err(AppError::BadGateway(
            "Box MP4 không hợp lệ từ ffmpeg_fallback (size < 8)".into(),
        ));
    };

    if body_len > MAX_PIPE_BOX_BYTES {
        return Err(AppError::BadGateway(format!(
            "Box MP4 từ ffmpeg_fallback vượt giới hạn an toàn ({body_len} bytes)"
        )));
    }

    let mut body = vec![0u8; body_len];
    if body_len > 0 {
        stdout
            .read_exact(&mut body)
            .await
            .map_err(|e| AppError::BadGateway(format!("Lỗi đọc payload MP4 pipe: {e}")))?;
    }
    Ok(Some((fourcc, body)))
}

/// Pure offline demuxer parsing an fMP4 byte stream (`ftyp + moov + moof + mdat ...`) using the
/// exact box parser shared with `FfmpegFallbackIngestSource`.
pub fn demux_fmp4_pipe_boxes(
    stream_bytes: &[u8],
    session_epoch: u64,
) -> Result<(StreamCodecInfo, Vec<Arc<MediaPacket>>), AppError> {
    let mut pos = 0usize;
    let mut track_map: Option<FfmpegTrackMap> = None;
    let mut codec_arc: Option<Arc<StreamCodecInfo>> = None;
    let mut pending_moof: Option<&[u8]> = None;
    let mut out = Vec::new();
    let now_ms = unix_now_ms();

    while pos + 8 <= stream_bytes.len() {
        let (box_len, hdr_len, fourcc) = parse_box_header(stream_bytes, pos)?;
        if pos + box_len > stream_bytes.len() {
            break;
        }
        let body = &stream_bytes[pos + hdr_len..pos + box_len];
        match &fourcc {
            b"moov" => {
                let parsed = parse_init_moov_codec_info(body)?;
                codec_arc = Some(Arc::new(parsed.codec_info.clone()));
                track_map = Some(parsed);
            }
            b"moof" => {
                pending_moof = Some(body);
            }
            b"mdat" => {
                if let (Some(moof_body), Some(tm), Some(ca)) =
                    (pending_moof.take(), track_map.as_ref(), codec_arc.as_ref())
                {
                    out.extend(demux_moof_mdat_packets(
                        moof_body,
                        body,
                        tm,
                        ca,
                        session_epoch,
                        now_ms,
                    ));
                }
            }
            _ => {}
        }
        pos += box_len;
    }

    let codec = track_map
        .map(|t| t.codec_info)
        .ok_or_else(|| AppError::BadGateway("Không tìm thấy box moov trong luồng fMP4".into()))?;
    Ok((codec, out))
}

fn parse_box_header(buf: &[u8], pos: usize) -> Result<(usize, usize, [u8; 4]), AppError> {
    if pos + 8 > buf.len() {
        return Err(AppError::BadGateway("Thiếu header box MP4".into()));
    }
    let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]);
    let fourcc = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
    if size32 == 1 {
        if pos + 16 > buf.len() {
            return Err(AppError::BadGateway("Thiếu extended box size MP4".into()));
        }
        let total = u64::from_be_bytes([
            buf[pos + 8],
            buf[pos + 9],
            buf[pos + 10],
            buf[pos + 11],
            buf[pos + 12],
            buf[pos + 13],
            buf[pos + 14],
            buf[pos + 15],
        ]) as usize;
        if total < 16 {
            return Err(AppError::BadGateway("Extended box size < 16".into()));
        }
        Ok((total, 16, fourcc))
    } else if size32 == 0 {
        Ok((buf.len() - pos, 8, fourcc))
    } else if size32 >= 8 {
        Ok((size32 as usize, 8, fourcc))
    } else {
        Err(AppError::BadGateway("Box size < 8".into()))
    }
}

fn find_child_box<'a>(parent_body: &'a [u8], target: &[u8; 4]) -> Option<&'a [u8]> {
    let mut pos = 0usize;
    while pos + 8 <= parent_body.len() {
        let Ok((box_len, hdr_len, fourcc)) = parse_box_header(parent_body, pos) else {
            break;
        };
        if pos + box_len > parent_body.len() {
            break;
        }
        if &fourcc == target {
            return Some(&parent_body[pos + hdr_len..pos + box_len]);
        }
        pos += box_len;
    }
    None
}

fn iter_child_boxes(parent_body: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= parent_body.len() {
        let Ok((box_len, hdr_len, fourcc)) = parse_box_header(parent_body, pos) else {
            break;
        };
        if pos + box_len > parent_body.len() {
            break;
        }
        out.push((fourcc, &parent_body[pos + hdr_len..pos + box_len]));
        pos += box_len;
    }
    out
}

pub fn parse_init_moov_codec_info(moov_body: &[u8]) -> Result<FfmpegTrackMap, AppError> {
    let mut video_track_id: Option<u32> = None;
    let mut video_timescale = 90_000u32;
    let mut video_codec = VideoCodecType::H264;
    let mut video_sample_entry = Vec::new();
    let mut width = 0u32;
    let mut height = 0u32;

    let mut audio_track_id: Option<u32> = None;
    let mut audio_timescale = 8_000u32;
    let mut audio_codec: Option<AudioCodecType> = None;
    let mut audio_channels = 1u16;
    let mut audio_sample_entry: Option<Vec<u8>> = None;

    for (fourcc, trak_body) in iter_child_boxes(moov_body) {
        if &fourcc != b"trak" {
            continue;
        }
        let Some(tkhd) = find_child_box(trak_body, b"tkhd") else {
            continue;
        };
        let (track_id, tkhd_w, tkhd_h) = parse_tkhd_info(tkhd);
        let Some(mdia) = find_child_box(trak_body, b"mdia") else {
            continue;
        };
        let timescale = find_child_box(mdia, b"mdhd")
            .and_then(parse_mdhd_timescale)
            .unwrap_or(90_000);
        let handler = find_child_box(mdia, b"hdlr")
            .filter(|h| h.len() >= 12)
            .map(|h| [h[8], h[9], h[10], h[11]]);
        let stsd_entry = find_child_box(mdia, b"minf")
            .and_then(|m| find_child_box(m, b"stbl"))
            .and_then(|s| find_child_box(s, b"stsd"))
            .and_then(extract_first_stsd_entry);

        match handler.as_ref() {
            Some(b"vide") if video_track_id.is_none() => {
                if let Some((entry_fourcc, entry_box)) = stsd_entry {
                    video_track_id = Some(track_id);
                    video_timescale = timescale.max(1);
                    video_codec = match &entry_fourcc {
                        b"hvc1" | b"hev1" => VideoCodecType::H265,
                        _ => VideoCodecType::H264,
                    };
                    if entry_box.len() >= 36 {
                        let ew = u16::from_be_bytes([entry_box[32], entry_box[33]]) as u32;
                        let eh = u16::from_be_bytes([entry_box[34], entry_box[35]]) as u32;
                        width = if ew > 0 { ew } else { tkhd_w };
                        height = if eh > 0 { eh } else { tkhd_h };
                    } else {
                        width = tkhd_w;
                        height = tkhd_h;
                    }
                    video_sample_entry = entry_box.to_vec();
                }
            }
            Some(b"soun") if audio_track_id.is_none() => {
                if let Some((entry_fourcc, entry_box)) = stsd_entry {
                    let kind = match &entry_fourcc {
                        b"mp4a" => Some(AudioCodecType::Aac),
                        b"Opus" => Some(AudioCodecType::Opus),
                        b"alaw" => Some(AudioCodecType::Pcma),
                        b"ulaw" => Some(AudioCodecType::Pcmu),
                        _ => None,
                    };
                    if let Some(ac) = kind {
                        audio_track_id = Some(track_id);
                        let (ch, sr) = parse_audio_sample_entry_meta(entry_box, timescale);
                        audio_channels = ch.max(1);
                        audio_timescale = sr.max(8_000);
                        audio_codec = Some(ac);
                        audio_sample_entry = Some(entry_box.to_vec());
                    }
                }
            }
            _ => {}
        }
    }

    let video_track_id = video_track_id.ok_or_else(|| {
        AppError::BadGateway("ffmpeg_fallback moov không chứa track video H.264/H.265".into())
    })?;

    let mut fp = Vec::with_capacity(video_sample_entry.len() + 16);
    fp.extend_from_slice(video_codec.as_str().as_bytes());
    fp.push(b':');
    fp.extend_from_slice(&video_sample_entry);
    fp.extend_from_slice(&width.to_be_bytes());
    fp.extend_from_slice(&height.to_be_bytes());

    let codec_info = StreamCodecInfo {
        video_codec,
        width,
        height,
        fps: 25,
        video_sample_entry,
        pixel_aspect_ratio: None,
        param_fingerprint: fp,
        audio_codec,
        audio_sample_rate: if audio_track_id.is_some() {
            audio_timescale
        } else {
            0
        },
        audio_channels: if audio_track_id.is_some() {
            audio_channels
        } else {
            0
        },
        audio_sample_entry,
    };

    Ok(FfmpegTrackMap {
        video_track_id,
        video_timescale,
        audio_track_id,
        audio_timescale,
        codec_info,
    })
}

fn parse_tkhd_info(tkhd: &[u8]) -> (u32, u32, u32) {
    if tkhd.len() < 84 {
        return (1, 0, 0);
    }
    let version = tkhd[0];
    let (track_id, wh_off) = if version == 1 && tkhd.len() >= 96 {
        let tid = u32::from_be_bytes([tkhd[20], tkhd[21], tkhd[22], tkhd[23]]);
        (tid, 88)
    } else {
        let tid = u32::from_be_bytes([tkhd[12], tkhd[13], tkhd[14], tkhd[15]]);
        (tid, 76)
    };
    let w = if wh_off + 8 <= tkhd.len() {
        u32::from_be_bytes([
            tkhd[wh_off],
            tkhd[wh_off + 1],
            tkhd[wh_off + 2],
            tkhd[wh_off + 3],
        ]) >> 16
    } else {
        0
    };
    let h = if wh_off + 8 <= tkhd.len() {
        u32::from_be_bytes([
            tkhd[wh_off + 4],
            tkhd[wh_off + 5],
            tkhd[wh_off + 6],
            tkhd[wh_off + 7],
        ]) >> 16
    } else {
        0
    };
    (track_id, w, h)
}

fn parse_mdhd_timescale(mdhd: &[u8]) -> Option<u32> {
    if mdhd.len() < 16 {
        return None;
    }
    let version = mdhd[0];
    let off = if version == 1 { 20 } else { 12 };
    if off + 4 > mdhd.len() {
        return None;
    }
    Some(u32::from_be_bytes([
        mdhd[off],
        mdhd[off + 1],
        mdhd[off + 2],
        mdhd[off + 3],
    ]))
}

fn extract_first_stsd_entry(stsd_body: &[u8]) -> Option<([u8; 4], &[u8])> {
    if stsd_body.len() < 16 {
        return None;
    }
    let entry_count = u32::from_be_bytes([stsd_body[4], stsd_body[5], stsd_body[6], stsd_body[7]]);
    if entry_count == 0 {
        return None;
    }
    let entry_size =
        u32::from_be_bytes([stsd_body[8], stsd_body[9], stsd_body[10], stsd_body[11]]) as usize;
    if entry_size < 8 || 8 + entry_size > stsd_body.len() {
        return None;
    }
    let fourcc = [stsd_body[12], stsd_body[13], stsd_body[14], stsd_body[15]];
    Some((fourcc, &stsd_body[8..8 + entry_size]))
}

fn parse_audio_sample_entry_meta(entry_box: &[u8], fallback_sr: u32) -> (u16, u32) {
    if entry_box.len() < 36 {
        return (1, fallback_sr);
    }
    let channels = u16::from_be_bytes([entry_box[24], entry_box[25]]);
    let sr_fixed = u32::from_be_bytes([entry_box[32], entry_box[33], entry_box[34], entry_box[35]]);
    let sr = sr_fixed >> 16;
    (channels.max(1), if sr > 0 { sr } else { fallback_sr })
}

pub fn demux_moof_mdat_packets(
    moof_body: &[u8],
    mdat_payload: &[u8],
    tracks: &FfmpegTrackMap,
    codec: &Arc<StreamCodecInfo>,
    session_epoch: u64,
    wall_clock_ms: i64,
) -> Vec<Arc<MediaPacket>> {
    let mut packets = Vec::new();
    let moof_total_size = moof_body.len() + 8;
    let mdat_header_size = 8usize;
    let mut sequential_cursor = 0usize;

    for (fourcc, traf_body) in iter_child_boxes(moof_body) {
        if &fourcc != b"traf" {
            continue;
        }
        let Some(tfhd) = find_child_box(traf_body, b"tfhd") else {
            continue;
        };
        let Some(trun) = find_child_box(traf_body, b"trun") else {
            continue;
        };
        if tfhd.len() < 8 {
            continue;
        }
        let tfhd_flags = u32::from_be_bytes([0, tfhd[1], tfhd[2], tfhd[3]]);
        let track_id = u32::from_be_bytes([tfhd[4], tfhd[5], tfhd[6], tfhd[7]]);
        let mut tfhd_pos = 8usize;
        if tfhd_flags & 0x000001 != 0 {
            tfhd_pos += 8;
        }
        if tfhd_flags & 0x000002 != 0 {
            tfhd_pos += 4;
        }
        let default_duration = if tfhd_flags & 0x000008 != 0 && tfhd_pos + 4 <= tfhd.len() {
            let v = u32::from_be_bytes([
                tfhd[tfhd_pos],
                tfhd[tfhd_pos + 1],
                tfhd[tfhd_pos + 2],
                tfhd[tfhd_pos + 3],
            ]);
            tfhd_pos += 4;
            v
        } else {
            0
        };
        let default_size = if tfhd_flags & 0x000010 != 0 && tfhd_pos + 4 <= tfhd.len() {
            let v = u32::from_be_bytes([
                tfhd[tfhd_pos],
                tfhd[tfhd_pos + 1],
                tfhd[tfhd_pos + 2],
                tfhd[tfhd_pos + 3],
            ]);
            tfhd_pos += 4;
            v
        } else {
            0
        };
        let default_flags = if tfhd_flags & 0x000020 != 0 && tfhd_pos + 4 <= tfhd.len() {
            u32::from_be_bytes([
                tfhd[tfhd_pos],
                tfhd[tfhd_pos + 1],
                tfhd[tfhd_pos + 2],
                tfhd[tfhd_pos + 3],
            ])
        } else {
            0
        };

        let is_video = track_id == tracks.video_track_id;
        let is_audio = tracks.audio_track_id == Some(track_id);
        if !is_video && !is_audio {
            continue;
        }

        let base_decode_time = find_child_box(traf_body, b"tfdt")
            .and_then(|tfdt| {
                if tfdt.len() < 8 {
                    return None;
                }
                if tfdt[0] == 1 && tfdt.len() >= 12 {
                    Some(u64::from_be_bytes([
                        tfdt[4], tfdt[5], tfdt[6], tfdt[7], tfdt[8], tfdt[9], tfdt[10], tfdt[11],
                    ]))
                } else {
                    Some(u64::from(u32::from_be_bytes([
                        tfdt[4], tfdt[5], tfdt[6], tfdt[7],
                    ])))
                }
            })
            .unwrap_or(0);

        if trun.len() < 8 {
            continue;
        }
        let trun_flags = u32::from_be_bytes([0, trun[1], trun[2], trun[3]]);
        let sample_count = u32::from_be_bytes([trun[4], trun[5], trun[6], trun[7]]) as usize;
        let mut trun_pos = 8usize;

        let mut payload_pos = if trun_flags & 0x000001 != 0 && trun_pos + 4 <= trun.len() {
            let data_offset = i32::from_be_bytes([
                trun[trun_pos],
                trun[trun_pos + 1],
                trun[trun_pos + 2],
                trun[trun_pos + 3],
            ]);
            trun_pos += 4;
            let rel = (data_offset as isize) - (moof_total_size + mdat_header_size) as isize;
            if rel >= 0 && (rel as usize) <= mdat_payload.len() {
                rel as usize
            } else {
                sequential_cursor
            }
        } else {
            sequential_cursor
        };

        let first_sample_flags = if trun_flags & 0x000004 != 0 && trun_pos + 4 <= trun.len() {
            let v = u32::from_be_bytes([
                trun[trun_pos],
                trun[trun_pos + 1],
                trun[trun_pos + 2],
                trun[trun_pos + 3],
            ]);
            trun_pos += 4;
            Some(v)
        } else {
            None
        };

        let has_dur = trun_flags & 0x000100 != 0;
        let has_size = trun_flags & 0x000200 != 0;
        let has_flags = trun_flags & 0x000400 != 0;
        let has_cto = trun_flags & 0x000800 != 0;

        // Coalesce per-sample G.711 entries from `-f mov` into clean 160-byte (20ms) packets
        // instead of emitting 8,000 tiny 1-byte `Arc<MediaPacket>` objects per second.
        if is_audio
            && matches!(
                tracks.codec_info.audio_codec,
                Some(AudioCodecType::Pcma | AudioCodecType::Pcmu)
            )
            && !has_size
            && default_size > 0
            && default_size <= 4
        {
            let avail = mdat_payload.len().saturating_sub(payload_pos);
            let total_bytes = sample_count
                .checked_mul(default_size as usize)
                .map_or(avail, |n| n.min(avail));
            let Some(slice) = payload_pos
                .checked_add(total_bytes)
                .and_then(|end| mdat_payload.get(payload_pos..end))
            else {
                continue;
            };
            let mut dts_raw = base_decode_time;
            for chunk in slice.chunks(160) {
                if chunk.is_empty() {
                    continue;
                }
                let samples = (chunk.len() / usize::from(tracks.codec_info.audio_channels.max(1)))
                    .max(1) as u32;
                let pts_90k = ((dts_raw as i128 * VIDEO_TIMESCALE_90K as i128)
                    / i128::from(tracks.audio_timescale.max(1)))
                    as i64;
                packets.push(Arc::new(MediaPacket {
                    track: PacketTrack::Audio,
                    is_keyframe: true,
                    pts_90k,
                    dts_90k: pts_90k,
                    duration_90k: samples,
                    wall_clock_ms,
                    session_epoch,
                    rtp_loss: 0,
                    data: Bytes::copy_from_slice(chunk),
                    codec_info: Some(codec.clone()),
                }));
                dts_raw = dts_raw.saturating_add(u64::from(samples));
            }
            payload_pos = payload_pos.saturating_add(total_bytes);
            sequential_cursor = payload_pos;
            continue;
        }

        let per_sample_bytes = (usize::from(has_dur) * 4)
            + (usize::from(has_size) * 4)
            + (usize::from(has_flags) * 4)
            + (usize::from(has_cto) * 4);
        let max_samples = if let Some(max_entries) = trun
            .len()
            .saturating_sub(trun_pos)
            .checked_div(per_sample_bytes)
        {
            sample_count.min(max_entries)
        } else if let Some(max_mdat) = mdat_payload
            .len()
            .saturating_sub(payload_pos)
            .checked_div(default_size as usize)
        {
            sample_count.min(max_mdat.saturating_add(1))
        } else {
            0
        };

        let mut dts_raw = base_decode_time;
        for idx in 0..max_samples {
            if payload_pos >= mdat_payload.len() {
                break;
            }
            let dur_raw = if has_dur && trun_pos + 4 <= trun.len() {
                let v = u32::from_be_bytes([
                    trun[trun_pos],
                    trun[trun_pos + 1],
                    trun[trun_pos + 2],
                    trun[trun_pos + 3],
                ]);
                trun_pos += 4;
                v
            } else {
                default_duration
            };
            let size = if has_size && trun_pos + 4 <= trun.len() {
                let v = u32::from_be_bytes([
                    trun[trun_pos],
                    trun[trun_pos + 1],
                    trun[trun_pos + 2],
                    trun[trun_pos + 3],
                ]) as usize;
                trun_pos += 4;
                v
            } else {
                default_size as usize
            };
            let sample_flags = if has_flags && trun_pos + 4 <= trun.len() {
                let v = u32::from_be_bytes([
                    trun[trun_pos],
                    trun[trun_pos + 1],
                    trun[trun_pos + 2],
                    trun[trun_pos + 3],
                ]);
                trun_pos += 4;
                v
            } else if idx == 0 {
                first_sample_flags.unwrap_or(default_flags)
            } else {
                default_flags
            };
            let cto_raw = if has_cto && trun_pos + 4 <= trun.len() {
                let v = i32::from_be_bytes([
                    trun[trun_pos],
                    trun[trun_pos + 1],
                    trun[trun_pos + 2],
                    trun[trun_pos + 3],
                ]);
                trun_pos += 4;
                v
            } else {
                0
            };

            if size == 0 {
                if !has_size {
                    break;
                }
                dts_raw = dts_raw.saturating_add(u64::from(dur_raw));
                continue;
            }
            let Some(end_pos) = payload_pos.checked_add(size) else {
                break;
            };
            let Some(raw_slice) = mdat_payload.get(payload_pos..end_pos) else {
                dts_raw = dts_raw.saturating_add(u64::from(dur_raw));
                continue;
            };
            let sample_bytes = Bytes::copy_from_slice(raw_slice);
            payload_pos = end_pos;

            if is_video {
                let ts_scale = u64::from(tracks.video_timescale.max(1));
                let dts_90k =
                    ((dts_raw as u128 * VIDEO_TIMESCALE_90K as u128) / ts_scale as u128) as i64;
                let pts_raw = (dts_raw as i64).saturating_add(i64::from(cto_raw));
                let pts_90k =
                    ((pts_raw as i128 * VIDEO_TIMESCALE_90K as i128) / ts_scale as i128) as i64;
                let dur_90k = if dur_raw > 0 {
                    (((u64::from(dur_raw) as u128 * VIDEO_TIMESCALE_90K as u128) / ts_scale as u128)
                        as u32)
                        .max(1)
                } else {
                    3_600
                };
                // ISO/IEC 14496-12: sample_is_non_sync_sample is bit 16 (0x0001_0000).
                let is_keyframe =
                    (sample_flags & 0x0001_0000) == 0 && (idx == 0 || sample_flags != 0);
                packets.push(Arc::new(MediaPacket {
                    track: PacketTrack::Video,
                    is_keyframe,
                    pts_90k,
                    dts_90k,
                    duration_90k: dur_90k,
                    wall_clock_ms,
                    session_epoch,
                    rtp_loss: 0,
                    data: sample_bytes,
                    codec_info: Some(codec.clone()),
                }));
            } else {
                let dur_samples = if dur_raw > 0 {
                    dur_raw
                } else {
                    match tracks.codec_info.audio_codec {
                        Some(AudioCodecType::Pcma | AudioCodecType::Pcmu) => size as u32,
                        _ => 1024,
                    }
                };
                let pts_90k = ((dts_raw as i128 * VIDEO_TIMESCALE_90K as i128)
                    / i128::from(tracks.audio_timescale.max(1)))
                    as i64;
                packets.push(Arc::new(MediaPacket {
                    track: PacketTrack::Audio,
                    is_keyframe: true,
                    pts_90k,
                    dts_90k: pts_90k,
                    duration_90k: dur_samples,
                    wall_clock_ms,
                    session_epoch,
                    rtp_loss: 0,
                    data: sample_bytes,
                    codec_info: Some(codec.clone()),
                }));
            }
            dts_raw = dts_raw.saturating_add(u64::from(dur_raw));
        }
        sequential_cursor = payload_pos;
    }

    packets
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::io::AsyncWriteExt;

    use super::{
        FfmpegTrackMap, MAX_STDERR_TAIL_BYTES, demux_moof_mdat_packets, drain_stderr_tail,
    };
    use crate::modules::ingest::media_packet::{AudioCodecType, StreamCodecInfo, VideoCodecType};

    #[tokio::test]
    async fn stderr_drain_prevents_pipe_deadlock_and_bounds_tail() {
        let (mut tx, rx) = tokio::io::duplex(512);
        let drain_task = tokio::spawn(drain_stderr_tail(rx));
        let payload = vec![b'X'; MAX_STDERR_TAIL_BYTES * 3];
        tx.write_all(&payload).await.unwrap();
        tx.write_all(b"TAIL_MARKER").await.unwrap();
        drop(tx);

        let tail = drain_task.await.unwrap();
        assert_eq!(tail.len(), MAX_STDERR_TAIL_BYTES);
        assert!(tail.ends_with("TAIL_MARKER"));
    }

    #[test]
    fn demux_moof_mdat_rejects_crafted_overflowing_trun_sizes_without_panic() {
        let codec = Arc::new(StreamCodecInfo {
            video_codec: VideoCodecType::H264,
            width: 640,
            height: 480,
            fps: 25,
            video_sample_entry: Vec::new(),
            pixel_aspect_ratio: None,
            param_fingerprint: b"h264-pcma-craft".to_vec(),
            audio_codec: Some(AudioCodecType::Pcma),
            audio_sample_rate: 8_000,
            audio_channels: 1,
            audio_sample_entry: None,
        });
        let tracks = FfmpegTrackMap {
            video_track_id: 1,
            video_timescale: 90_000,
            audio_track_id: Some(2),
            audio_timescale: 8_000,
            codec_info: (*codec).clone(),
        };

        // Crafted trun for video (track 1) with sample_count=1 and size=u32::MAX,
        // plus audio (track 2) G.711 coalescing with sample_count=u32::MAX, default_size=4.
        let mut moof_body = Vec::new();
        // Video traf (size=44): tfhd(20: default_size=u32::MAX) + trun(16: sample_count=0xFFFF_FFFF)
        let mut v_traf = Vec::new();
        v_traf.extend_from_slice(&20u32.to_be_bytes());
        v_traf.extend_from_slice(b"tfhd");
        v_traf.extend_from_slice(&0x0000_0010u32.to_be_bytes()); // default-sample-size-present
        v_traf.extend_from_slice(&1u32.to_be_bytes()); // track_id = 1
        v_traf.extend_from_slice(&u32::MAX.to_be_bytes()); // default_size = u32::MAX
        v_traf.extend_from_slice(&16u32.to_be_bytes());
        v_traf.extend_from_slice(b"trun");
        v_traf.extend_from_slice(&0u32.to_be_bytes());
        v_traf.extend_from_slice(&u32::MAX.to_be_bytes()); // sample_count = u32::MAX
        moof_body.extend_from_slice(&((8 + v_traf.len()) as u32).to_be_bytes());
        moof_body.extend_from_slice(b"traf");
        moof_body.extend_from_slice(&v_traf);

        // Audio traf (track 2) with sample_count=u32::MAX and default_size=4
        let mut a_traf = Vec::new();
        a_traf.extend_from_slice(&20u32.to_be_bytes());
        a_traf.extend_from_slice(b"tfhd");
        a_traf.extend_from_slice(&0x0000_0010u32.to_be_bytes());
        a_traf.extend_from_slice(&2u32.to_be_bytes());
        a_traf.extend_from_slice(&4u32.to_be_bytes());
        a_traf.extend_from_slice(&16u32.to_be_bytes());
        a_traf.extend_from_slice(b"trun");
        a_traf.extend_from_slice(&0u32.to_be_bytes());
        a_traf.extend_from_slice(&u32::MAX.to_be_bytes());
        moof_body.extend_from_slice(&((8 + a_traf.len()) as u32).to_be_bytes());
        moof_body.extend_from_slice(b"traf");
        moof_body.extend_from_slice(&a_traf);

        let mdat_payload = vec![0xD5u8; 32];
        let pkts = demux_moof_mdat_packets(&moof_body, &mdat_payload, &tracks, &codec, 1, 1000);
        // Video sample_count loop safely rejects overflowing size and audio coalescing caps cleanly to 32 bytes
        assert_eq!(pkts.len(), 1);
        assert_eq!(pkts[0].data.len(), 32);
    }
}
