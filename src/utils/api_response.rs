use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Map, Value};

use super::crypto_helper::redact_url_credentials;

pub const MUST_CHANGE_PASSWORD_CODE: &str = "MUST_CHANGE_PASSWORD";
pub const STORAGE_PERMISSION_REQUIRED_CODE: &str = "STORAGE_PERMISSION_REQUIRED";

pub const ERR_BAD_REQUEST: &str = "ERR_BAD_REQUEST";
pub const ERR_UNAUTHORIZED: &str = "ERR_UNAUTHORIZED";
pub const ERR_FORBIDDEN: &str = "ERR_FORBIDDEN";
pub const ERR_NOT_FOUND: &str = "ERR_NOT_FOUND";
pub const ERR_UNPROCESSABLE: &str = "ERR_UNPROCESSABLE";
pub const ERR_CONFLICT: &str = "ERR_CONFLICT";
pub const ERR_TOO_MANY_REQUESTS: &str = "ERR_TOO_MANY_REQUESTS";
pub const ERR_BAD_GATEWAY: &str = "ERR_BAD_GATEWAY";
pub const ERR_SERVICE_UNAVAILABLE: &str = "ERR_SERVICE_UNAVAILABLE";
pub const ERR_LOCK_BUSY: &str = "ERR_LOCK_BUSY";
pub const ERR_INTERNAL: &str = "ERR_INTERNAL";

pub const ERR_AUTH_INVALID_CREDENTIALS: &str = "ERR_AUTH_INVALID_CREDENTIALS";
pub const ERR_AUTH_ACCOUNT_LOCKED: &str = "ERR_AUTH_ACCOUNT_LOCKED";
pub const ERR_AUTH_ACCOUNT_DISABLED: &str = "ERR_AUTH_ACCOUNT_DISABLED";
pub const ERR_AUTH_TOTP_REQUIRED: &str = "ERR_AUTH_TOTP_REQUIRED";
pub const ERR_AUTH_TOTP_INVALID: &str = "ERR_AUTH_TOTP_INVALID";
pub const ERR_AUTH_SESSION_EXPIRED: &str = "ERR_AUTH_SESSION_EXPIRED";
pub const ERR_AUTH_ADMIN_REQUIRED: &str = "ERR_AUTH_ADMIN_REQUIRED";
pub const ERR_AUTH_PERMISSION_DENIED: &str = "ERR_AUTH_PERMISSION_DENIED";
pub const ERR_USER_EXISTS: &str = "ERR_USER_EXISTS";
pub const ERR_USER_NOT_FOUND: &str = "ERR_USER_NOT_FOUND";
pub const ERR_PASSWORD_TOO_SHORT: &str = "ERR_PASSWORD_TOO_SHORT";
pub const ERR_RATE_LIMITED: &str = "ERR_RATE_LIMITED";

pub const ERR_SSRF_INVALID_HOST: &str = "ERR_SSRF_INVALID_HOST";
pub const ERR_SSRF_INVALID_RANGE: &str = "ERR_SSRF_INVALID_RANGE";
pub const ERR_SSRF_RANGE_TOO_LARGE: &str = "ERR_SSRF_RANGE_TOO_LARGE";
pub const ERR_SSRF_PUBLIC_IP_BLOCKED: &str = "ERR_SSRF_PUBLIC_IP_BLOCKED";
pub const ERR_SSRF_LOCAL_BLOCKED: &str = "ERR_SSRF_LOCAL_BLOCKED";
pub const ERR_SSRF_DNS_UNRESOLVED: &str = "ERR_SSRF_DNS_UNRESOLVED";
pub const ERR_PATH_TRAVERSAL: &str = "ERR_PATH_TRAVERSAL";
pub const ERR_STORAGE_PATH_INVALID: &str = "ERR_STORAGE_PATH_INVALID";

pub const ERR_CAMERA_NOT_FOUND: &str = "ERR_CAMERA_NOT_FOUND";
pub const ERR_CAMERA_INVALID_RTSP: &str = "ERR_CAMERA_INVALID_RTSP";
pub const ERR_CAMERA_NAME_REQUIRED: &str = "ERR_CAMERA_NAME_REQUIRED";
pub const ERR_CAMERA_AUTH_FAILED: &str = "ERR_CAMERA_AUTH_FAILED";
pub const ERR_PTZ_NOT_SUPPORTED: &str = "ERR_PTZ_NOT_SUPPORTED";
pub const ERR_ZONE_INVALID_POLYGON: &str = "ERR_ZONE_INVALID_POLYGON";

