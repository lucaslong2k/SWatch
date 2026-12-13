use std::time::Duration;

use axum::{
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::modules::cameras::camera_service::{LiveStreamSubscription, subscribe_camera_stream};
use crate::modules::ingest::media_packet::{PacketTrack, StreamCodecInfo};
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::unix_now_ms;

use super::fmp4_live_muxer::{Fmp4LiveMuxer, mse_audio_mode, mse_mime_codec_string};

const WS_PING_INTERVAL_SECS: u64 = 20;
const PTS_RESET_THRESHOLD_90K: i64 = 90_000 * 5;

/// Steady-state MSE low-latency fragment batch size (5 video frames ~= 200 ms @ 25 FPS),
/// cutting browser main-thread `appendBuffer`/`updateend` wakeups by ~2.5x while keeping
/// instant startup at the initial keyframe and immediate flush at every keyframe boundary.
pub const MSE_LOW_LATENCY_BATCH_FRAMES: usize = 5;

#[derive(Debug, Deserialize)]
pub struct StreamQuery {
    pub stream: Option<String>,
}

pub async fn handle_mse_websocket(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<StreamQuery>,
    auth: AuthUser,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewLive)?;
    let stream_req = query.stream.as_deref().unwrap_or("main");
    let sub = subscribe_camera_stream(&state, camera_id, stream_req).await?;

    Ok(ws.on_upgrade(move |socket| serve_mse_socket(socket, sub)))
}

async fn wait_for_initial_codec(
    socket: &mut WebSocket,
    rx: &mut tokio::sync::broadcast::Receiver<
        std::sync::Arc<crate::modules::ingest::media_packet::MediaPacket>,
    >,
    placeholder: Option<StreamCodecInfo>,
) -> Option<StreamCodecInfo> {
    let _ = socket
        .send(Message::Text(
            json!({ "type": "status", "status": "connecting" })
                .to_string()
                .into(),
        ))
        .await;

    let wait_secs = if placeholder.is_some() { 3 } else { 12 };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_secs);
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return placeholder,
            recv = rx.recv() => match recv {
                Ok(pkt) => {
                    if let Some(ref c) = pkt.codec_info
                        && !c.video_sample_entry.is_empty()
                    {
                        return Some(c.as_ref().clone());
                    }
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return placeholder,
            },
            client_msg = socket.recv() => match client_msg {
                None | Some(Ok(Message::Close(_))) | Some(Err(_)) => return None,
                Some(Ok(Message::Ping(p))) => {
                    let _ = socket.send(Message::Pong(p)).await;
                }
                Some(Ok(_)) => {}
            }
        }
    }
}

async fn send_init_bundle(
    socket: &mut WebSocket,
    muxer: &Fmp4LiveMuxer,
    stream_kind: &str,
    requested_stream: &str,
    fallback_to_main: bool,
) -> bool {
    let codec = muxer.codec();
    let meta = json!({
        "type": "init",
        "mime": mse_mime_codec_string(codec),
        "video_codec": codec.video_codec.as_str(),
        "audio_codec": codec.audio_codec.as_ref().map(|a| a.as_str()),
        "audio_mode": mse_audio_mode(codec),
        "audio_sample_rate": codec.audio_sample_rate,
        "audio_channels": codec.audio_channels,
        "width": codec.width,
        "height": codec.height,
        "fps": codec.fps,
        "stream": stream_kind,
        "requested_stream": requested_stream,
        "fallback_to_main": fallback_to_main,
        "timestamp_ms": unix_now_ms(),
    });
    if socket
        .send(Message::Text(meta.to_string().into()))
        .await
        .is_err()
    {
        return false;
    }
    socket
        .send(Message::Binary(muxer.init_segment()))
        .await
        .is_ok()
}

async fn serve_mse_socket(mut socket: WebSocket, sub: LiveStreamSubscription) {
    let LiveStreamSubscription {
        mut rx,
        latest_gop: prerecord_gop,
        codec: initial_opt,
        viewer_guard: _viewer_guard,
        stream_kind,
        requested_stream,
        fallback_to_main,
        ..
    } = sub;

    let codec = match initial_opt {
        Some(c) if !c.video_sample_entry.is_empty() => c,
        placeholder => {
            let Some(c) = wait_for_initial_codec(&mut socket, &mut rx, placeholder).await else {
                let _ = socket
                    .send(Message::Text(
                        json!({ "type": "error", "message": "Stream codec timeout" })
                            .to_string()
                            .into(),
                    ))
                    .await;
                return;
            };
            c
        }
    };

    serve_mse_loop(
        socket,
        rx,
        prerecord_gop,
        codec,
        &stream_kind,
        &requested_stream,
        fallback_to_main,
    )
    .await;
}

