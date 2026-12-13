use axum::{
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::modules::ingest::go2rtc_bridge::forward_backchannel_audio;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::decrypt_secret;
use crate::utils::g711_decoder::{encode_pcm16_le_to_alaw, encode_pcm16_le_to_ulaw};
use crate::utils::time_formatter::unix_now_ms;

use super::rtsp_backchannel_client::RtspOnvifBackchannelClient;

#[derive(Debug, Clone)]
pub struct BackchannelLockEntry {
    pub holder_id: String,
    pub username: String,
    pub started_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct CameraBackchannelCap {
    pub has_two_way_audio: bool,
    pub ingest_engine: String,
    pub default_codec: String,
    pub main_rtsp_url: String,
    pub username: String,
    pub password: String,
}

fn load_backchannel_capability(
    state: &AppState,
    camera_id: i64,
) -> Result<CameraBackchannelCap, AppError> {
    let row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT has_two_way_audio, ingest_engine, main_rtsp_url, username, password_enc \
             FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? == 1,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("Không tìm thấy camera #{camera_id}")))
    })?;
    let password = decrypt_secret(&state.master_enc_key, &row.4).unwrap_or_default();
    Ok(CameraBackchannelCap {
        has_two_way_audio: row.0,
        default_codec: if row.1 == "go2rtc" {
            "pcma".to_string()
        } else {
            "pcmu".to_string()
        },
        ingest_engine: row.1,
        main_rtsp_url: row.2,
        username: row.3,
        password,
    })
}

/// Checks whether a camera supports two-way audio and attempts to acquire the 1-speaker mutex.
pub async fn try_acquire_backchannel_lock(
    state: &AppState,
    camera_id: i64,
    username: &str,
) -> Result<(String, CameraBackchannelCap), AppError> {
    let cap = load_backchannel_capability(state, camera_id)?;
    if !cap.has_two_way_audio && cap.ingest_engine != "go2rtc" {
        return Err(AppError::Unprocessable(
            "Camera chưa bật hoặc không hỗ trợ đàm thoại 2 chiều (has_two_way_audio)".into(),
        ));
    }

    let holder_id = Uuid::new_v4().to_string();
    let mut locks = state.active_backchannels.lock().await;
    if let Some(existing) = locks.get(&camera_id) {
        return Err(AppError::Conflict(format!(
            "Loa camera đang được sử dụng bởi '{}' (mỗi camera tối đa 1 phiên đàm thoại)",
            existing.username
        )));
    }
    locks.insert(
        camera_id,
        BackchannelLockEntry {
            holder_id: holder_id.clone(),
            username: username.to_string(),
            started_at_ms: unix_now_ms(),
        },
    );
    Ok((holder_id, cap))
}

pub async fn release_backchannel_lock(state: &AppState, camera_id: i64, holder_id: &str) {
    let mut locks = state.active_backchannels.lock().await;
    if locks
        .get(&camera_id)
        .is_some_and(|e| e.holder_id == holder_id)
    {
        locks.remove(&camera_id);
    }
}

/// `WS /api/v1/streams/{id}/backchannel`
/// Accepts 8kHz mono PCM16LE binary chunks or JSON frames and encodes into G.711 PCMU/PCMA.
pub async fn handle_backchannel_ws(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    auth: AuthUser,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let can_speak = authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::Ptz)
        .is_ok()
        || authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::Configure).is_ok();
    if !can_speak {
        return Err(AppError::Forbidden(
            "Bạn cần quyền điều khiển PTZ hoặc cấu hình camera để đàm thoại 2 chiều".into(),
        ));
    }

    let (holder_id, cap) = try_acquire_backchannel_lock(&state, camera_id, &auth.username).await?;
    let state_c = state.clone();

    Ok(ws.on_upgrade(move |socket| async move {
        serve_backchannel_socket(socket, state_c, camera_id, holder_id, cap).await;
    }))
}

