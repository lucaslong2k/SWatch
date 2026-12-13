use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::Response,
};
use bytes::Bytes;
use futures_util::stream;
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::modules::cameras::camera_service::{LiveStreamSubscription, subscribe_camera_stream};
use crate::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo,
};
use crate::utils::api_response::AppError;

use super::fmp4_live_muxer::Fmp4LiveMuxer;

#[derive(Debug, Deserialize)]
pub struct LiveMp4Query {
    pub stream: Option<String>,
    pub audio: Option<String>,
    /// When `mse=1`, strips raw G.711 (`pcma`/`pcmu`) so browser MSE consumers cannot choke.
    pub mse: Option<u8>,
}

/// Builds an initial native-player fMP4 byte prefix (`ftyp + moov + mvex` + optional GOP `moof + mdat`)
/// keeping full original audio (`G.711 PCMA/PCMU`, `AAC`, `Opus`) when `include_audio` is true.
pub fn mux_live_fmp4_bootstrap(
    codec: &StreamCodecInfo,
    latest_gop: &[Arc<MediaPacket>],
    include_audio: bool,
) -> (Fmp4LiveMuxer, Vec<u8>) {
    mux_live_fmp4_bootstrap_with_policy(codec, latest_gop, include_audio, false)
}

fn mux_live_fmp4_bootstrap_with_policy(
    codec: &StreamCodecInfo,
    latest_gop: &[Arc<MediaPacket>],
    include_audio: bool,
    mse_mode: bool,
) -> (Fmp4LiveMuxer, Vec<u8>) {
    let mut muxer = Fmp4LiveMuxer::new_live_http(codec.clone(), include_audio, mse_mode);
    let init = muxer.init_segment();
    let mut prefix = Vec::with_capacity(init.len() + 65_536);
    prefix.extend_from_slice(&init);

    for pkt in latest_gop {
        if let Some((frag, _)) = muxer.push_packet_gop(pkt) {
            prefix.extend_from_slice(&frag);
        }
    }
    if let Some((tail, _)) = muxer.flush() {
        prefix.extend_from_slice(&tail);
    }

    (muxer, prefix)
}

async fn wait_for_native_codec(sub: &mut LiveStreamSubscription) -> Option<StreamCodecInfo> {
    if let Some(c) = sub.codec.clone() {
        return Some(c);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return None,
            recv = sub.rx.recv() => match recv {
                Ok(pkt) => {
                    if let Some(ref c) = pkt.codec_info {
                        return Some(c.as_ref().clone());
                    }
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            }
        }
    }
}