pub const ERR_STORAGE_NAME_REQUIRED: &str = "ERR_STORAGE_NAME_REQUIRED";
pub const ERR_STORAGE_IN_USE: &str = "ERR_STORAGE_IN_USE";
pub const ERR_STORAGE_NOT_FOUND: &str = "ERR_STORAGE_NOT_FOUND";
pub const ERR_STORAGE_FOLDER_NAME_INVALID: &str = "ERR_STORAGE_FOLDER_NAME_INVALID";
pub const ERR_STORAGE_DEVICE_DISCONNECTED: &str = "ERR_STORAGE_DEVICE_DISCONNECTED";
pub const ERR_RECORDING_NOT_FOUND: &str = "ERR_RECORDING_NOT_FOUND";

pub const ERR_SHARE_NOT_FOUND: &str = "ERR_SHARE_NOT_FOUND";
pub const ERR_SHARE_EXPIRED: &str = "ERR_SHARE_EXPIRED";
pub const ERR_PLUGIN_NOT_FOUND: &str = "ERR_PLUGIN_NOT_FOUND";
pub const ERR_CHANNEL_NOT_FOUND: &str = "ERR_CHANNEL_NOT_FOUND";
pub const ERR_RULE_NOT_FOUND: &str = "ERR_RULE_NOT_FOUND";
pub const ERR_UPDATE_LOCK_BUSY: &str = "ERR_UPDATE_LOCK_BUSY";
pub const ERR_UPDATE_CHECK_FAILED: &str = "ERR_UPDATE_CHECK_FAILED";

pub const ALL_API_ERROR_CODES: &[&str] = &[
    MUST_CHANGE_PASSWORD_CODE,
    STORAGE_PERMISSION_REQUIRED_CODE,
    ERR_BAD_REQUEST,
    ERR_UNAUTHORIZED,
    ERR_FORBIDDEN,
    ERR_NOT_FOUND,
    ERR_UNPROCESSABLE,
    ERR_CONFLICT,
    ERR_TOO_MANY_REQUESTS,
    ERR_BAD_GATEWAY,
    ERR_SERVICE_UNAVAILABLE,
    ERR_LOCK_BUSY,
    ERR_INTERNAL,
    ERR_AUTH_INVALID_CREDENTIALS,
    ERR_AUTH_ACCOUNT_LOCKED,
    ERR_AUTH_ACCOUNT_DISABLED,
    ERR_AUTH_TOTP_REQUIRED,
    ERR_AUTH_TOTP_INVALID,
    ERR_AUTH_SESSION_EXPIRED,
    ERR_AUTH_ADMIN_REQUIRED,
    ERR_AUTH_PERMISSION_DENIED,
    ERR_USER_EXISTS,
    ERR_USER_NOT_FOUND,
    ERR_PASSWORD_TOO_SHORT,
    ERR_RATE_LIMITED,
    ERR_SSRF_INVALID_HOST,
    ERR_SSRF_INVALID_RANGE,
    ERR_SSRF_RANGE_TOO_LARGE,
    ERR_SSRF_PUBLIC_IP_BLOCKED,
    ERR_SSRF_LOCAL_BLOCKED,
    ERR_SSRF_DNS_UNRESOLVED,
    ERR_PATH_TRAVERSAL,
    ERR_STORAGE_PATH_INVALID,
    ERR_CAMERA_NOT_FOUND,
    ERR_CAMERA_INVALID_RTSP,
    ERR_CAMERA_NAME_REQUIRED,
    ERR_CAMERA_AUTH_FAILED,
    ERR_PTZ_NOT_SUPPORTED,
    ERR_ZONE_INVALID_POLYGON,
    ERR_STORAGE_NAME_REQUIRED,
    ERR_STORAGE_IN_USE,
    ERR_STORAGE_NOT_FOUND,
    ERR_STORAGE_FOLDER_NAME_INVALID,
    ERR_STORAGE_DEVICE_DISCONNECTED,
    ERR_RECORDING_NOT_FOUND,
    ERR_SHARE_NOT_FOUND,
    ERR_SHARE_EXPIRED,
    ERR_PLUGIN_NOT_FOUND,
    ERR_CHANNEL_NOT_FOUND,
    ERR_RULE_NOT_FOUND,
    ERR_UPDATE_LOCK_BUSY,
    ERR_UPDATE_CHECK_FAILED,
];

#[derive(Debug, Serialize)]
pub struct ApiResponse<T: Serialize> {
    pub success: bool,
    pub data: Option<T>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Map<String, Value>>,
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
            params: None,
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
        path: String,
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
    #[error("{message}")]
    Coded {
        status: StatusCode,
        code: &'static str,
        params: Option<Map<String, Value>>,
        message: String,
    },
}

