use axum::extract::{FromRequestParts, OriginalUri};
use axum::http::request::Parts;
use rusqlite::{OptionalExtension, params};

use crate::app_state::AppState;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{sha256_hex, verify_jwt};
use crate::utils::time_formatter::unix_now_ms;

use super::trusted_proxy_extractor::ClientContext;

pub const SESSION_COOKIE_NAME: &str = "swatch_session";
const API_PREFIX: &str = "/api/v1";
const PASSWORD_CHANGE_EXEMPT_PATHS: [&str; 4] = [
    "/auth/me",
    "/auth/change-password",
    "/auth/logout",
    "/auth/refresh",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubjectType {
    User,
    ApiKey,
}

impl SubjectType {
    pub fn as_str(&self) -> &'static str {
        match self {
            SubjectType::User => "user",
            SubjectType::ApiKey => "api_key",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub subject_type: SubjectType,
    pub subject_id: i64,
    pub user_id: i64,
    pub username: String,
    pub role: String,
    pub client_ip: String,
}

impl AuthUser {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    pub fn is_operator_or_admin(&self) -> bool {
        self.role == "admin" || self.role == "operator"
    }
}

fn is_password_change_exempt(path: &str) -> bool {
    let relative = path.strip_prefix(API_PREFIX).unwrap_or(path);
    PASSWORD_CHANGE_EXEMPT_PATHS.contains(&relative)
}

fn resolve_full_path(parts: &Parts) -> String {
    if let Some(orig) = parts.extensions.get::<OriginalUri>() {
        return orig.0.path().to_string();
    }
    let path = parts.uri.path();
    if path.starts_with(API_PREFIX) {
        path.to_string()
    } else {
        format!("{API_PREFIX}{path}")
    }
}

fn is_ticket_allowed_path(full_path: &str) -> bool {
    let rel = full_path.strip_prefix(API_PREFIX).unwrap_or(full_path);
    rel.starts_with("/streams/")
        || rel == "/ws/events"
        || rel.starts_with("/recordings/")
        || (rel.starts_with("/events/") && rel.ends_with("/thumbnail.jpg"))
}

fn extract_cookie<'a>(headers: &'a axum::http::HeaderMap, name: &str) -> Option<&'a str> {
    let cookie_header = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    for pair in cookie_header.split(';') {
        let trimmed = pair.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == name
        {
            return Some(v.trim());
        }
    }
    None
}

fn extract_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let client_ctx = ClientContext::from_request_parts(parts, state).await?;
        let query = parts.uri.query();
        let full_path = resolve_full_path(parts);

        if extract_query_param(query, "token").is_some()
            || extract_query_param(query, "api_key").is_some()
        {
            return Err(AppError::Unauthorized(
                "Không chấp nhận token hoặc api_key trên URL; hãy dùng header Authorization/X-API-Key, cookie phiên hoặc vé ?ticket=".into(),
            ));
        }

        if let Some(raw_key) = parts
            .headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        {
            return authenticate_api_key(state, &raw_key, client_ctx.client_ip);
        }

        let bearer = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let token = bearer.or_else(|| {
            extract_cookie(&parts.headers, SESSION_COOKIE_NAME)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        });

        if let Some(token) = token {
            let claims = verify_jwt(&state.jwt_secret, &token)?;
            let (is_active, db_role, must_change_password): (i64, String, i64) =
                state.pool.read(|conn| {
                    conn.query_row(
                        "SELECT is_active, role, must_change_password FROM users WHERE id = ?1",
                        params![claims.sub],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?
                    .ok_or_else(|| AppError::Unauthorized("Tài khoản không tồn tại".into()))
                })?;

            if is_active == 0 {
                return Err(AppError::Unauthorized("Tài khoản đã bị vô hiệu hóa".into()));
            }

            let local_cli_bypass = claims.local_cli
                && matches!(client_ctx.client_ip.as_str(), "127.0.0.1" | "::1");
            if must_change_password != 0
                && !local_cli_bypass
                && !is_password_change_exempt(&full_path)
            {
                return Err(AppError::MustChangePassword(
                    "Bạn phải đổi mật khẩu lần đầu trước khi sử dụng hệ thống".into(),
                ));
            }

            return Ok(AuthUser {
                subject_type: SubjectType::User,
                subject_id: claims.sub,
                user_id: claims.sub,
                username: claims.username,
                role: db_role,
                client_ip: client_ctx.client_ip,
            });
        }

        if let Some(raw_ticket) = extract_query_param(query, "ticket") {
            return authenticate_stream_ticket(
                state,
                &raw_ticket,
                &full_path,
                client_ctx.client_ip,
            );
        }

        Err(AppError::Unauthorized(
            "Chưa đăng nhập hoặc thiếu token xác thực".into(),
        ))
    }
}

