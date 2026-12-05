use axum::Json;
use axum::extract::{Path, State};
use serde_json::json;

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::utils::api_response::{ApiResponse, ApiResult, AppError};

use super::camera_service::{
    CameraDto, CreateCameraRequest, UpdateCameraRequest, UpdateScheduleRequest, create_camera,
    delete_camera, get_camera_detail, list_cameras, test_camera_onvif_events, trigger_time_sync,
    update_camera, update_camera_schedule,
};
use super::onvif_event_listener::OnvifEventsTestResultDto;
use super::ptz_service::{
    PtzGotoPresetRequest, PtzMoveRequest, PtzPresetDto, PtzSavePresetRequest, PtzStopRequest,
    ptz_continuous_move, ptz_get_presets, ptz_goto_preset, ptz_remove_preset, ptz_set_preset,
    ptz_stop,
};

fn ensure_operator_or_admin(user: &AuthUser) -> Result<(), AppError> {
    if !user.is_operator_or_admin() {
        return Err(AppError::Forbidden(
            "Chỉ admin hoặc operator mới có quyền thêm camera".into(),
        ));
    }
    Ok(())
}

pub async fn handle_list_cameras(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<Vec<CameraDto>> {
    let list = list_cameras(&state, &user).await?;
    Ok(ApiResponse::ok(list, "OK"))
}

pub async fn handle_create_camera(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreateCameraRequest>,
) -> ApiResult<CameraDto> {
    ensure_operator_or_admin(&user)?;
    let cam = create_camera(&state, &user, req).await?;
    Ok(ApiResponse::ok(cam, "Thêm camera thành công"))
}

pub async fn handle_get_camera(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<CameraDto> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::ViewLive)?;
    let cam = get_camera_detail(&state, id).await?;
    Ok(ApiResponse::ok(cam, "OK"))
}

pub async fn handle_update_camera(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<UpdateCameraRequest>,
) -> ApiResult<CameraDto> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Configure)?;
    let cam = update_camera(&state, &user, id, req).await?;
    Ok(ApiResponse::ok(cam, "Cập nhật camera thành công"))
}

pub async fn handle_delete_camera(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<()> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Configure)?;
    delete_camera(&state, &user, id).await?;
    Ok(ApiResponse::ok((), "Đã xóa camera"))
}

pub async fn handle_update_schedule(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<UpdateScheduleRequest>,
) -> ApiResult<CameraDto> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Configure)?;
    let cam = update_camera_schedule(&state, &user, id, req).await?;
    Ok(ApiResponse::ok(cam, "Đã cập nhật lịch ghi hình"))
}

pub async fn handle_sync_time(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<serde_json::Value> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Configure)?;
    let synced_at_ms = trigger_time_sync(&state, id).await?;
    Ok(ApiResponse::ok(
        json!({ "camera_id": id, "synced_at_ms": synced_at_ms }),
        "Đồng bộ giờ ONVIF (UTC) thành công",
    ))
}

pub async fn handle_test_onvif_events(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<OnvifEventsTestResultDto> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Configure)?;
    let res = test_camera_onvif_events(&state, id).await?;
    let msg = res.message.clone();
    Ok(ApiResponse::ok(res, &msg))
}

pub async fn handle_ptz_move(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<PtzMoveRequest>,
) -> ApiResult<()> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Ptz)?;
    ptz_continuous_move(&state, id, req).await?;
    Ok(ApiResponse::ok((), "OK"))
}

pub async fn handle_ptz_stop(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    body: Option<Json<PtzStopRequest>>,
) -> ApiResult<()> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Ptz)?;
    let req = body.map(|b| b.0).unwrap_or(PtzStopRequest {
        pan_tilt: Some(true),
        zoom: Some(true),
    });
    ptz_stop(&state, id, req).await?;
    Ok(ApiResponse::ok((), "Đã dừng PTZ"))
}

pub async fn handle_ptz_list_presets(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Vec<PtzPresetDto>> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Ptz)?;
    let list = ptz_get_presets(&state, id).await?;
    Ok(ApiResponse::ok(list, "OK"))
}

pub async fn handle_ptz_create_preset(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<PtzSavePresetRequest>,
) -> ApiResult<PtzPresetDto> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Ptz)?;
    let preset = ptz_set_preset(&state, &user, id, req).await?;
    Ok(ApiResponse::ok(preset, "Đã lưu điểm nhớ PTZ"))
}

pub async fn handle_ptz_goto_preset(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<PtzGotoPresetRequest>,
) -> ApiResult<()> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Ptz)?;
    ptz_goto_preset(&state, id, req).await?;
    Ok(ApiResponse::ok((), "Đã chuyển góc PTZ"))
}

pub async fn handle_ptz_delete_preset(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, token)): Path<(i64, String)>,
) -> ApiResult<()> {
    authorize_camera_action(&state.pool, &user, id, CameraAction::Ptz)?;
    ptz_remove_preset(&state, &user, id, &token).await?;
    Ok(ApiResponse::ok((), "Đã xóa điểm nhớ PTZ"))
}