impl AppError {
    pub fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self::Coded {
            status,
            code,
            params: None,
            message: message.into(),
        }
    }

    pub fn coded_params(
        status: StatusCode,
        code: &'static str,
        params: Value,
        message: impl Into<String>,
    ) -> Self {
        let map = match params {
            Value::Object(m) => Some(m),
            _ => None,
        };
        Self::Coded {
            status,
            code,
            params: map,
            message: message.into(),
        }
    }

    /// Classifies every `AppError` into a stable HTTP status, machine-readable `code`,
    /// optional safe `params`, and backward-compatible fallback `message`.
    pub fn classify(&self) -> (StatusCode, &'static str, Option<Map<String, Value>>, String) {
        match self {
            AppError::Coded {
                status,
                code,
                params,
                message,
            } => (*status, *code, params.clone(), message.clone()),
            AppError::MustChangePassword(m) => (
                StatusCode::FORBIDDEN,
                MUST_CHANGE_PASSWORD_CODE,
                None,
                m.clone(),
            ),
            AppError::StoragePermissionRequired { message, path, .. } => {
                let mut params = Map::new();
                params.insert("path".to_string(), Value::String(path.clone()));
                (
                    StatusCode::FORBIDDEN,
                    STORAGE_PERMISSION_REQUIRED_CODE,
                    Some(params),
                    message.clone(),
                )
            }
            AppError::BadRequest(m) => {
                let (code, params) = classify_bad_request_message(m);
                (StatusCode::BAD_REQUEST, code, params, m.clone())
            }
            AppError::Unauthorized(m) => {
                let code = classify_unauthorized_message(m);
                (StatusCode::UNAUTHORIZED, code, None, m.clone())
            }
            AppError::Forbidden(m) => {
                let code = classify_forbidden_message(m);
                (StatusCode::FORBIDDEN, code, None, m.clone())
            }
            AppError::NotFound(m) => {
                let code = classify_not_found_message(m);
                (StatusCode::NOT_FOUND, code, None, m.clone())
            }
            AppError::Unprocessable(m) => {
                let (code, params) = classify_unprocessable_message(m);
                (StatusCode::UNPROCESSABLE_ENTITY, code, params, m.clone())
            }
            AppError::Conflict(m) => (StatusCode::CONFLICT, ERR_CONFLICT, None, m.clone()),
            AppError::TooManyRequests(m) => (
                StatusCode::TOO_MANY_REQUESTS,
                ERR_RATE_LIMITED,
                None,
                m.clone(),
            ),
            AppError::BadGateway(m) => {
                let code = classify_bad_gateway_message(m);
                (StatusCode::BAD_GATEWAY, code, None, m.clone())
            }
            AppError::ServiceUnavailable(m) => (
                StatusCode::SERVICE_UNAVAILABLE,
                ERR_SERVICE_UNAVAILABLE,
                None,
                m.clone(),
            ),
            AppError::LockBusy(m) => {
                let code = if m.to_lowercase().contains("cập nhật") {
                    ERR_UPDATE_LOCK_BUSY
                } else {
                    ERR_LOCK_BUSY
                };
                (StatusCode::LOCKED, code, None, m.clone())
            }
            AppError::Internal(m) => {
                tracing::error!("internal error: {}", redact_url_credentials(m));
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ERR_INTERNAL,
                    None,
                    "Lỗi hệ thống nội bộ".to_string(),
                )
            }
        }
    }
}

