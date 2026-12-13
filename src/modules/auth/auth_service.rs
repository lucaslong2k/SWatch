use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app_state::AppState;
use crate::events::system_event::SystemEvent;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::{AuthUser, SubjectType};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{create_jwt, hash_password, verify_password};
use crate::utils::time_formatter::unix_now_ms;

const SESSION_TTL_SECS: i64 = 24 * 3600;

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct ChangePasswordRequest {
    #[serde(alias = "old_password")]
    pub current_password: String,
    pub new_password: String,
}

#[derive(Debug, Serialize)]
pub struct UserIdentityDto {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub must_change_password: bool,
}

#[derive(Debug, Serialize)]
pub struct LoginResponseDto {
    pub token: String,
    pub user: UserIdentityDto,
}

#[derive(Debug, Serialize)]
pub struct MePermissionItem {
    pub camera_id: i64,
    pub can_view_live: bool,
    pub can_view_playback: bool,
    pub can_export: bool,
    pub can_ptz: bool,
    pub can_configure: bool,
}

#[derive(Debug, Serialize)]
pub struct MeResponseDto {
    pub user: UserIdentityDto,
    pub subject_type: String,
    pub client_ip: String,
    pub camera_permissions: Vec<MePermissionItem>,
}

struct LoginRow {
    user_id: i64,
    db_username: String,
    password_hash: String,
    role: String,
    is_active: i64,
    must_change_password: bool,
    password_locked: bool,
}

pub async fn login(
    state: &AppState,
    req: LoginRequest,
    client_ip: &str,
) -> Result<LoginResponseDto, AppError> {
    state.rate_limiter.check_allowed(client_ip)?;

    let username = req.username.trim().to_string();
    if username.is_empty() || req.password.is_empty() {
        return Err(AppError::BadRequest(
            "Tên đăng nhập và mật khẩu không được để trống".into(),
        ));
    }

    let row: Option<LoginRow> = state.pool.read(|conn| {
        conn.query_row(
            "SELECT id, username, password_hash, role, is_active, must_change_password, password_locked \
             FROM users WHERE LOWER(username) = LOWER(?1)",
            params![username],
            |r| {
                Ok(LoginRow {
                    user_id: r.get(0)?,
                    db_username: r.get(1)?,
                    password_hash: r.get(2)?,
                    role: r.get(3)?,
                    is_active: r.get(4)?,
                    must_change_password: r.get::<_, i64>(5)? != 0,
                    password_locked: r.get::<_, i64>(6)? != 0,
                })
            },
        )
        .optional()
        .map_err(AppError::from)
    })?;

    let Some(LoginRow {
        user_id,
        db_username,
        password_hash,
        role,
        is_active,
        must_change_password,
        password_locked,
    }) = row
    else {
        let blocked = state.rate_limiter.record_failure(client_ip);
        log_audit_event(
            &state.writer,
            None,
            username.clone(),
            "auth",
            if blocked {
                "ip_blocked"
            } else {
                "login_failed"
            },
            None,
            client_ip,
            json!({ "reason": "user_not_found" }),
        );
        state.event_bus.publish(SystemEvent::AuthEvent {
            action: if blocked {
                "ip_blocked".into()
            } else {
                "login_failed".into()
            },
            client_ip: client_ip.to_string(),
        });
        return Err(AppError::Unauthorized(
            "Tên đăng nhập hoặc mật khẩu không đúng".into(),
        ));
    };

    if is_active == 0 {
        return Err(AppError::Forbidden("Tài khoản đã bị khóa".into()));
    }

    if password_locked {
        return Err(AppError::Forbidden(format!(
            "Tài khoản chưa có mật khẩu đăng nhập. Chạy trên máy chủ: sudo swatch passwd {db_username}"
        )));
    }

    if !verify_password(&req.password, &password_hash).await {
        let blocked = state.rate_limiter.record_failure(client_ip);
        log_audit_event(
            &state.writer,
            Some(user_id),
            db_username,
            "auth",
            if blocked {
                "ip_blocked"
            } else {
                "login_failed"
            },
            Some(user_id.to_string()),
            client_ip,
            json!({ "reason": "bad_password" }),
        );
        state.event_bus.publish(SystemEvent::AuthEvent {
            action: if blocked {
                "ip_blocked".into()
            } else {
                "login_failed".into()
            },
            client_ip: client_ip.to_string(),
        });
        return Err(AppError::Unauthorized(
            "Tên đăng nhập hoặc mật khẩu không đúng".into(),
        ));
    }

    state.rate_limiter.clear(client_ip);
    let token = create_jwt(
        &state.jwt_secret,
        user_id,
        &db_username,
        &role,
        SESSION_TTL_SECS,
    )?;

    let now_ms = unix_now_ms();
    let ip_owned = client_ip.to_string();
    state.writer.enqueue_batch(move |conn| {
        conn.execute(
            "UPDATE users SET last_login_ip = ?1, last_login_at = ?2 WHERE id = ?3",
            params![ip_owned, now_ms, user_id],
        )?;
        Ok(())
    });

    log_audit_event(
        &state.writer,
        Some(user_id),
        db_username.clone(),
        "auth",
        "login_success",
        Some(user_id.to_string()),
        client_ip,
        json!({}),
    );
    state.event_bus.publish(SystemEvent::AuthEvent {
        action: "login_success".into(),
        client_ip: client_ip.to_string(),
    });

    Ok(LoginResponseDto {
        token,
        user: UserIdentityDto {
            id: user_id,
            username: db_username,
            role,
            must_change_password,
        },
    })
}

