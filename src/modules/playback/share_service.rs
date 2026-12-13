use axum::http::{HeaderMap, header};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::app_state::AppState;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{
    create_jwt, hash_password, random_alphanumeric, sha256_hex, verify_jwt, verify_password,
};
use crate::utils::time_formatter::unix_now_ms;

#[derive(Debug, Deserialize)]
pub struct CreateShareLinkRequest {
    pub camera_id: i64,
    pub event_id: Option<i64>,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub expires_in_secs: Option<i64>,
    pub password: Option<String>,
    pub max_views: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct ShareLinkCreatedDto {
    pub id: i64,
    pub token: String,
    pub share_url: String,
    pub camera_id: i64,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub expires_at: i64,
    pub has_password: bool,
    pub max_views: i64,
}

#[derive(Debug, Serialize)]
pub struct ShareLinkListItem {
    pub id: i64,
    pub camera_id: i64,
    pub camera_name: String,
    pub event_id: Option<i64>,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub has_password: bool,
    pub expires_at: i64,
    pub max_views: i64,
    pub view_count: i64,
    pub created_at: i64,
}

#[derive(Debug, Serialize)]
pub struct PublicShareMetadata {
    pub camera_id: i64,
    pub camera_name: String,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub expires_at: i64,
    pub requires_password: bool,
    pub unlocked: bool,
    pub view_count: i64,
    pub max_views: i64,
}

#[derive(Debug, Clone)]
pub struct ResolvedShareLink {
    pub id: i64,
    pub token_hash: String,
    pub camera_id: i64,
    pub camera_name: String,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub password_hash: Option<String>,
    pub expires_at: i64,
    pub max_views: i64,
    pub view_count: i64,
}

pub fn share_cookie_name(link_id: i64) -> String {
    format!("swatch_share_{link_id}")
}

pub async fn create_share_link(
    state: &AppState,
    user: &AuthUser,
    req: &CreateShareLinkRequest,
    client_ip: &str,
) -> Result<ShareLinkCreatedDto, AppError> {
    authorize_camera_action(&state.pool, user, req.camera_id, CameraAction::Export)?;
    if req.end_time_ms <= req.start_time_ms {
        return Err(AppError::BadRequest(
            "Khoảng thời gian chia sẻ không hợp lệ".into(),
        ));
    }
    if req.end_time_ms - req.start_time_ms > 24 * 3600 * 1000 {
        return Err(AppError::BadRequest(
            "Một link chia sẻ tối đa 24 giờ video".into(),
        ));
    }

    let cam_id = req.camera_id;
    let start_ms = req.start_time_ms;
    let end_ms = req.end_time_ms;
    let has_data: bool = state.pool.read(move |conn| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM recording_segments WHERE camera_id = ?1 AND end_time_ms >= ?2 AND start_time_ms <= ?3)",
            params![cam_id, start_ms, end_ms],
            |r| r.get::<_, i64>(0),
        )
        .map(|v| v == 1)
        .map_err(AppError::from)
    })?;
    if !has_data {
        return Err(AppError::NotFound(
            "Không có đoạn ghi hình nào trong khoảng thời gian yêu cầu".into(),
        ));
    }

    let raw_token = format!("sws_{}", random_alphanumeric(32));
    let token_hash = sha256_hex(raw_token.as_bytes());
    let password_clean = req
        .password
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let password_hash = match password_clean {
        Some(pw) => Some(hash_password(pw).await?),
        None => None,
    };
    let has_password = password_hash.is_some();
    let now_ms = unix_now_ms();
    let ttl_secs = req.expires_in_secs.unwrap_or(86_400).clamp(60, 30 * 86_400);
    let expires_at = now_ms + (ttl_secs * 1000);
    let max_views = req.max_views.unwrap_or(0).clamp(0, 100_000);
    let created_by = user.user_id;
    let event_id = req.event_id;
    let hash_c = token_hash.clone();
    let pw_c = password_hash.clone();

    let writer = state.writer.clone();
    let id = tokio::task::spawn_blocking(move || {
        writer.exec_blocking(move |conn| {
            let _ = conn.execute("DELETE FROM share_links WHERE expires_at < ?1", params![now_ms]);
            conn.execute(
                "INSERT INTO share_links \
                 (token_hash, camera_id, event_id, start_time_ms, end_time_ms, password_hash, expires_at, max_views, view_count, created_by, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10)",
                params![hash_c, cam_id, event_id, start_ms, end_ms, pw_c, expires_at, max_views, created_by, now_ms],
            )?;
            Ok(conn.last_insert_rowid())
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("Lỗi tác vụ ghi CSDL: {e}")))??;

    log_audit_event(
        &state.writer,
        Some(user.user_id),
        &user.username,
        "share",
        "CREATE_SHARE_LINK",
        Some(id.to_string()),
        client_ip,
        serde_json::json!({
            "camera_id": cam_id,
            "start_time_ms": start_ms,
            "end_time_ms": end_ms,
            "expires_at": expires_at,
            "has_password": has_password,
        }),
    );

    let share_url = format!("/s/{raw_token}");
    Ok(ShareLinkCreatedDto {
        id,
        token: raw_token,
        share_url,
        camera_id: cam_id,
        start_time_ms: start_ms,
        end_time_ms: end_ms,
        expires_at,
        has_password,
        max_views,
    })
}

pub fn list_share_links(
    state: &AppState,
    user: &AuthUser,
) -> Result<Vec<ShareLinkListItem>, AppError> {
    let uid = user.user_id;
    let is_admin = user.is_admin();
    state.pool.read(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT s.id, s.camera_id, COALESCE(c.name, ''), s.event_id, s.start_time_ms, \
             s.end_time_ms, s.password_hash IS NOT NULL, s.expires_at, s.max_views, s.view_count, s.created_at \
             FROM share_links s \
             LEFT JOIN cameras c ON c.id = s.camera_id \
             WHERE (?1 = 1 OR s.created_by = ?2) \
             ORDER BY s.created_at DESC LIMIT 200",
        )?;
        let rows = stmt
            .query_map(params![if is_admin { 1 } else { 0 }, uid], |r| {
                Ok(ShareLinkListItem {
                    id: r.get(0)?,
                    camera_id: r.get(1)?,
                    camera_name: r.get(2)?,
                    event_id: r.get(3)?,
                    start_time_ms: r.get(4)?,
                    end_time_ms: r.get(5)?,
                    has_password: r.get::<_, i64>(6)? == 1,
                    expires_at: r.get(7)?,
                    max_views: r.get(8)?,
                    view_count: r.get(9)?,
                    created_at: r.get(10)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

pub async fn revoke_share_link(
    state: &AppState,
    user: &AuthUser,
    link_id: i64,
    client_ip: &str,
) -> Result<(), AppError> {
    let cam_row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT camera_id, created_by FROM share_links WHERE id = ?1",
            params![link_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(AppError::from)
    })?;
    let Some((cam_id, created_by)) = cam_row else {
        return Err(AppError::NotFound("Link chia sẻ không tồn tại".into()));
    };
    if !user.is_admin() && created_by != user.user_id {
        authorize_camera_action(&state.pool, user, cam_id, CameraAction::Configure)?;
    }

    let writer = state.writer.clone();
    tokio::task::spawn_blocking(move || {
        writer.exec_blocking(move |conn| {
            conn.execute("DELETE FROM share_links WHERE id = ?1", params![link_id])?;
            Ok(())
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("Lỗi tác vụ ghi CSDL: {e}")))??;

    log_audit_event(
        &state.writer,
        Some(user.user_id),
        &user.username,
        "share",
        "REVOKE_SHARE_LINK",
        Some(link_id.to_string()),
        client_ip,
        serde_json::json!({ "camera_id": cam_id }),
    );
    Ok(())
}

pub fn resolve_active_share_link(
    state: &AppState,
    raw_token: &str,
) -> Result<ResolvedShareLink, AppError> {
    resolve_share_link_with_mode(state, raw_token, false)
}

pub fn resolve_share_link_with_mode(
    state: &AppState,
    raw_token: &str,
    is_continuation_range: bool,
) -> Result<ResolvedShareLink, AppError> {
    let token_hash = sha256_hex(raw_token.as_bytes());
    let link = state.pool.read(move |conn| {
        conn.query_row(
            "SELECT s.id, s.token_hash, s.camera_id, COALESCE(c.name, ''), \
             s.start_time_ms, s.end_time_ms, s.password_hash, s.expires_at, s.max_views, s.view_count \
             FROM share_links s \
             LEFT JOIN cameras c ON c.id = s.camera_id \
             WHERE s.token_hash = ?1",
            params![token_hash],
            |r| {
                Ok(ResolvedShareLink {
                    id: r.get(0)?,
                    token_hash: r.get(1)?,
                    camera_id: r.get(2)?,
                    camera_name: r.get(3)?,
                    start_time_ms: r.get(4)?,
                    end_time_ms: r.get(5)?,
                    password_hash: r.get(6)?,
                    expires_at: r.get(7)?,
                    max_views: r.get(8)?,
                    view_count: r.get(9)?,
                })
            },
        )
        .optional()
        .map_err(AppError::from)
    })?;

    let Some(found) = link else {
        return Err(AppError::NotFound(
            "Liên kết chia sẻ không tồn tại hoặc đã bị thu hồi".into(),
        ));
    };
    if unix_now_ms() > found.expires_at {
        return Err(AppError::NotFound("Liên kết chia sẻ đã hết hạn".into()));
    }
    if found.max_views > 0 {
        let blocked = if is_continuation_range {
            found.view_count == 0 || found.view_count > found.max_views
        } else {
            found.view_count >= found.max_views
        };
        if blocked {
            return Err(AppError::Forbidden(
                "Liên kết chia sẻ đã đạt giới hạn lượt xem".into(),
            ));
        }
    }
    Ok(found)
}

pub fn verify_share_unlocked(
    state: &AppState,
    link: &ResolvedShareLink,
    headers: &HeaderMap,
    unlock_query: Option<&str>,
) -> bool {
    if link.password_hash.is_none() {
        return true;
    }
    let cookie_key = share_cookie_name(link.id);
    let candidate = unlock_query.map(ToString::to_string).or_else(|| {
        headers
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| {
                raw.split(';').find_map(|part| {
                    let trimmed = part.trim();
                    trimmed
                        .strip_prefix(&format!("{cookie_key}="))
                        .map(ToString::to_string)
                })
            })
    });
    let Some(jwt) = candidate else {
        return false;
    };
    match verify_jwt(&state.jwt_secret, &jwt) {
        Ok(claims) => {
            claims.sub == link.id
                && claims.role == "share_unlock"
                && claims.username == link.token_hash
        }
        Err(_) => false,
    }
}

pub async fn unlock_share_link_with_password(
    state: &AppState,
    raw_token: &str,
    password: &str,
    client_ip: &str,
) -> Result<(ResolvedShareLink, String), AppError> {
    state.rate_limiter.check_allowed(client_ip)?;
    let link = resolve_active_share_link(state, raw_token)?;
    let Some(ref hash) = link.password_hash else {
        let jwt = create_jwt(
            &state.jwt_secret,
            link.id,
            &link.token_hash,
            "share_unlock",
            3600,
        )?;
        return Ok((link, jwt));
    };
    if !verify_password(password, hash).await {
        state.rate_limiter.record_failure(client_ip);
        return Err(AppError::Unauthorized(
            "Mật khẩu liên kết không đúng".into(),
        ));
    }
    state.rate_limiter.clear(client_ip);
    let jwt = create_jwt(
        &state.jwt_secret,
        link.id,
        &link.token_hash,
        "share_unlock",
        3600,
    )?;
    Ok((link, jwt))
}

pub async fn increment_share_view_count(state: &AppState, link_id: i64) -> Result<(), AppError> {
    let updated = state
        .writer
        .exec_immediate(move |conn| {
            let rows = conn.execute(
                "UPDATE share_links \
                 SET view_count = view_count + 1 \
                 WHERE id = ?1 AND (max_views = 0 OR view_count < max_views)",
                params![link_id],
            )?;
            Ok(rows)
        })
        .await?;
    if updated == 0 {
        return Err(AppError::Forbidden(
            "Liên kết chia sẻ đã đạt giới hạn lượt xem".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::app_config::bootstrap_system;
    use crate::config::hardware_profile::HardwareProfile;
    use crate::db::db_batch_writer::DbBatchWriter;
    use crate::db::sqlite_pool::SqlitePool;
    use crate::middlewares::auth_guard::SubjectType;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[tokio::test]
    async fn expired_share_link_and_max_views_are_enforced_and_pruned() {
        let dir = TempDir::new().unwrap();
        let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
        let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
        let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
            .await
            .unwrap();
        let state = AppState::from_bootstrap(
            dir.path().to_path_buf(),
            pool,
            writer,
            boot,
            HardwareProfile::detect(),
        )
        .unwrap();

        let now_ms = unix_now_ms();
        let cam_id: i64 = state
            .writer
            .exec_immediate(move |conn| {
                let vol_id: i64 = conn.query_row(
                    "SELECT id FROM storage_volumes LIMIT 1",
                    [],
                    |r| r.get(0),
                )?;
                conn.execute(
                    "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                     VALUES('u1', 'Cam1', '192.168.1.50', 'rtsp://192.168.1.50/s', ?1, ?2)",
                    params![vol_id, now_ms],
                )?;
                let cid = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO recording_segments(camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, duration_ms, size_bytes, video_codec, status, created_at) \
                     VALUES(?1, ?2, 'main', 'a.mp4', 1000, 5000, 4000, 1024, 'h264', 'completed', ?3)",
                    params![cid, vol_id, now_ms],
                )?;
                conn.execute(
                    "INSERT INTO share_links(token_hash, camera_id, start_time_ms, end_time_ms, expires_at, max_views, view_count, created_by, created_at) \
                     VALUES('expired_hash', ?1, 1000, 5000, ?2, 0, 0, 1, ?2)",
                    params![cid, now_ms - 10_000],
                )?;
                Ok(cid)
            })
            .await
            .unwrap();

        let admin = AuthUser {
            subject_type: SubjectType::User,
            subject_id: 1,
            user_id: 1,
            username: "admin".to_string(),
            role: "admin".to_string(),
            client_ip: "127.0.0.1".to_string(),
        };
        let created = create_share_link(
            &state,
            &admin,
            &CreateShareLinkRequest {
                camera_id: cam_id,
                event_id: None,
                start_time_ms: 1000,
                end_time_ms: 5000,
                expires_in_secs: Some(3600),
                password: None,
                max_views: Some(1),
            },
            "127.0.0.1",
        )
        .await
        .unwrap();

        let expired_remaining: i64 = state
            .pool
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM share_links WHERE token_hash = 'expired_hash'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(expired_remaining, 0);

        // Continuation range before any view fails when max_views > 0
        assert!(resolve_share_link_with_mode(&state, &created.token, true).is_err());
        let resolved = resolve_share_link_with_mode(&state, &created.token, false).unwrap();
        increment_share_view_count(&state, resolved.id)
            .await
            .unwrap();
        // Second view fails atomically
        assert!(
            increment_share_view_count(&state, resolved.id)
                .await
                .is_err()
        );
        assert!(resolve_share_link_with_mode(&state, &created.token, false).is_err());
        // Continuation range after 1 view still succeeds
        assert!(resolve_share_link_with_mode(&state, &created.token, true).is_ok());

        state.writer.shutdown().await;
    }
}
