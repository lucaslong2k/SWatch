use rusqlite::{OptionalExtension, params};

use crate::db::sqlite_pool::SqlitePool;
use crate::utils::api_response::AppError;

use super::auth_guard::AuthUser;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraAction {
    ViewLive,
    ViewPlayback,
    Export,
    Ptz,
    Configure,
}

/// Verifies Per-Camera RBAC access (`admin` has full access; all other roles check `camera_permissions`).
pub fn authorize_camera_action(
    pool: &SqlitePool,
    user: &AuthUser,
    camera_id: i64,
    action: CameraAction,
) -> Result<(), AppError> {
    if user.is_admin() {
        return Ok(());
    }
    let col = match action {
        CameraAction::ViewLive => "can_view_live",
        CameraAction::ViewPlayback => "can_view_playback",
        CameraAction::Export => "can_export",
        CameraAction::Ptz => "can_ptz",
        CameraAction::Configure => "can_configure",
    };
    let sql = format!(
        "SELECT {col} FROM camera_permissions \
         WHERE subject_type = ?1 AND subject_id = ?2 AND camera_id = ?3"
    );
    let subject_type = user.subject_type.as_str().to_string();
    let subject_id = user.subject_id;

    let allowed: Option<i64> = pool.read(|conn| {
        conn.query_row(&sql, params![subject_type, subject_id, camera_id], |r| {
            r.get(0)
        })
        .optional()
        .map_err(AppError::from)
    })?;

    if allowed == Some(1) {
        Ok(())
    } else {
        Err(AppError::Forbidden(format!(
            "Bạn không có quyền thực hiện thao tác trên camera #{camera_id}"
        )))
    }
}

/// Returns a list of permitted camera IDs for non-admin subjects, or `None` when the caller is `admin` (all cameras).
pub fn permitted_camera_ids(
    pool: &SqlitePool,
    user: &AuthUser,
    action: CameraAction,
) -> Result<Option<Vec<i64>>, AppError> {
    if user.is_admin() {
        return Ok(None);
    }
    let col = match action {
        CameraAction::ViewLive => "can_view_live",
        CameraAction::ViewPlayback => "can_view_playback",
        CameraAction::Export => "can_export",
        CameraAction::Ptz => "can_ptz",
        CameraAction::Configure => "can_configure",
    };
    let sql = format!(
        "SELECT camera_id FROM camera_permissions \
         WHERE subject_type = ?1 AND subject_id = ?2 AND {col} = 1"
    );
    let subject_type = user.subject_type.as_str().to_string();
    let subject_id = user.subject_id;
    let ids = pool.read(|conn| {
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![subject_type, subject_id], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;
    Ok(Some(ids))
}
