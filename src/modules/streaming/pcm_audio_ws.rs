use std::time::Duration;

use axum::{
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use bytes::Bytes;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::modules::cameras::camera_service::subscribe_camera_stream;
use crate::modules::ingest::media_packet::{AudioCodecType, PacketTrack};
use crate::utils::api_response::AppError;
use crate::utils::g711_decoder::{decode_alaw_to_pcm16_le, decode_ulaw_to_pcm16_le};

use super::mse_ws_handler::StreamQuery;
use super::pcm_chunk_accumulator::PcmChunkAccumulator;

const WS_PING_INTERVAL_SECS: u64 = 20;

/// Dedicated WebSocket channel serving decoded 16-bit LE linear PCM (`8kHz`/`16kHz`+) for G.711
/// cameras (`PCMA` / `PCMU`) so Chromium/Safari MSE `SourceBuffer` never touches unsupported G.711.
pub async fn handle_audio_pcm_websocket(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<StreamQuery>,
    auth: AuthUser,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewLive)?;
    let stream_req = query.stream.as_deref().unwrap_or("main");
    let sub = subscribe_camera_stream(&state, camera_id, stream_req).await?;

    Ok(ws.on_upgrade(move |socket| async move {
        serve_audio_pcm_socket(socket, sub).await;
    }))
}

async fn send_audio_config(
    socket: &mut WebSocket,
    sample_rate: u32,
    channels: u16,
    source_codec: &str,
) -> bool {
    let meta = json!({
        "type": "audio_config",
        "sample_rate": sample_rate.max(8_000),
        "channels": channels.max(1),
        "format": "pcm_s16le",
        "source_codec": source_codec,
    });
    socket
        .send(Message::Text(meta.to_string().into()))
        .await
        .is_ok()
}

async fn serve_audio_pcm_socket(
    mut socket: WebSocket,
    sub: crate::modules::cameras::camera_service::LiveStreamSubscription,
) {
    let _viewer_guard = sub.viewer_guard;
    let mut rx = sub.rx;
    let mut last_sent_sig: Option<(u32, u16, Option<AudioCodecType>)> = None;
    let mut initial_rate = 8_000u32;
    let mut initial_ch = 1u16;

    if let Some(ref c) = sub.codec {
        let rate = c.audio_sample_rate.max(8_000);
        let ch = c.audio_channels.max(1);
        initial_rate = rate;
        initial_ch = ch;
        let source_codec = c
            .audio_codec
            .as_ref()
            .map(|a| a.as_str())
            .unwrap_or("none");
        if !send_audio_config(&mut socket, rate, ch, source_codec).await {
            return;
        }
        last_sent_sig = Some((rate, ch, c.audio_codec.clone()));
    }

    let mut accumulator = PcmChunkAccumulator::new(initial_rate, initial_ch);
    let mut ping_interval = tokio::time::interval(Duration::from_secs(WS_PING_INTERVAL_SECS));
    ping_interval.tick().await;

    loop {
        tokio::select! {
            _ = ping_interval.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
            _ = async {
                match accumulator.flush_deadline() {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                if let Some(chunk) = accumulator.flush()
                    && socket.send(Message::Binary(chunk)).await.is_err()
                {
                    break;
                }
            }
            pkt_res = rx.recv() => {
                match pkt_res {
                    Ok(pkt) => {
                        if pkt.track != PacketTrack::Audio {
                            continue;
                        }
                        let Some(ref codec) = pkt.codec_info else {
                            continue;
                        };
                        let rate = codec.audio_sample_rate.max(8_000);
                        let ch = codec.audio_channels.max(1);
                        let sig = (rate, ch, codec.audio_codec.clone());
                        if last_sent_sig.as_ref() != Some(&sig) {
                            if let Some(pending) = accumulator.flush()
                                && socket.send(Message::Binary(pending)).await.is_err()
                            {
                                break;
                            }
                            let src = codec
                                .audio_codec
                                .as_ref()
                                .map(|a| a.as_str())
                                .unwrap_or("none");
                            if !send_audio_config(&mut socket, rate, ch, src).await {
                                break;
                            }
                            accumulator.reconfigure(rate, ch);
                            last_sent_sig = Some(sig);
                        }
                        let pcm = match codec.audio_codec {
                            Some(AudioCodecType::Pcma) => decode_alaw_to_pcm16_le(&pkt.data),
                            Some(AudioCodecType::Pcmu) => decode_ulaw_to_pcm16_le(&pkt.data),
                            _ => continue,
                        };
                        if let Some(chunk) = accumulator.push_pcm(&pcm, tokio::time::Instant::now())
                            && socket.send(Message::Binary(chunk)).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        if let Some(pending) = accumulator.flush()
                            && socket.send(Message::Binary(pending)).await.is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    Err(RecvError::Closed) => {
                        if let Some(pending) = accumulator.flush() {
                            let _ = socket.send(Message::Binary(pending)).await;
                        }
                        break;
                    }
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