fn classify_bad_request_message(msg: &str) -> (&'static str, Option<Map<String, Value>>) {
    let lower = msg.to_lowercase();
    if (lower.contains("vượt quá giới hạn") || lower.contains("tối đa là /22"))
        && lower.contains("1024")
    {
        let mut map = Map::new();
        map.insert("max".to_string(), Value::from(1024));
        return (ERR_SSRF_RANGE_TOO_LARGE, Some(map));
    }
    if lower.contains("dải ip")
        || lower.contains("dải quét")
        || lower.contains("cidr")
        || lower.contains("mục tiêu quét mạng")
    {
        return (ERR_SSRF_INVALID_RANGE, None);
    }
    if lower.contains("hostname")
        || lower.contains("địa chỉ ip/hostname")
        || lower.contains("tên máy chủ camera không hợp lệ")
    {
        return (ERR_SSRF_INVALID_HOST, None);
    }
    if lower.contains("path traversal") || lower.contains("..") {
        return (ERR_PATH_TRAVERSAL, None);
    }
    if lower.contains("đường dẫn")
        && (lower.contains("tuyệt đối") || lower.contains("không hợp lệ"))
    {
        return (ERR_STORAGE_PATH_INVALID, None);
    }
    if lower.contains("rtsp") {
        return (ERR_CAMERA_INVALID_RTSP, None);
    }
    if lower.contains("tên camera") {
        return (ERR_CAMERA_NAME_REQUIRED, None);
    }
    if lower.contains("tên vùng lưu trữ") {
        return (ERR_STORAGE_NAME_REQUIRED, None);
    }
    if lower.contains("đang gắn với camera") {
        return (ERR_STORAGE_IN_USE, None);
    }
    if lower.contains("polygon") || lower.contains("đa giác") {
        return (ERR_ZONE_INVALID_POLYGON, None);
    }
    if lower.contains("tên đăng nhập đã tồn tại") || lower.contains("người dùng đã tồn tại")
    {
        return (ERR_USER_EXISTS, None);
    }
    if lower.contains("mật khẩu") && (lower.contains("ký tự") || lower.contains("ngắn")) {
        return (ERR_PASSWORD_TOO_SHORT, None);
    }
    if lower.contains("ptz") {
        return (ERR_PTZ_NOT_SUPPORTED, None);
    }
    (ERR_BAD_REQUEST, None)
}

fn classify_unauthorized_message(msg: &str) -> &'static str {
    let lower = msg.to_lowercase();
    if lower.contains("tài khoản đang bị khóa") || lower.contains("bị khóa") {
        return ERR_AUTH_ACCOUNT_LOCKED;
    }
    if lower.contains("bị vô hiệu") || lower.contains("vô hiệu hóa") {
        return ERR_AUTH_ACCOUNT_DISABLED;
    }
    if lower.contains("totp")
        && (lower.contains("thiếu") || lower.contains("bắt buộc") || lower.contains("nhập mã"))
    {
        return ERR_AUTH_TOTP_REQUIRED;
    }
    if lower.contains("totp") || lower.contains("2fa") {
        return ERR_AUTH_TOTP_INVALID;
    }
    if lower.contains("sai tài khoản")
        || lower.contains("sai tên đăng nhập")
        || lower.contains("sai mật khẩu")
        || lower.contains("tên đăng nhập hoặc mật khẩu không đúng")
    {
        return ERR_AUTH_INVALID_CREDENTIALS;
    }
    if lower.contains("hết hạn") || lower.contains("chưa đăng nhập") || lower.contains("phiên")
    {
        return ERR_AUTH_SESSION_EXPIRED;
    }
    ERR_UNAUTHORIZED
}

fn classify_forbidden_message(msg: &str) -> &'static str {
    let lower = msg.to_lowercase();
    if lower.contains("công cộng") || lower.contains("public") {
        return ERR_SSRF_PUBLIC_IP_BLOCKED;
    }
    if lower.contains("ssrf") {
        if let Some(tok) = extract_quoted_token(msg)
            && let Ok(ip) = tok.parse::<std::net::IpAddr>()
        {
            let is_local_or_special = match ip {
                std::net::IpAddr::V4(v4) => {
                    v4.is_loopback()
                        || v4.is_link_local()
                        || v4.is_unspecified()
                        || v4.is_multicast()
                        || v4.is_broadcast()
                }
                std::net::IpAddr::V6(v6) => {
                    v6.is_loopback()
                        || v6.is_unspecified()
                        || v6.is_multicast()
                        || (v6.segments()[0] & 0xffc0) == 0xfe80
                }
            };
            return if is_local_or_special {
                ERR_SSRF_LOCAL_BLOCKED
            } else {
                ERR_SSRF_PUBLIC_IP_BLOCKED
            };
        }
        return ERR_SSRF_LOCAL_BLOCKED;
    }
    if lower.contains("loopback")
        || lower.contains("metadata")
        || lower.contains("localhost")
        || lower.contains("link-local")
        || lower.contains("multicast")
    {
        return ERR_SSRF_LOCAL_BLOCKED;
    }
    if lower.contains("traversal")
        || lower.contains("thoát khỏi")
        || lower.contains("thư mục hệ thống")
    {
        return ERR_PATH_TRAVERSAL;
    }
    if lower.contains("chưa có mật khẩu đăng nhập") {
        return ERR_AUTH_ACCOUNT_LOCKED;
    }
    if lower.contains("tài khoản đã bị khóa") || lower.contains("bị vô hiệu") {
        return ERR_AUTH_ACCOUNT_DISABLED;
    }
    if lower.contains("chỉ admin") || lower.contains("chỉ quản trị viên") {
        return ERR_AUTH_ADMIN_REQUIRED;
    }
    if lower.contains("chia sẻ")
        && (lower.contains("hết hạn") || lower.contains("giới hạn lượt xem"))
    {
        return ERR_SHARE_EXPIRED;
    }
    if lower.contains("không có quyền") {
        return ERR_AUTH_PERMISSION_DENIED;
    }
    ERR_FORBIDDEN
}

