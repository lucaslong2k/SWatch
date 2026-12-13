use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use portable_atomic::{AtomicBool, AtomicI64, Ordering};
use tokio::sync::broadcast::error::RecvError;

use crate::app_state::AppState;
use crate::modules::cameras::camera_service::subscribe_camera_stream;
use crate::modules::ingest::media_packet::{PacketTrack, StreamCodecInfo};
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::unix_now_ms;

use super::fmp4_live_muxer::Fmp4LiveMuxer;

const MAX_HLS_SEGMENTS: usize = 6;
const HLS_IDLE_TIMEOUT_MS: i64 = 25_000;
const PTS_RESET_THRESHOLD_90K: i64 = 90_000 * 5;

#[derive(Debug, Clone)]
pub struct HlsSegment {
    pub seq: u32,
    pub filename: String,
    pub duration_secs: f64,
    pub data: Bytes,
}

pub struct HlsBufferInner {
    pub init_segment: Bytes,
    pub segments: VecDeque<HlsSegment>,
    pub next_seq: u32,
}

pub struct HlsStreamBuffer {
    pub inner: Mutex<HlsBufferInner>,
    pub last_access_ms: AtomicI64,
    pub stopped: AtomicBool,
}

impl HlsStreamBuffer {
    pub fn touch(&self) {
        self.last_access_ms.store(unix_now_ms(), Ordering::Relaxed);
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    pub fn push_segment(&self, data: Bytes, duration_secs: f64) {
        if let Ok(mut guard) = self.inner.lock() {
            let seq = guard.next_seq;
            guard.next_seq = guard.next_seq.saturating_add(1);
            let filename = format!("seg_{seq}.m4s");
            guard.segments.push_back(HlsSegment {
                seq,
                filename,
                duration_secs: duration_secs.clamp(0.1, 15.0),
                data,
            });
            while guard.segments.len() > MAX_HLS_SEGMENTS {
                guard.segments.pop_front();
            }
        }
    }

    pub fn set_init_segment(&self, init: Bytes) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.init_segment = init;
        }
    }
}

pub fn render_m3u8_playlist(
    target_duration_secs: u32,
    media_seq: u32,
    stream_kind: &str,
    segments: &[HlsSegment],
) -> String {
    let target = target_duration_secs.max(2);
    let mut out = String::with_capacity(512);
    out.push_str("#EXTM3U\n");
    out.push_str("#EXT-X-VERSION:7\n");
    out.push_str(&format!("#EXT-X-TARGETDURATION:{target}\n"));
    out.push_str(&format!("#EXT-X-MEDIA-SEQUENCE:{media_seq}\n"));
    out.push_str(&format!(
        "#EXT-X-MAP:URI=\"init.mp4?stream={stream_kind}\"\n"
    ));
    for seg in segments {
        out.push_str(&format!("#EXTINF:{:.3},\n", seg.duration_secs));
        out.push_str(&format!("{}?stream={stream_kind}\n", seg.filename));
    }
    out
}

