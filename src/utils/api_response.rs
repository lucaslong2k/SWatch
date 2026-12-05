use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use super::crypto_helper::redact_url_credentials;

pub const MUST_CHANGE_PASSWORD_CODE: &str = "MUST_CHANGE_PASSWORD";
pub const STORAGE_PERMISSION_REQUIRED_CODE: &str = "STORAGE_PERMISSION_REQUIRED";

#[derive(Debug, Serialize)]
pub struct ApiResponse<T: Serialize> {
    pub success: bool,
    pub data: Option<T>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_command: Option<String>,
}

impl<T: Serialize> ApiResponse<T> {
    pub fn ok(data: T, message: &str) -> Json<Self> {
        Json(Self {
            success: true,
            data: Some(data),
            message: message.to_string(),
            code: None,
            error: None,
            grant_command: None,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{message}")]
    StoragePermissionRequired {
        message: String,
        grant_command: String,
    },
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Unprocessable(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    TooManyRequests(String),
    #[error("{0}")]
    BadGateway(String),
    #[error("{0}")]
    ServiceUnavailable(String),
    #[error("{0}")]
    MustChangePassword(String),
    #[error("{0}")]
    LockBusy(String),
    #[error("{0}")]
    Internal(String),
}

impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        AppError::Internal(format!("Lỗi cơ sở dữ liệu: {err}"))
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        AppError::Internal(format!("Lỗi I/O hệ thống: {err}"))
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let mut code: Option<&'static str> = None;
        let mut error: Option<String> = None;
        let mut grant_command: Option<String> = None;
        let (status, message) = match &self {
            AppError::BadRequest(m) => (StatusCode::BAD_REQUEST, m.clone()),
            AppError::Unauthorized(m) => (StatusCode::UNAUTHORIZED, m.clone()),
            AppError::Forbidden(m) => (StatusCode::FORBIDDEN, m.clone()),
            AppError::MustChangePassword(m) => {
                code = Some(MUST_CHANGE_PASSWORD_CODE);
                (StatusCode::FORBIDDEN, m.clone())
            }
            AppError::StoragePermissionRequired {
                message: m,
                grant_command: cmd,
            } => {
                code = Some(STORAGE_PERMISSION_REQUIRED_CODE);
                error = Some(m.clone());
                grant_command = Some(cmd.clone());
                (StatusCode::FORBIDDEN, m.clone())
            }
            AppError::NotFound(m) => (StatusCode::NOT_FOUND, m.clone()),
            AppError::Unprocessable(m) => (StatusCode::UNPROCESSABLE_ENTITY, m.clone()),
            AppError::Conflict(m) => (StatusCode::CONFLICT, m.clone()),
            AppError::TooManyRequests(m) => (StatusCode::TOO_MANY_REQUESTS, m.clone()),
            AppError::BadGateway(m) => (StatusCode::BAD_GATEWAY, m.clone()),
            AppError::ServiceUnavailable(m) => (StatusCode::SERVICE_UNAVAILABLE, m.clone()),
            AppError::LockBusy(m) => (StatusCode::LOCKED, m.clone()),
            AppError::Internal(m) => {
                tracing::error!("internal error: {}", redact_url_credentials(m));
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Lỗi hệ thống nội bộ".to_string(),
                )
            }
        };
        let body = ApiResponse::<()> {
            success: false,
            data: None,
            message,
            code,
            error,
            grant_command,
        };
        (status, Json(body)).into_response()
    }
}

pub type ApiResult<T> = Result<Json<ApiResponse<T>>, AppError>;