pub async fn change_own_password(
    state: &AppState,
    user: &AuthUser,
    req: ChangePasswordRequest,
) -> Result<LoginResponseDto, AppError> {
    if user.subject_type != SubjectType::User {
        return Err(AppError::Forbidden(
            "API Key không thể tự đổi mật khẩu tài khoản".into(),
        ));
    }
    if req.current_password.is_empty() || req.new_password.len() < 8 {
        return Err(AppError::BadRequest(
            "Mật khẩu mới phải có ít nhất 8 ký tự".into(),
        ));
    }
    let user_id = user.user_id;
    let current_hash: String = state
        .pool
        .read(move |conn| {
            conn.query_row(
                "SELECT password_hash FROM users WHERE id = ?1 AND is_active = 1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(AppError::from)
        })?
        .ok_or_else(|| AppError::Unauthorized("Tài khoản không tồn tại hoặc đã bị khóa".into()))?;

    if !verify_password(&req.current_password, &current_hash).await {
        return Err(AppError::Unauthorized(
            "Mật khẩu hiện tại không đúng".into(),
        ));
    }

    let new_hash = hash_password(&req.new_password).await?;
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE users SET password_hash = ?1, must_change_password = 0 WHERE id = ?2",
                params![new_hash, user_id],
            )?;
            Ok(())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(user.user_id),
        user.username.clone(),
        "auth",
        "password_changed",
        Some(user.user_id.to_string()),
        user.client_ip.clone(),
        json!({}),
    );

    refresh_session(state, user)
}

pub fn refresh_session(state: &AppState, user: &AuthUser) -> Result<LoginResponseDto, AppError> {
    let must_change_password = read_must_change_password(state, user.user_id)?;
    let token = create_jwt(
        &state.jwt_secret,
        user.user_id,
        &user.username,
        &user.role,
        SESSION_TTL_SECS,
    )?;
    Ok(LoginResponseDto {
        token,
        user: UserIdentityDto {
            id: user.user_id,
            username: user.username.clone(),
            role: user.role.clone(),
            must_change_password,
        },
    })
}

fn read_must_change_password(state: &AppState, user_id: i64) -> Result<bool, AppError> {
    state.pool.read(move |conn| {
        conn.query_row(
            "SELECT must_change_password FROM users WHERE id = ?1",
            params![user_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map(|flag| flag.is_some_and(|v| v != 0))
        .map_err(AppError::from)
    })
}

pub fn get_me(state: &AppState, user: &AuthUser) -> Result<MeResponseDto, AppError> {
    let subject_type = user.subject_type.as_str().to_string();
    let subject_id = user.subject_id;
    let perms = state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT camera_id, can_view_live, can_view_playback, can_export, can_ptz, can_configure \
             FROM camera_permissions WHERE subject_type = ?1 AND subject_id = ?2 ORDER BY camera_id ASC",
        )?;
        let rows = stmt
            .query_map(params![subject_type, subject_id], |r| {
                Ok(MePermissionItem {
                    camera_id: r.get(0)?,
                    can_view_live: r.get::<_, i64>(1)? == 1,
                    can_view_playback: r.get::<_, i64>(2)? == 1,
                    can_export: r.get::<_, i64>(3)? == 1,
                    can_ptz: r.get::<_, i64>(4)? == 1,
                    can_configure: r.get::<_, i64>(5)? == 1,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;

    let must_change_password = read_must_change_password(state, user.user_id)?;
    Ok(MeResponseDto {
        user: UserIdentityDto {
            id: user.user_id,
            username: user.username.clone(),
            role: user.role.clone(),
            must_change_password,
        },
        subject_type: user.subject_type.as_str().to_string(),
        client_ip: user.client_ip.clone(),
        camera_permissions: perms,
    })
}