pub async fn get_or_start_hls_buffer(
    state: &AppState,
    camera_id: i64,
    stream_req: &str,
) -> Result<(Arc<HlsStreamBuffer>, String), AppError> {
    let key_kind = if stream_req.eq_ignore_ascii_case("sub") {
        "sub".to_string()
    } else {
        "main".to_string()
    };

    {
        let map = state.hls_buffers.lock().await;
        if let Some(existing) = map.get(&(camera_id, key_kind.clone()))
            && !existing.is_stopped()
        {
            existing.touch();
            return Ok((Arc::clone(existing), key_kind));
        }
    }

    let sub = subscribe_camera_stream(state, camera_id, &key_kind).await?;
    let effective_kind = sub.stream_kind.clone();

    let buffer = Arc::new(HlsStreamBuffer {
        inner: Mutex::new(HlsBufferInner {
            init_segment: Bytes::new(),
            segments: VecDeque::with_capacity(MAX_HLS_SEGMENTS),
            next_seq: 1,
        }),
        last_access_ms: AtomicI64::new(unix_now_ms()),
        stopped: AtomicBool::new(false),
    });

    {
        let mut map = state.hls_buffers.lock().await;
        if let Some(existing) = map.get(&(camera_id, effective_kind.clone()))
            && !existing.is_stopped()
        {
            existing.touch();
            return Ok((Arc::clone(existing), effective_kind));
        }
        map.insert((camera_id, effective_kind.clone()), Arc::clone(&buffer));
    }

    let mut sub = sub;
    let initial_codec: Option<StreamCodecInfo> = sub.codec.take();
    if let Some(codec) = initial_codec {
        let mut muxer = Fmp4LiveMuxer::new(codec.clone());
        buffer.set_init_segment(muxer.init_segment());
        let mut last_pts = None;
        let mut last_audio_pts = None;
        for pkt in &sub.prerecord {
            if let Some((frag, dur)) = muxer.push_packet_gop(pkt) {
                buffer.push_segment(frag, dur);
            }
            if pkt.track == PacketTrack::Video {
                last_pts = Some(pkt.pts_90k);
            } else {
                last_audio_pts = Some(pkt.pts_90k);
            }
        }

        let buf_c = Arc::clone(&buffer);
        let state_c = state.clone();
        let kind_c = effective_kind.clone();
        tokio::spawn(async move {
            run_hls_follower(
                state_c,
                camera_id,
                kind_c,
                buf_c,
                sub,
                muxer,
                last_pts,
                last_audio_pts,
            )
            .await;
        });
    } else {
        let buf_c = Arc::clone(&buffer);
        let state_c = state.clone();
        let kind_c = effective_kind.clone();
        tokio::spawn(async move {
            wait_and_run_hls_follower(state_c, camera_id, kind_c, buf_c, sub).await;
        });
    }

    Ok((buffer, effective_kind))
}