fn authenticate_stream_ticket(
    state: &AppState,
    raw_ticket: &str,
    full_path: &str,
    client_ip: String,
) -> Result<AuthUser, AppError> {
    if !is_ticket_allowed_path(full_path) {
        return Err(AppError::Unauthorized(
            "Vé truy cập luồng chỉ dùng cho điểm cuối luồng phát và WebSocket".into(),
        ));
    }
    let entry = state
        .stream_tickets
        .consume_ticket(raw_ticket, full_path)
        .ok_or_else(|| {
            AppError::Unauthorized(
                "Vé truy cập luồng không hợp lệ, sai phạm vi, đã sử dụng hoặc đã hết hạn".into(),
            )
        })?;

    let (is_active, must_change_password): (i64, i64) = state.pool.read(|conn| {
        conn.query_row(
            "SELECT is_active, must_change_password FROM users WHERE id = ?1",
            params![entry.user_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| AppError::Unauthorized("Tài khoản không tồn tại".into()))
    })?;

    if is_active == 0 {
        return Err(AppError::Unauthorized("Tài khoản đã bị vô hiệu hóa".into()));
    }
    if must_change_password != 0 && entry.api_key_id.is_none() {
        return Err(AppError::MustChangePassword(
            "Bạn phải đổi mật khẩu lần đầu trước khi sử dụng hệ thống".into(),
        ));
    }

    let (subject_type, subject_id) = match entry.api_key_id {
        Some(key_id) => (SubjectType::ApiKey, key_id),
        None => (SubjectType::User, entry.user_id),
    };

    Ok(AuthUser {
        subject_type,
        subject_id,
        user_id: entry.user_id,
        username: entry.username,
        role: entry.role,
        client_ip,
    })
}

fn authenticate_api_key(
    state: &AppState,
    raw_key: &str,
    client_ip: String,
) -> Result<AuthUser, AppError> {
    let key_hash = sha256_hex(raw_key.as_bytes());
    let now_ms = unix_now_ms();
    let row: Option<(i64, i64, String, String, Option<i64>, i64)> = state.pool.read(|conn| {
        conn.query_row(
            "SELECT k.id, k.user_id, u.username, k.role, k.expires_at, u.is_active \
             FROM api_keys k JOIN users u ON u.id = k.user_id \
             WHERE k.key_hash = ?1",
            params![key_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()
        .map_err(AppError::from)
    })?;

    let (key_id, user_id, username, role, expires_at, is_active) =
        row.ok_or_else(|| AppError::Unauthorized("API Key không hợp lệ".into()))?;

    if is_active == 0 {
        return Err(AppError::Unauthorized("Chủ sở hữu API Key đã bị khóa".into()));
    }
    if let Some(exp) = expires_at
        && exp > 0
        && now_ms > exp
    {
        return Err(AppError::Unauthorized("API Key đã hết hạn".into()));
    }

    state.writer.enqueue_batch(move |conn| {
        conn.execute(
            "UPDATE api_keys SET last_used_at = ?1 WHERE id = ?2",
            params![now_ms, key_id],
        )?;
        Ok(())
    });

    Ok(AuthUser {
        subject_type: SubjectType::ApiKey,
        subject_id: key_id,
        user_id,
        username,
        role,
        client_ip,
    })
}
