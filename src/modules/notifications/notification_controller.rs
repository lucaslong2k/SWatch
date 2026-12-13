use axum::Json;
use axum::extract::{Path, State};
use serde_json::{Value, json};

use crate::app_state::AppState;
use crate::extensions::notifier_trait::DispatchAlertPayload;
use crate::middlewares::auth_guard::AuthUser;
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::unix_now_ms;

use super::alert_rule_service::{
    AlertRuleDto, CreateAlertRuleRequest, CreateChannelRequest, NotificationChannelDto,
    UpdateAlertRuleRequest, UpdateChannelRequest, create_alert_rule, create_channel,
    delete_alert_rule, delete_channel, get_channel_decrypted, list_alert_rules, list_channels,
    update_alert_rule, update_channel,
};
use super::notification_dispatcher::deliver_to_single_channel;

fn ensure_operator_or_admin(user: &AuthUser) -> Result<(), AppError> {
    if !user.is_operator_or_admin() {
        return Err(AppError::Forbidden(
            "Chỉ admin hoặc operator mới có quyền quản lý thông báo và luật cảnh báo".into(),
        ));
    }
    Ok(())
}

fn synthetic_test_jpeg() -> Vec<u8> {
    let mut rgb = vec![16u8; 32 * 32 * 3];
    for p in rgb.as_chunks_mut::<3>().0 {
        p[1] = 160; // green indicator tile
    }
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, 85);
    let _ = enc.encode(&rgb, 32, 32, jpeg_encoder::ColorType::Rgb);
    out
}

pub async fn handle_list_channels(
    State(state): State<AppState>,
    user: AuthUser,
) -> Result<Json<Vec<NotificationChannelDto>>, AppError> {
    ensure_operator_or_admin(&user)?;
    Ok(Json(list_channels(&state)?))
}

pub async fn handle_create_channel(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreateChannelRequest>,
) -> Result<Json<NotificationChannelDto>, AppError> {
    ensure_operator_or_admin(&user)?;
    Ok(Json(create_channel(&state, &user, req).await?))
}

pub async fn handle_update_channel(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<UpdateChannelRequest>,
) -> Result<Json<NotificationChannelDto>, AppError> {
    ensure_operator_or_admin(&user)?;
    Ok(Json(update_channel(&state, &user, id, req).await?))
}

pub async fn handle_delete_channel(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    ensure_operator_or_admin(&user)?;
    delete_channel(&state, &user, id).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn handle_test_channel(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    ensure_operator_or_admin(&user)?;
    let chan = get_channel_decrypted(&state, id)?;
    let now_ms = unix_now_ms();
    let alert = DispatchAlertPayload {
        camera_id: 0,
        camera_name: "SWatch Test Camera".to_string(),
        title: format!("Kiểm thử kênh {}", chan.name),
        message: "Tin nhắn thử nghiệm từ SWatch NVR v1.0".to_string(),
        snapshot_path: None,
        clip_path: None,
        timestamp_ms: now_ms,
    };
    let snap = if chan.attach_snapshot {
        Some(synthetic_test_jpeg())
    } else {
        None
    };

    let started = std::time::Instant::now();
    deliver_to_single_channel(&chan, &alert, snap.as_deref(), None).await?;
    let latency_ms = started.elapsed().as_millis() as u64;
    Ok(Json(json!({
        "ok": true,
        "latency_ms": latency_ms,
        "detail": format!("Gửi thử tới {} thành công", chan.logical_type),
        "detail_key": "notifTestChannelSent",
        "detail_params": {
            "channel": chan.logical_type,
        },
    })))
}

pub async fn handle_list_rules(
    State(state): State<AppState>,
    user: AuthUser,
) -> Result<Json<Vec<AlertRuleDto>>, AppError> {
    ensure_operator_or_admin(&user)?;
    Ok(Json(list_alert_rules(&state)?))
}

pub async fn handle_create_rule(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreateAlertRuleRequest>,
) -> Result<Json<AlertRuleDto>, AppError> {
    ensure_operator_or_admin(&user)?;
    Ok(Json(create_alert_rule(&state, &user, req).await?))
}

pub async fn handle_update_rule(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<UpdateAlertRuleRequest>,
) -> Result<Json<AlertRuleDto>, AppError> {
    ensure_operator_or_admin(&user)?;
    Ok(Json(update_alert_rule(&state, &user, id, req).await?))
}

pub async fn handle_delete_rule(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    ensure_operator_or_admin(&user)?;
    delete_alert_rule(&state, &user, id).await?;
    Ok(Json(json!({ "ok": true })))
}