async fn serve_mse_loop(
    mut socket: WebSocket,
    mut rx: tokio::sync::broadcast::Receiver<
        std::sync::Arc<crate::modules::ingest::media_packet::MediaPacket>,
    >,
    prerecord_gop: Vec<std::sync::Arc<crate::modules::ingest::media_packet::MediaPacket>>,
    initial_codec: StreamCodecInfo,
    stream_kind: &str,
    requested_stream: &str,
    fallback_to_main: bool,
) {
    let mut muxer = Fmp4LiveMuxer::new(initial_codec.clone());
    let mut active_fingerprint = initial_codec.param_fingerprint.clone();

    if !send_init_bundle(
        &mut socket,
        &muxer,
        stream_kind,
        requested_stream,
        fallback_to_main,
    )
    .await
    {
        return;
    }

    let mut last_sent_video_pts: Option<i64> = None;
    let mut last_sent_audio_pts: Option<i64> = None;
    let mut active_epoch: Option<u64> = None;
    let mut first_fragment_sent = false;
    for pkt in &prerecord_gop {
        if let Some((frag, _)) = muxer.push_packet_gop(pkt) {
            if socket.send(Message::Binary(frag)).await.is_err() {
                return;
            }
            first_fragment_sent = true;
        }
        active_epoch = Some(pkt.session_epoch);
        if pkt.track == PacketTrack::Video {
            last_sent_video_pts = Some(pkt.pts_90k);
        } else {
            last_sent_audio_pts = Some(pkt.pts_90k);
        }
    }
    if let Some((frag, _)) = muxer.flush() {
        if socket.send(Message::Binary(frag)).await.is_err() {
            return;
        }
        first_fragment_sent = true;
    }

    let mut awaiting_keyframe = last_sent_video_pts.is_none();
    let mut ping_interval = tokio::time::interval(Duration::from_secs(WS_PING_INTERVAL_SECS));
    ping_interval.tick().await;

    loop {
        tokio::select! {
            _ = ping_interval.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
            pkt_res = rx.recv() => {
                match pkt_res {
                    Ok(pkt) => {
                        let epoch_changed = active_epoch.is_some_and(|e| e != pkt.session_epoch);
                        let pts_reset = pkt.track == PacketTrack::Video
                            && last_sent_video_pts
                                .is_some_and(|prev| prev.saturating_sub(pkt.pts_90k) > PTS_RESET_THRESHOLD_90K);

                        if epoch_changed || pts_reset {
                            muxer.discard_pending_for_resync();
                            last_sent_video_pts = None;
                            last_sent_audio_pts = None;
                            active_epoch = Some(pkt.session_epoch);
                            awaiting_keyframe = true;
                        } else if active_epoch.is_none() {
                            active_epoch = Some(pkt.session_epoch);
                        }

                        if let Some(prev_pts) = last_sent_video_pts
                            && pkt.track == PacketTrack::Video
                            && pkt.pts_90k <= prev_pts
                        {
                            continue;
                        }
                        if let Some(prev_apts) = last_sent_audio_pts
                            && pkt.track == PacketTrack::Audio
                            && pkt.pts_90k <= prev_apts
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
                            if let Some((tail, _)) = muxer.flush()
                                && socket.send(Message::Binary(tail)).await.is_err()
                            {
                                break;
                            }
                            muxer.switch_codec_seamless(c.as_ref().clone());
                            active_fingerprint = c.param_fingerprint.clone();
                            if !send_init_bundle(&mut socket, &muxer, stream_kind, requested_stream, fallback_to_main).await {
                                break;
                            }
                        }

                        if pkt.track == PacketTrack::Video {
                            last_sent_video_pts = Some(pkt.pts_90k);
                        } else {
                            last_sent_audio_pts = Some(pkt.pts_90k);
                        }
                        let batch_frames = if !first_fragment_sent
                            && pkt.track == PacketTrack::Video
                            && pkt.is_keyframe
                        {
                            1
                        } else {
                            MSE_LOW_LATENCY_BATCH_FRAMES
                        };
                        if let Some((frag, _)) = muxer.push_packet_low_latency(&pkt, batch_frames) {
                            first_fragment_sent = true;
                            if socket.send(Message::Binary(frag)).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        muxer.discard_pending_for_resync();
                        last_sent_video_pts = None;
                        last_sent_audio_pts = None;
                        awaiting_keyframe = true;
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            client_msg = socket.recv() => {
                match client_msg {
                    None | Some(Ok(Message::Close(_))) | Some(Err(_)) => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}