/// `GET /api/v1/streams/{id}/live.mp4?stream=sub|main&audio=1|0`
/// Zero-transcode HTTP chunked fMP4 stream tailored for native clients (`libmpv`/`media_kit`/`ffplay`).
/// Unlike Web MSE, retains native G.711 (`PCMA`/`PCMU`) alongside `AAC`/`Opus` in a single TCP stream.
pub async fn handle_live_fmp4_http(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<LiveMp4Query>,
    auth: AuthUser,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewLive)?;

    let stream_req = query.stream.as_deref().unwrap_or("sub");
    let include_audio = !matches!(query.audio.as_deref(), Some("0" | "false" | "no"));

    let mut sub = subscribe_camera_stream(&state, camera_id, stream_req).await?;
    let Some(codec) = wait_for_native_codec(&mut sub).await else {
        return Err(AppError::BadGateway(
            "Luồng camera đang kết nối hoặc chưa sẵn sàng dữ liệu codec".into(),
        ));
    };

    let gop = std::mem::take(&mut sub.latest_gop);
    let initial_epoch = gop.last().map(|p| p.session_epoch);
    let initial_video_pts = gop
        .iter()
        .rev()
        .find(|p| p.track == PacketTrack::Video)
        .map(|p| p.pts_90k);
    let initial_audio_pts = gop
        .iter()
        .rev()
        .find(|p| p.track == PacketTrack::Audio)
        .map(|p| p.pts_90k);
    let mse_mode = query.mse == Some(1);
    let strip_g711_for_mse = mse_mode
        && matches!(
            codec.audio_codec,
            Some(AudioCodecType::Pcma | AudioCodecType::Pcmu)
        );
    let (muxer, bootstrap) =
        mux_live_fmp4_bootstrap_with_policy(&codec, &gop, include_audio, mse_mode);
    let initial_fingerprint = codec.param_fingerprint.clone();

    const PTS_RESET_THRESHOLD_90K: i64 = 90_000 * 5;

    struct StreamState {
        muxer: Fmp4LiveMuxer,
        sub: LiveStreamSubscription,
        bootstrap: Option<Bytes>,
        active_epoch: Option<u64>,
        active_fingerprint: Vec<u8>,
        last_video_pts: Option<i64>,
        last_audio_pts: Option<i64>,
        awaiting_keyframe: bool,
    }

    let initial_state = StreamState {
        muxer,
        sub,
        bootstrap: if bootstrap.is_empty() {
            None
        } else {
            Some(Bytes::from(bootstrap))
        },
        active_epoch: initial_epoch,
        active_fingerprint: initial_fingerprint,
        last_video_pts: initial_video_pts,
        last_audio_pts: initial_audio_pts,
        awaiting_keyframe: false,
    };

    let chunk_stream = stream::unfold(initial_state, |mut st| async move {
        if let Some(prefix) = st.bootstrap.take() {
            return Some((Ok::<Bytes, std::io::Error>(prefix), st));
        }

        loop {
            match st.sub.rx.recv().await {
                Ok(pkt) => {
                    let epoch_changed = st.active_epoch.is_some_and(|e| e != pkt.session_epoch);
                    let pts_reset = pkt.track == PacketTrack::Video
                        && st.last_video_pts.is_some_and(|prev| {
                            prev.saturating_sub(pkt.pts_90k) > PTS_RESET_THRESHOLD_90K
                        });
                    if epoch_changed || pts_reset {
                        st.muxer.discard_pending_for_resync();
                        st.last_video_pts = None;
                        st.last_audio_pts = None;
                        st.active_epoch = Some(pkt.session_epoch);
                        st.awaiting_keyframe = true;
                    } else if st.active_epoch.is_none() {
                        st.active_epoch = Some(pkt.session_epoch);
                    }
                    if let Some(prev_v) = st.last_video_pts
                        && pkt.track == PacketTrack::Video
                        && pkt.pts_90k <= prev_v
                    {
                        continue;
                    }
                    if let Some(prev_a) = st.last_audio_pts
                        && pkt.track == PacketTrack::Audio
                        && pkt.pts_90k <= prev_a
                    {
                        continue;
                    }
                    if st.awaiting_keyframe {
                        if pkt.track != PacketTrack::Video || !pkt.is_keyframe {
                            continue;
                        }
                        st.awaiting_keyframe = false;
                    }
                    if pkt.track == PacketTrack::Video {
                        st.last_video_pts = Some(pkt.pts_90k);
                    } else {
                        st.last_audio_pts = Some(pkt.pts_90k);
                    }
                    if let Some(ref c) = pkt.codec_info
                        && !c.param_fingerprint.is_empty()
                        && c.param_fingerprint != st.active_fingerprint
                    {
                        let mut out = Vec::with_capacity(4096);
                        if let Some((tail, _)) = st.muxer.flush() {
                            out.extend_from_slice(&tail);
                        }
                        st.muxer.switch_codec_seamless(c.as_ref().clone());
                        st.active_fingerprint = c.param_fingerprint.clone();
                        let new_init = st.muxer.init_segment();
                        out.extend_from_slice(&new_init);
                        let batch = if pkt.track == PacketTrack::Video && pkt.is_keyframe {
                            1
                        } else {
                            4
                        };
                        if let Some((frag, _)) = st.muxer.push_packet_low_latency(&pkt, batch) {
                            out.extend_from_slice(&frag);
                        }
                        return Some((Ok(Bytes::from(out)), st));
                    }
                    if let Some((frag, _)) = st.muxer.push_packet_low_latency(&pkt, 4) {
                        return Some((Ok(frag), st));
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    st.muxer.discard_pending_for_resync();
                    st.last_video_pts = None;
                    st.last_audio_pts = None;
                    st.awaiting_keyframe = true;
                }
                Err(RecvError::Closed) => return None,
            }
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-accel-buffering", "no")
        .header("X-SWatch-Stream-Target", "native-player")
        .header(
            "X-SWatch-G711-Stripped",
            if strip_g711_for_mse { "1" } else { "0" },
        )
        .body(Body::from_stream(chunk_stream))
        .map_err(|e| AppError::Internal(format!("Lỗi khởi tạo live.mp4 response: {e}")))
}