async fn wait_and_run_hls_follower(
    state: AppState,
    camera_id: i64,
    kind: String,
    buf: Arc<HlsStreamBuffer>,
    mut sub: crate::modules::cameras::camera_service::LiveStreamSubscription,
) {
    let codec = loop {
        if unix_now_ms() - buf.last_access_ms.load(Ordering::Relaxed) > HLS_IDLE_TIMEOUT_MS {
            buf.stopped.store(true, Ordering::Relaxed);
            state.hls_buffers.lock().await.remove(&(camera_id, kind));
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(tokio::time::Duration::from_secs(2)) => {}
            res = sub.rx.recv() => match res {
                Ok(pkt) => {
                    if let Some(ref c) = pkt.codec_info {
                        break c.as_ref().clone();
                    }
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => {
                    buf.stopped.store(true, Ordering::Relaxed);
                    state.hls_buffers.lock().await.remove(&(camera_id, kind));
                    return;
                }
            }
        }
    };
    let muxer = Fmp4LiveMuxer::new(codec);
    buf.set_init_segment(muxer.init_segment());
    run_hls_follower(state, camera_id, kind, buf, sub, muxer, None, None).await;
}

#[allow(clippy::too_many_arguments)]
async fn run_hls_follower(
    state: AppState,
    camera_id: i64,
    kind: String,
    buf: Arc<HlsStreamBuffer>,
    mut sub: crate::modules::cameras::camera_service::LiveStreamSubscription,
    mut muxer: Fmp4LiveMuxer,
    mut last_pts: Option<i64>,
    mut last_audio_pts: Option<i64>,
) {
    let _viewer_guard = sub.viewer_guard;
    let mut active_fingerprint = muxer.codec().param_fingerprint.clone();
    let mut active_epoch: Option<u64> = None;
    let mut awaiting_keyframe = false;
    let mut idle_tick = tokio::time::interval(tokio::time::Duration::from_secs(5));

    loop {
        tokio::select! {
            _ = idle_tick.tick() => {
                if unix_now_ms() - buf.last_access_ms.load(Ordering::Relaxed) > HLS_IDLE_TIMEOUT_MS {
                    break;
                }
            }
            res = sub.rx.recv() => match res {
                Ok(pkt) => {
                    let epoch_changed = active_epoch.is_some_and(|e| e != pkt.session_epoch);
                    let pts_reset = pkt.track == PacketTrack::Video
                        && last_pts
                            .is_some_and(|prev| prev.saturating_sub(pkt.pts_90k) > PTS_RESET_THRESHOLD_90K);

                    if epoch_changed || pts_reset {
                        muxer.discard_pending_for_resync();
                        last_pts = None;
                        last_audio_pts = None;
                        active_epoch = Some(pkt.session_epoch);
                        awaiting_keyframe = true;
                    } else if active_epoch.is_none() {
                        active_epoch = Some(pkt.session_epoch);
                    }

                    if let Some(prev) = last_pts
                        && pkt.track == PacketTrack::Video
                        && pkt.pts_90k <= prev
                    {
                        continue;
                    }
                    if let Some(prev_a) = last_audio_pts
                        && pkt.track == PacketTrack::Audio
                        && pkt.pts_90k <= prev_a
                    {
                        continue;
                    }
                    if awaiting_keyframe {
                        if pkt.track != PacketTrack::Video || !pkt.is_keyframe {
                            continue;
                        }
                        awaiting_keyframe = false;
                    }
                    if let Some(ref c) = pkt.codec_info
                        && c.param_fingerprint != active_fingerprint
                    {
                        if let Some((tail, dur)) = muxer.flush() {
                            buf.push_segment(tail, dur);
                        }
                        muxer.switch_codec_seamless(c.as_ref().clone());
                        active_fingerprint = c.param_fingerprint.clone();
                        buf.set_init_segment(muxer.init_segment());
                    }
                    if pkt.track == PacketTrack::Video {
                        last_pts = Some(pkt.pts_90k);
                    } else {
                        last_audio_pts = Some(pkt.pts_90k);
                    }
                    if let Some((frag, dur)) = muxer.push_packet_gop(&pkt) {
                        buf.push_segment(frag, dur);
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    muxer.discard_pending_for_resync();
                    last_pts = None;
                    last_audio_pts = None;
                    awaiting_keyframe = true;
                }
                Err(RecvError::Closed) => break,
            }
        }
    }

    buf.stopped.store(true, Ordering::Relaxed);
    state.hls_buffers.lock().await.remove(&(camera_id, kind));
}

pub fn build_playlist_from_buffer(
    buf: &HlsStreamBuffer,
    stream_kind: &str,
) -> Result<String, AppError> {
    buf.touch();
    let guard = buf
        .inner
        .lock()
        .map_err(|_| AppError::Internal("HLS buffer poisoned".into()))?;
    let segs: Vec<HlsSegment> = guard.segments.iter().cloned().collect();
    let media_seq = segs.first().map(|s| s.seq).unwrap_or(1);
    let target_dur = segs
        .iter()
        .map(|s| s.duration_secs.ceil() as u32)
        .max()
        .unwrap_or(2)
        .max(2);
    Ok(render_m3u8_playlist(
        target_dur,
        media_seq,
        stream_kind,
        &segs,
    ))
}

pub fn read_hls_init(buf: &HlsStreamBuffer) -> Result<Bytes, AppError> {
    buf.touch();
    let guard = buf
        .inner
        .lock()
        .map_err(|_| AppError::Internal("HLS buffer poisoned".into()))?;
    if guard.init_segment.is_empty() {
        return Err(AppError::NotFound("HLS init segment not ready yet".into()));
    }
    Ok(guard.init_segment.clone())
}

pub fn read_hls_segment(buf: &HlsStreamBuffer, filename: &str) -> Result<Bytes, AppError> {
    buf.touch();
    let guard = buf
        .inner
        .lock()
        .map_err(|_| AppError::Internal("HLS buffer poisoned".into()))?;
    guard
        .segments
        .iter()
        .find(|s| s.filename == filename)
        .map(|s| s.data.clone())
        .ok_or_else(|| AppError::NotFound(format!("HLS segment {filename} expired or not found")))
}
