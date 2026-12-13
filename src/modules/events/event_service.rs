use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::app_state::AppState;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{
    CameraAction, authorize_camera_action, permitted_camera_ids,
};
use crate::utils::api_response::AppError;

#[derive(Debug, Deserialize)]
pub struct EventListQuery {
    pub camera_id: Option<i64>,
    pub event_type: Option<String>,
    pub label: Option<String>,
    pub severity: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct EventDto {
    pub id: i64,
    pub event_uuid: String,
    pub camera_id: i64,
    pub camera_name: String,
    pub segment_id: Option<i64>,
    pub event_type: String,
    pub label: String,
    pub severity: String,
    pub topic: String,
    pub confidence: f64,
    pub zone_id: Option<i64>,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub thumbnail_path: Option<String>,
    pub bbox_json: Option<String>,
    pub offsite_sync_status: String,
    pub offsite_object_key: Option<String>,
    pub metadata_json: String,
    pub notification_suppressed: bool,
    pub is_pinned: bool,
    pub created_at: i64,
}

fn severity_from_meta(metadata_json: &str, event_type: &str) -> (String, String, bool) {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(metadata_json) {
        let suppressed = val
            .get("notification_suppressed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let sev = val
            .get("severity")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let topic = val
            .get("topic")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_default();
        if let Some(s) = sev {
            return (s, topic, suppressed);
        }
        return (
            match event_type {
                "tamper" | "ai_object" => "crit",
                "motion" => "warn",
                _ => "info",
            }
            .to_string(),
            topic,
            suppressed,
        );
    }
    let fallback = match event_type {
        "tamper" | "ai_object" => "crit",
        "motion" => "warn",
        _ => "info",
    };
    (fallback.to_string(), String::new(), false)
}

pub async fn list_events(
    state: &AppState,
    user: &AuthUser,
    query: &EventListQuery,
) -> Result<Vec<EventDto>, AppError> {
    if let Some(cid) = query.camera_id {
        authorize_camera_action(&state.pool, user, cid, CameraAction::ViewLive)?;
    }
    let allowed = permitted_camera_ids(&state.pool, user, CameraAction::ViewLive)?;
    if let Some(ref ids) = allowed
        && ids.is_empty()
    {
        return Ok(Vec::new());
    }

    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let cam_filter = query.camera_id;
    let type_filter = query
        .event_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let label_filter = query
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let sev_filter = query.severity.clone();
    let from_ms = query.from;
    let to_ms = query.to;

    state.pool.read(move |conn| {
        let mut where_parts = vec![
            "(?1 IS NULL OR e.camera_id = ?1)".to_string(),
            "(?2 IS NULL OR e.start_time_ms >= ?2)".to_string(),
            "(?3 IS NULL OR e.start_time_ms <= ?3)".to_string(),
            "(?4 IS NULL OR e.event_type = ?4 OR LOWER(e.label) = LOWER(?4))".to_string(),
            "(?5 IS NULL OR LOWER(e.label) = LOWER(?5))".to_string(),
        ];
        if let Some(ref ids) = allowed {
            let joined = ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            where_parts.push(format!("e.camera_id IN ({joined})"));
        }
        let sql = format!(
            "SELECT e.id, e.event_uuid, e.camera_id, COALESCE(c.name, ''), e.segment_id, \
             e.event_type, e.label, e.confidence, e.zone_id, e.start_time_ms, e.end_time_ms, \
             e.thumbnail_path, e.bbox_json, e.offsite_sync_status, e.offsite_object_key, \
             e.metadata_json, e.is_pinned, e.created_at \
             FROM events e \
             LEFT JOIN cameras c ON c.id = e.camera_id \
             WHERE {} \
             ORDER BY e.start_time_ms DESC, e.id DESC \
             LIMIT ?6",
            where_parts.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(
                params![cam_filter, from_ms, to_ms, type_filter, label_filter, limit],
                |r| {
                    let event_type: String = r.get(5)?;
                    let metadata_json: String = r.get(15)?;
                    let (severity, topic, notification_suppressed) =
                        severity_from_meta(&metadata_json, &event_type);
                    Ok(EventDto {
                        id: r.get(0)?,
                        event_uuid: r.get(1)?,
                        camera_id: r.get(2)?,
                        camera_name: r.get(3)?,
                        segment_id: r.get(4)?,
                        event_type,
                        label: r.get(6)?,
                        severity,
                        topic,
                        confidence: r.get(7)?,
                        zone_id: r.get(8)?,
                        start_time_ms: r.get(9)?,
                        end_time_ms: r.get(10)?,
                        thumbnail_path: r.get(11)?,
                        bbox_json: r.get(12)?,
                        offsite_sync_status: r.get(13)?,
                        offsite_object_key: r.get(14)?,
                        metadata_json,
                        notification_suppressed,
                        is_pinned: r.get::<_, i64>(16)? == 1,
                        created_at: r.get(17)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;

        let filtered: Vec<EventDto> = rows
            .into_iter()
            .filter(|ev| {
                if let Some(ref want_sev) = sev_filter
                    && !want_sev.is_empty()
                    && ev.severity != *want_sev
                {
                    return false;
                }
                true
            })
            .collect();
        Ok(filtered)
    })
}

pub async fn pin_event_segment(
    state: &AppState,
    user: &AuthUser,
    event_id: i64,
    is_pinned: bool,
    client_ip: &str,
) -> Result<i64, AppError> {
    let ev_row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT camera_id, segment_id, start_time_ms FROM events WHERE id = ?1",
            params![event_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()
        .map_err(AppError::from)
    })?;
    let Some((camera_id, mut segment_id, start_ms)) = ev_row else {
        return Err(AppError::NotFound(format!(
            "Sự kiện #{event_id} không tồn tại"
        )));
    };

    authorize_camera_action(&state.pool, user, camera_id, CameraAction::Configure)?;

    if segment_id.is_none() {
        segment_id = state.pool.read(|conn| {
            conn.query_row(
                "SELECT id FROM recording_segments \
                 WHERE camera_id = ?1 AND start_time_ms <= ?2 \
                 AND (end_time_ms >= ?2 OR status = 'in_progress') \
                 ORDER BY start_time_ms DESC LIMIT 1",
                params![camera_id, start_ms],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map_err(AppError::from)
        })?;
    }

    let pinned_int = i64::from(is_pinned);
    let writer = state.writer.clone();
    tokio::task::spawn_blocking(move || {
        writer.exec_blocking(move |conn| {
            conn.execute(
                "UPDATE events SET is_pinned = ?1, segment_id = COALESCE(segment_id, ?2) WHERE id = ?3",
                params![pinned_int, segment_id, event_id],
            )?;
            if let Some(sid) = segment_id {
                conn.execute(
                    "UPDATE recording_segments SET is_pinned = ?1, has_events = 1 WHERE id = ?2",
                    params![pinned_int, sid],
                )?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("Lỗi tác vụ ghi CSDL: {e}")))??;

    log_audit_event(
        &state.writer,
        Some(user.user_id),
        &user.username,
        "events",
        if is_pinned {
            "PIN_EVENT_SEGMENT"
        } else {
            "UNPIN_EVENT_SEGMENT"
        },
        Some(event_id.to_string()),
        client_ip,
        serde_json::json!({ "camera_id": camera_id, "segment_id": segment_id, "is_pinned": is_pinned }),
    );

    Ok(segment_id.unwrap_or(0))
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
    async fn list_events_filters_permitted_cameras_before_sql_limit() {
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

        let viewer_id: i64 = state
            .writer
            .exec_immediate(|conn| {
                let vol_id: i64 = conn.query_row(
                    "SELECT id FROM storage_volumes LIMIT 1",
                    [],
                    |r| r.get(0),
                )?;
                conn.execute(
                    "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                     VALUES('c1', 'Cam1', '192.168.1.11', 'rtsp://192.168.1.11/s', ?1, 1000)",
                    params![vol_id],
                )?;
                let c1 = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                     VALUES('c2', 'Cam2', '192.168.1.12', 'rtsp://192.168.1.12/s', ?1, 1000)",
                    params![vol_id],
                )?;
                let c2 = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO users(username, password_hash, role, is_active, created_at) \
                     VALUES('viewer1', 'h', 'viewer', 1, 1000)",
                    [],
                )?;
                let uid = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO camera_permissions(subject_type, subject_id, camera_id, can_view_live) \
                     VALUES('user', ?1, ?2, 1)",
                    params![uid, c1],
                )?;
                conn.execute(
                    "INSERT INTO events(event_uuid, camera_id, event_type, label, confidence, start_time_ms, end_time_ms, metadata_json, is_pinned, created_at) \
                     VALUES('ev1', ?1, 'motion', 'motion', 1.0, 1000, 2000, '{}', 0, 1000)",
                    params![c1],
                )?;
                for idx in 0..3 {
                    conn.execute(
                        "INSERT INTO events(event_uuid, camera_id, event_type, label, confidence, start_time_ms, end_time_ms, metadata_json, is_pinned, created_at) \
                         VALUES(?1, ?2, 'motion', 'motion', 1.0, ?3, ?4, '{}', 0, ?3)",
                        params![format!("ev_other_{idx}"), c2, 5000 + idx, 6000 + idx],
                    )?;
                }
                Ok(uid)
            })
            .await
            .unwrap();

        let viewer = AuthUser {
            subject_type: SubjectType::User,
            subject_id: viewer_id,
            user_id: viewer_id,
            username: "viewer1".to_string(),
            role: "viewer".to_string(),
            client_ip: "127.0.0.1".to_string(),
        };
        let events = list_events(
            &state,
            &viewer,
            &EventListQuery {
                camera_id: None,
                event_type: None,
                label: None,
                severity: None,
                from: None,
                to: None,
                limit: Some(1),
            },
        )
        .await
        .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_uuid, "ev1");

        state.writer.shutdown().await;
    }
}
