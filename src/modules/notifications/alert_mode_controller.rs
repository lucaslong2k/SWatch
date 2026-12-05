use axum::Json;
use axum::extract::State;
use serde::Deserialize;

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::utils::api_response::{ApiResponse, ApiResult, AppError};

use super::alert_mode_service::{
    AlertModeStateDto, read_alert_mode_state, set_alert_mode, snooze_alerts,
};

#[derive(Debug, Deserialize)]
pub struct UpdateAlertModeRequest {
    pub alert_mode: String,
}

#[derive(Debug, Deserialize)]
pub struct SnoozeAlertsRequest {
    #[serde(alias = "duration_mins")]
    pub duration_minutes: i64,
}

pub async fn handle_get_alert_mode(
    State(state): State<AppState>,
    _user: AuthUser,
) -> ApiResult<AlertModeStateDto> {
    let dto = read_alert_mode_state(&state)?;
    Ok(ApiResponse::ok(dto, "OK"))
}

pub async fn handle_update_alert_mode(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<UpdateAlertModeRequest>,
) -> ApiResult<AlertModeStateDto> {
    if !user.is_operator_or_admin() {
        return Err(AppError::Forbidden(
            "Chỉ admin hoặc operator mới có quyền đổi chế độ cảnh báo".into(),
        ));
    }
    let dto = set_alert_mode(&state, &user, &req.alert_mode).await?;
    Ok(ApiResponse::ok(dto, "Đã cập nhật chế độ cảnh báo"))
}

pub async fn handle_snooze_alerts(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<SnoozeAlertsRequest>,
) -> ApiResult<AlertModeStateDto> {
    if !user.is_operator_or_admin() {
        return Err(AppError::Forbidden(
            "Chỉ admin hoặc operator mới có quyền tạm tắt cảnh báo".into(),
        ));
    }
    let dto = snooze_alerts(&state, &user, req.duration_minutes).await?;
    Ok(ApiResponse::ok(
        dto,
        if req.duration_minutes == 0 {
            "Đã hủy tạm tắt cảnh báo"
        } else {
            "Đã tạm tắt cảnh báo"
        },
    ))
}
