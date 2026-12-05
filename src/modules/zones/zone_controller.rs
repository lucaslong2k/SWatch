use axum::Json;
use axum::extract::{Path, State};

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::utils::api_response::{ApiResponse, ApiResult};

use super::zone_service::{
    CreateZoneRequest, UpdateZoneRequest, ZoneDto, create_camera_zone, delete_zone,
    lookup_zone_camera_id, query_camera_zones, update_zone,
};

pub async fn handle_list_zones(
    State(state): State<AppState>,
    user: AuthUser,
    Path(camera_id): Path<i64>,
) -> ApiResult<Vec<ZoneDto>> {
    authorize_camera_action(&state.pool, &user, camera_id, CameraAction::ViewLive)?;
    let zones = query_camera_zones(&state, camera_id)?;
    Ok(ApiResponse::ok(zones, "OK"))
}

pub async fn handle_create_zone(
    State(state): State<AppState>,
    user: AuthUser,
    Path(camera_id): Path<i64>,
    Json(req): Json<CreateZoneRequest>,
) -> ApiResult<ZoneDto> {
    authorize_camera_action(&state.pool, &user, camera_id, CameraAction::Configure)?;
    let zone = create_camera_zone(&state, &user, camera_id, req).await?;
    Ok(ApiResponse::ok(zone, "Đã tạo vùng cấu hình"))
}

pub async fn handle_update_zone(
    State(state): State<AppState>,
    user: AuthUser,
    Path(zone_id): Path<i64>,
    Json(req): Json<UpdateZoneRequest>,
) -> ApiResult<ZoneDto> {
    let camera_id = lookup_zone_camera_id(&state.pool, zone_id)?;
    authorize_camera_action(&state.pool, &user, camera_id, CameraAction::Configure)?;
    let zone = update_zone(&state, &user, zone_id, req).await?;
    Ok(ApiResponse::ok(zone, "Đã cập nhật vùng cấu hình"))
}

pub async fn handle_delete_zone(
    State(state): State<AppState>,
    user: AuthUser,
    Path(zone_id): Path<i64>,
) -> ApiResult<()> {
    let camera_id = lookup_zone_camera_id(&state.pool, zone_id)?;
    authorize_camera_action(&state.pool, &user, camera_id, CameraAction::Configure)?;
    delete_zone(&state, &user, zone_id).await?;
    Ok(ApiResponse::ok((), "Đã xóa vùng cấu hình"))
}