fn classify_not_found_message(msg: &str) -> &'static str {
    let lower = msg.to_lowercase();
    if lower.contains("camera") {
        return ERR_CAMERA_NOT_FOUND;
    }
    if lower.contains("vùng lưu trữ")
        || lower.contains("ổ lưu trữ")
        || lower.contains("storage volume")
    {
        return ERR_STORAGE_NOT_FOUND;
    }
    if lower.contains("đoạn ghi") || lower.contains("phân đoạn") || lower.contains("segment")
    {
        return ERR_RECORDING_NOT_FOUND;
    }
    if lower.contains("chia sẻ") && lower.contains("hết hạn") {
        return ERR_SHARE_EXPIRED;
    }
    if lower.contains("chia sẻ") || lower.contains("share") {
        return ERR_SHARE_NOT_FOUND;
    }
    if lower.contains("plugin") {
        return ERR_PLUGIN_NOT_FOUND;
    }
    if lower.contains("kênh thông báo") || lower.contains("channel") {
        return ERR_CHANNEL_NOT_FOUND;
    }
    if lower.contains("luật cảnh báo") || lower.contains("rule") {
        return ERR_RULE_NOT_FOUND;
    }
    if lower.contains("người dùng") || lower.contains("tài khoản") {
        return ERR_USER_NOT_FOUND;
    }
    ERR_NOT_FOUND
}

fn classify_unprocessable_message(msg: &str) -> (&'static str, Option<Map<String, Value>>) {
    let lower = msg.to_lowercase();
    if lower.contains("phân giải") || lower.contains("dns") {
        let host = extract_quoted_token(msg);
        let params = host.map(|h| {
            let mut m = Map::new();
            m.insert("host".to_string(), Value::String(h));
            m
        });
        return (ERR_SSRF_DNS_UNRESOLVED, params);
    }
    (ERR_UNPROCESSABLE, None)
}

fn classify_bad_gateway_message(msg: &str) -> &'static str {
    let lower = msg.to_lowercase();
    if lower.contains("401")
        || lower.contains("sai tài khoản")
        || lower.contains("mật khẩu")
        || lower.contains("unauthorized")
    {
        return ERR_CAMERA_AUTH_FAILED;
    }
    if lower.contains("cập nhật") || lower.contains("manifest") || lower.contains("release") {
        return ERR_UPDATE_CHECK_FAILED;
    }
    ERR_BAD_GATEWAY
}

fn extract_quoted_token(msg: &str) -> Option<String> {
    let start = msg.find('\'')?;
    let rest = &msg[start + 1..];
    let end = rest.find('\'')?;
    let token = rest[..end].trim();
    if token.is_empty() || token.len() > 253 {
        None
    } else {
        Some(token.to_string())
    }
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
        let (error, grant_command) = match &self {
            AppError::StoragePermissionRequired {
                message,
                grant_command,
                ..
            } => (Some(message.clone()), Some(grant_command.clone())),
            _ => (None, None),
        };
        let (status, code, params, message) = self.classify();
        let body = ApiResponse::<()> {
            success: false,
            data: None,
            message,
            code: Some(code),
            params,
            error,
            grant_command,
        };
        (status, Json(body)).into_response()
    }
}

pub type ApiResult<T> = Result<Json<ApiResponse<T>>, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_covers_admin_storage_recording_and_redacts_internal_errors() {
        assert_eq!(
            AppError::Forbidden("Chỉ quản trị viên (admin) mới có quyền".into())
                .classify()
                .1,
            ERR_AUTH_ADMIN_REQUIRED
        );
        assert_eq!(
            AppError::NotFound("Không tìm thấy ổ lưu trữ '/mnt/usb'".into())
                .classify()
                .1,
            ERR_STORAGE_NOT_FOUND
        );
        assert_eq!(
            AppError::NotFound("Không tìm thấy phân đoạn".into())
                .classify()
                .1,
            ERR_RECORDING_NOT_FOUND
        );
        let (_, code, params, msg) =
            AppError::Internal("rtsp://admin:SuperSecret@192.168.1.2/stream".into()).classify();
        assert_eq!(code, ERR_INTERNAL);
        assert!(params.is_none());
        assert!(!msg.contains("SuperSecret"));
    }
}
