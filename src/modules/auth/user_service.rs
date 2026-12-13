use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app_state::AppState;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::hash_password;
use crate::utils::time_formatter::unix_now_ms;

#[derive(Debug, Serialize)]
pub struct UserDto {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub is_active: bool,
    pub last_login_ip: Option<String>,
    pub last_login_at: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    pub role: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateUserRequest {
    pub password: Option<String>,
    pub role: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraPermissionEntry {
    pub camera_id: i64,
    pub can_view_live: bool,
    pub can_view_playback: bool,
    pub can_export: bool,
    pub can_ptz: bool,
    pub can_configure: bool,
}

#[derive(Debug, Deserialize)]
pub struct UpdateCameraPermissionsRequest {
    pub subject_type: String,
    pub subject_id: i64,
    pub permissions: Vec<CameraPermissionEntry>,
}

fn validate_username(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    let valid = (3..=32).contains(&trimmed.len())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    if !valid {
        return Err(AppError::BadRequest(
            "Tên đăng nhập phải dài 3–32 ký tự [a-zA-Z0-9_.-]".into(),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_user_role(role: &str) -> Result<String, AppError> {
    match role.trim() {
        "admin" | "operator" | "viewer" => Ok(role.trim().to_string()),
        _ => Err(AppError::BadRequest(
            "Vai trò không hợp lệ (chấp nhận: admin, operator, viewer)".into(),
        )),
    }
}

pub fn list_users(state: &AppState) -> Result<Vec<UserDto>, AppError> {
    state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, username, role, is_active, last_login_ip, last_login_at, created_at \
             FROM users ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(UserDto {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    role: r.get(2)?,
                    is_active: r.get::<_, i64>(3)? == 1,
                    last_login_ip: r.get(4)?,
                    last_login_at: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

pub async fn create_user(
    state: &AppState,
    actor: &AuthUser,
    req: CreateUserRequest,
) -> Result<UserDto, AppError> {
    let username = validate_username(&req.username)?;
    let role = validate_user_role(&req.role)?;
    if req.password.len() < 8 {
        return Err(AppError::BadRequest(
            "Mật khẩu phải có ít nhất 8 ký tự".into(),
        ));
    }
    let password_hash = hash_password(&req.password).await?;
    let now_ms = unix_now_ms();
    let username_clone = username.clone();
    let role_clone = role.clone();

    let id = state
        .writer
        .exec_immediate(move |conn| {
            let exists: i64 = conn.query_row(
                "SELECT COUNT(*) FROM users WHERE username = ?1",
                params![username_clone],
                |r| r.get(0),
            )?;
            if exists > 0 {
                return Err(AppError::BadRequest("Tên đăng nhập đã tồn tại".into()));
            }
            conn.execute(
                "INSERT INTO users(username, password_hash, role, is_active, created_at) \
                 VALUES(?1, ?2, ?3, 1, ?4)",
                params![username_clone, password_hash, role_clone, now_ms],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        actor.username.clone(),
        "user",
        "user_created",
        Some(id.to_string()),
        actor.client_ip.clone(),
        json!({ "username": username, "role": role }),
    );

    Ok(UserDto {
        id,
        username,
        role,
        is_active: true,
        last_login_ip: None,
        last_login_at: None,
        created_at: now_ms,
    })
}

pub async fn update_user(
    state: &AppState,
    actor: &AuthUser,
    user_id: i64,
    req: UpdateUserRequest,
) -> Result<(), AppError> {
    let new_role = match req.role {
        Some(r) => Some(validate_user_role(&r)?),
        None => None,
    };
    let new_hash = match req.password {
        Some(p) => {
            if p.len() < 8 {
                return Err(AppError::BadRequest(
                    "Mật khẩu mới phải có ít nhất 8 ký tự".into(),
                ));
            }
            Some(hash_password(&p).await?)
        }
        None => None,
    };
    let is_active_int = req.is_active.map(|b| if b { 1i64 } else { 0i64 });
    let clear_pw_flags = i64::from(new_hash.is_some());

    state
        .writer
        .exec_immediate(move |conn| {
            let updated = conn.execute(
                "UPDATE users SET \
                 role = COALESCE(?1, role), \
                 password_hash = COALESCE(?2, password_hash), \
                 is_active = COALESCE(?3, is_active), \
                 must_change_password = CASE WHEN ?4 != 0 THEN 0 ELSE must_change_password END, \
                 password_locked = CASE WHEN ?4 != 0 THEN 0 ELSE password_locked END \
                 WHERE id = ?5",
                params![new_role, new_hash, is_active_int, clear_pw_flags, user_id],
            )?;
            if updated == 0 {
                return Err(AppError::NotFound("Không tìm thấy người dùng".into()));
            }
            Ok(())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        actor.username.clone(),
        "user",
        "user_updated",
        Some(user_id.to_string()),
        actor.client_ip.clone(),
        json!({}),
    );
    Ok(())
}

pub async fn delete_user(state: &AppState, actor: &AuthUser, user_id: i64) -> Result<(), AppError> {
    if actor.user_id == user_id {
        return Err(AppError::BadRequest(
            "Không thể tự xóa tài khoản đang đăng nhập".into(),
        ));
    }
    state
        .writer
        .exec_immediate(move |conn| {
            let deleted = conn.execute("DELETE FROM users WHERE id = ?1", params![user_id])?;
            if deleted == 0 {
                return Err(AppError::NotFound("Không tìm thấy người dùng".into()));
            }
            Ok(())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        actor.username.clone(),
        "user",
        "user_deleted",
        Some(user_id.to_string()),
        actor.client_ip.clone(),
        json!({}),
    );
    Ok(())
}

pub fn get_camera_permissions(
    state: &AppState,
    subject_type: &str,
    subject_id: i64,
) -> Result<Vec<CameraPermissionEntry>, AppError> {
    if subject_type != "user" && subject_type != "api_key" {
        return Err(AppError::BadRequest(
            "subject_type phải là user hoặc api_key".into(),
        ));
    }
    let st = subject_type.to_string();
    state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT camera_id, can_view_live, can_view_playback, can_export, can_ptz, can_configure \
             FROM camera_permissions WHERE subject_type = ?1 AND subject_id = ?2 ORDER BY camera_id ASC",
        )?;
        let rows = stmt
            .query_map(params![st, subject_id], |r| {
                Ok(CameraPermissionEntry {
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
    })
}

pub async fn update_camera_permissions(
    state: &AppState,
    actor: &AuthUser,
    req: UpdateCameraPermissionsRequest,
) -> Result<(), AppError> {
    if req.subject_type != "user" && req.subject_type != "api_key" {
        return Err(AppError::BadRequest(
            "subject_type phải là user hoặc api_key".into(),
        ));
    }
    let st = req.subject_type.clone();
    let sid = req.subject_id;
    let perms = req.permissions.clone();
    let count = perms.len();

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "DELETE FROM camera_permissions WHERE subject_type = ?1 AND subject_id = ?2",
                params![st, sid],
            )?;
            let mut stmt = conn.prepare(
                "INSERT INTO camera_permissions(\
                 subject_type, subject_id, camera_id, can_view_live, can_view_playback, \
                 can_export, can_ptz, can_configure) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for p in perms {
                stmt.execute(params![
                    st,
                    sid,
                    p.camera_id,
                    i64::from(p.can_view_live),
                    i64::from(p.can_view_playback),
                    i64::from(p.can_export),
                    i64::from(p.can_ptz),
                    i64::from(p.can_configure),
                ])?;
            }
            Ok(())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        actor.username.clone(),
        "user",
        "camera_permissions_updated",
        Some(format!("{}:{}", req.subject_type, req.subject_id)),
        actor.client_ip.clone(),
        json!({ "entries": count }),
    );
    Ok(())
}
