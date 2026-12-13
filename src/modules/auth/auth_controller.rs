use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::app_state::AppState;
use crate::middlewares::auth_guard::{AuthUser, SESSION_COOKIE_NAME, SubjectType};
use crate::middlewares::trusted_proxy_extractor::ClientContext;
use crate::utils::api_response::{ApiResponse, ApiResult, AppError};

use super::api_key_service::{
    ApiKeyDto, CreateApiKeyRequest, CreatedApiKeyDto, create_api_key, delete_api_key, list_api_keys,
};
use super::auth_service::{
    ChangePasswordRequest, LoginRequest, LoginResponseDto, MeResponseDto, change_own_password,
    get_me, login, refresh_session,
};
use super::stream_ticket_service::{
    CreateStreamTicketRequest, STREAM_TICKET_TTL_SECS, StreamTicketResponseDto,
};
use super::user_service::{
    CameraPermissionEntry, CreateUserRequest, UpdateCameraPermissionsRequest, UpdateUserRequest,
    UserDto, create_user, delete_user, get_camera_permissions, list_users,
    update_camera_permissions, update_user,
};

#[derive(Debug, Deserialize)]
pub struct PermissionQuery {
    pub subject_type: String,
    pub subject_id: i64,
}

fn ensure_admin(user: &AuthUser) -> Result<(), AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "Chỉ quản trị viên (admin) mới có quyền thực hiện thao tác này".into(),
        ));
    }
    Ok(())
}

fn build_session_response(res: LoginResponseDto, proto: &str, message: &str) -> Response {
    let secure_flag = if proto == "https" { "; Secure" } else { "" };
    let cookie = format!(
        "{SESSION_COOKIE_NAME}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age=86400{secure_flag}",
        res.token
    );
    let hint_cookie =
        format!("swatch_logged_in=1; SameSite=Strict; Path=/; Max-Age=86400{secure_flag}");
    let mut response = ApiResponse::ok(res, message).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, val);
    }
    if let Ok(val) = HeaderValue::from_str(&hint_cookie) {
        response.headers_mut().append(header::SET_COOKIE, val);
    }
    response
}

pub async fn handle_login(
    State(state): State<AppState>,
    client_ctx: ClientContext,
    Json(req): Json<LoginRequest>,
) -> Result<Response, AppError> {
    let res = login(&state, req, &client_ctx.client_ip).await?;
    Ok(build_session_response(
        res,
        &client_ctx.proto,
        "Đăng nhập thành công",
    ))
}

pub async fn handle_refresh(
    State(state): State<AppState>,
    client_ctx: ClientContext,
    user: AuthUser,
) -> Result<Response, AppError> {
    let res = refresh_session(&state, &user)?;
    Ok(build_session_response(
        res,
        &client_ctx.proto,
        "Làm mới phiên thành công",
    ))
}

pub async fn handle_logout(client_ctx: ClientContext) -> impl IntoResponse {
    let secure_flag = if client_ctx.proto == "https" {
        "; Secure"
    } else {
        ""
    };
    let mut response = ApiResponse::ok(serde_json::json!({}), "Đã đăng xuất").into_response();
    let clear = format!(
        "{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{secure_flag}"
    );
    let clear_hint = format!("swatch_logged_in=; SameSite=Strict; Path=/; Max-Age=0{secure_flag}");
    if let Ok(val) = HeaderValue::from_str(&clear) {
        response.headers_mut().append(header::SET_COOKIE, val);
    }
    if let Ok(val) = HeaderValue::from_str(&clear_hint) {
        response.headers_mut().append(header::SET_COOKIE, val);
    }
    response
}

pub async fn handle_me(State(state): State<AppState>, user: AuthUser) -> ApiResult<MeResponseDto> {
    let dto = get_me(&state, &user)?;
    Ok(ApiResponse::ok(dto, "OK"))
}

pub async fn handle_create_stream_ticket(
    State(state): State<AppState>,
    user: AuthUser,
    body: Option<Json<CreateStreamTicketRequest>>,
) -> ApiResult<StreamTicketResponseDto> {
    let scope_path_prefix = body.and_then(|Json(req)| req.scope_path_prefix);
    let api_key_id = (user.subject_type == SubjectType::ApiKey).then_some(user.subject_id);
    let (ticket, expires_at_ms) = state.stream_tickets.issue_ticket(
        user.user_id,
        &user.username,
        &user.role,
        api_key_id,
        scope_path_prefix,
    )?;
    Ok(ApiResponse::ok(
        StreamTicketResponseDto {
            ticket,
            expires_in_secs: STREAM_TICKET_TTL_SECS,
            expires_at_ms,
        },
        "OK",
    ))
}

pub async fn handle_change_password(
    State(state): State<AppState>,
    client_ctx: ClientContext,
    user: AuthUser,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Response, AppError> {
    let res = change_own_password(&state, &user, req).await?;
    Ok(build_session_response(
        res,
        &client_ctx.proto,
        "Đổi mật khẩu thành công",
    ))
}

pub async fn handle_list_users(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<Vec<UserDto>> {
    ensure_admin(&user)?;
    Ok(ApiResponse::ok(list_users(&state)?, "OK"))
}

pub async fn handle_create_user(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreateUserRequest>,
) -> ApiResult<UserDto> {
    ensure_admin(&user)?;
    let created = create_user(&state, &user, req).await?;
    Ok(ApiResponse::ok(created, "Tạo tài khoản thành công"))
}

pub async fn handle_update_user(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<UpdateUserRequest>,
) -> ApiResult<()> {
    ensure_admin(&user)?;
    update_user(&state, &user, id, req).await?;
    Ok(ApiResponse::ok((), "Cập nhật tài khoản thành công"))
}

pub async fn handle_delete_user(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<()> {
    ensure_admin(&user)?;
    delete_user(&state, &user, id).await?;
    Ok(ApiResponse::ok((), "Đã xóa tài khoản"))
}

pub async fn handle_list_api_keys(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<Vec<ApiKeyDto>> {
    ensure_admin(&user)?;
    Ok(ApiResponse::ok(list_api_keys(&state)?, "OK"))
}

pub async fn handle_create_api_key(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreateApiKeyRequest>,
) -> ApiResult<CreatedApiKeyDto> {
    ensure_admin(&user)?;
    let created = create_api_key(&state, &user, req).await?;
    Ok(ApiResponse::ok(created, "Tạo API Key thành công"))
}

pub async fn handle_delete_api_key(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<()> {
    ensure_admin(&user)?;
    delete_api_key(&state, &user, id).await?;
    Ok(ApiResponse::ok((), "Đã thu hồi API Key"))
}

pub async fn handle_get_camera_permissions(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<PermissionQuery>,
) -> ApiResult<Vec<CameraPermissionEntry>> {
    ensure_admin(&user)?;
    let perms = get_camera_permissions(&state, &q.subject_type, q.subject_id)?;
    Ok(ApiResponse::ok(perms, "OK"))
}

pub async fn handle_update_camera_permissions(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<UpdateCameraPermissionsRequest>,
) -> ApiResult<()> {
    ensure_admin(&user)?;
    update_camera_permissions(&state, &user, req).await?;
    Ok(ApiResponse::ok((), "Đã cập nhật phân quyền camera"))
}