async fn serve_backchannel_socket(
    mut socket: WebSocket,
    state: AppState,
    camera_id: i64,
    holder_id: String,
    cap: CameraBackchannelCap,
) {
    let ready = json!({
        "type": "backchannel_ready",
        "camera_id": camera_id,
        "codec": cap.default_codec,
        "sample_rate": 8000,
        "ingest_engine": cap.ingest_engine,
    });
    if socket
        .send(Message::Text(ready.to_string().into()))
        .await
        .is_err()
    {
        release_backchannel_lock(&state, camera_id, &holder_id).await;
        return;
    }

    let mut rtsp_client: Option<RtspOnvifBackchannelClient> = None;
    let mut rtsp_failed_reason: Option<String> = None;

    while let Some(msg_res) = socket.recv().await {
        let Ok(msg) = msg_res else {
            break;
        };
        match msg {
            Message::Binary(pcm_le) => {
                if !forward_pcm_frame(
                    &mut socket,
                    &state,
                    camera_id,
                    &cap,
                    &cap.default_codec,
                    &pcm_le,
                    &mut rtsp_client,
                    &mut rtsp_failed_reason,
                )
                .await
                {
                    break;
                }
            }
            Message::Text(txt) => {
                if let Ok(val) = serde_json::from_str::<Value>(&txt)
                    && let Some(b64) = val.get("data_b64").and_then(|v| v.as_str())
                    && let Ok(pcm_le) = B64.decode(b64.trim())
                {
                    let codec = val
                        .get("codec")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&cap.default_codec);
                    if !forward_pcm_frame(
                        &mut socket,
                        &state,
                        camera_id,
                        &cap,
                        codec,
                        &pcm_le,
                        &mut rtsp_client,
                        &mut rtsp_failed_reason,
                    )
                    .await
                    {
                        break;
                    }
                }
            }
            Message::Ping(p) => {
                if socket.send(Message::Pong(p)).await.is_err() {
                    break;
                }
            }
            Message::Pong(_) => {}
            Message::Close(_) => break,
        }
    }

    if let Some(client) = rtsp_client {
        client.teardown().await;
    }
    release_backchannel_lock(&state, camera_id, &holder_id).await;
}

#[allow(clippy::too_many_arguments)]
async fn forward_pcm_frame(
    socket: &mut WebSocket,
    state: &AppState,
    camera_id: i64,
    cap: &CameraBackchannelCap,
    requested_codec: &str,
    pcm_le: &[u8],
    rtsp_client: &mut Option<RtspOnvifBackchannelClient>,
    rtsp_failed_reason: &mut Option<String>,
) -> bool {
    if cap.ingest_engine == "go2rtc" {
        let encoded = encode_for_camera(requested_codec, pcm_le);
        if !encoded.is_empty()
            && let Err(err) = forward_backchannel_audio(
                &state.pool,
                &state.master_enc_key,
                camera_id,
                requested_codec,
                &encoded,
            )
            .await
        {
            let err_msg = json!({
                "type": "backchannel_error",
                "code": "go2rtc_forward_failed",
                "detail": err.to_string(),
            });
            return socket
                .send(Message::Text(err_msg.to_string().into()))
                .await
                .is_ok();
        }
        let ack = json!({
            "type": "backchannel_ack",
            "codec": requested_codec,
            "bytes_pcm": pcm_le.len(),
            "bytes_g711": encoded.len(),
        });
        return socket
            .send(Message::Text(ack.to_string().into()))
            .await
            .is_ok();
    }

    // Direct Pure-Rust RTSP ONVIF backchannel (`www.onvif.org/ver20/backchannel`)
    if rtsp_client.is_none() && rtsp_failed_reason.is_none() {
        match RtspOnvifBackchannelClient::connect(&cap.main_rtsp_url, &cap.username, &cap.password)
            .await
        {
            Ok(client) => *rtsp_client = Some(client),
            Err(err) => *rtsp_failed_reason = Some(err.to_string()),
        }
    }

    if let Some(client) = rtsp_client.as_mut() {
        let active_codec = client.codec_name();
        let encoded = encode_for_camera(active_codec, pcm_le);
        if !encoded.is_empty()
            && let Err(err) = client.send_g711_audio(&encoded).await
        {
            *rtsp_failed_reason = Some(err.to_string());
            *rtsp_client = None;
            let err_msg = json!({
                "type": "backchannel_error",
                "code": "backchannel_tx_failed",
                "detail": err.to_string(),
            });
            return socket
                .send(Message::Text(err_msg.to_string().into()))
                .await
                .is_ok();
        }
        let ack = json!({
            "type": "backchannel_ack",
            "codec": active_codec,
            "bytes_pcm": pcm_le.len(),
            "bytes_g711": encoded.len(),
        });
        return socket
            .send(Message::Text(ack.to_string().into()))
            .await
            .is_ok();
    }

    let detail = rtsp_failed_reason
        .clone()
        .unwrap_or_else(|| "Camera không hỗ trợ ONVIF backchannel".to_string());
    let err_msg = json!({
        "type": "backchannel_error",
        "code": "backchannel_unsupported",
        "detail": detail,
    });
    socket
        .send(Message::Text(err_msg.to_string().into()))
        .await
        .is_ok()
}

fn encode_for_camera(codec: &str, pcm16_le: &[u8]) -> Vec<u8> {
    match codec.to_ascii_lowercase().as_str() {
        "pcma" | "alaw" => encode_pcm16_le_to_alaw(pcm16_le),
        _ => encode_pcm16_le_to_ulaw(pcm16_le),
    }
}
