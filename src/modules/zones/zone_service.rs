use std::sync::Arc;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app_state::AppState;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::utils::api_response::AppError;
use crate::utils::polygon_math::{NormPoint, validate_normalized_polygon};
use crate::utils::time_formatter::unix_now_ms;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneDto {
    pub id: i64,
    pub camera_id: i64,
    pub name: String,
    pub zone_type: String,
    pub polygon_norm: Vec<NormPoint>,
    pub target_labels: Vec<String>,
    pub min_confidence: f64,
    pub color_hex: String,
    pub enabled: bool,
    pub created_at: i64,
}

#[derive(Debug, Deserialize)]
pub struct CreateZoneRequest {
    pub name: String,
    pub zone_type: String,
    pub polygon_norm: Vec<NormPoint>,
    pub target_labels: Option<Vec<String>>,
    pub min_confidence: Option<f64>,
    pub color_hex: Option<String>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateZoneRequest {
    pub name: Option<String>,
    pub zone_type: Option<String>,
    pub polygon_norm: Option<Vec<NormPoint>>,
    pub target_labels: Option<Vec<String>>,
    pub min_confidence: Option<f64>,
    pub color_hex: Option<String>,
    pub enabled: Option<bool>,
}

fn validate_zone_type(zt: &str) -> Result<String, AppError> {
    let trimmed = zt.trim();
    if !matches!(trimmed, "detection" | "motion_mask" | "privacy_mask") {
        return Err(AppError::BadRequest(
            "zone_type phải là detection | motion_mask | privacy_mask".into(),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_color_hex(raw: Option<&str>, zone_type: &str) -> Result<String, AppError> {
    let default = match zone_type {
        "motion_mask" => "#F59E0B",
        "privacy_mask" => "#1E293B",
        _ => "#10B981",
    };
    let s = raw.unwrap_or(default).trim();
    let valid = s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if !valid {
        return Err(AppError::BadRequest(
            "color_hex phải theo định dạng #RRGGBB".into(),
        ));
    }
    Ok(s.to_ascii_uppercase())
}

fn row_to_zone_dto(r: &rusqlite::Row<'_>) -> rusqlite::Result<ZoneDto> {
    let poly_raw: String = r.get(4)?;
    let labels_raw: String = r.get(5)?;
    let polygon_norm: Vec<NormPoint> = serde_json::from_str(&poly_raw).unwrap_or_default();
    let target_labels: Vec<String> = serde_json::from_str(&labels_raw).unwrap_or_default();
    Ok(ZoneDto {
        id: r.get(0)?,
        camera_id: r.get(1)?,
        name: r.get(2)?,
        zone_type: r.get(3)?,
        polygon_norm,
        target_labels,
        min_confidence: r.get(6)?,
        color_hex: r.get(7)?,
        enabled: r.get::<_, i64>(8)? == 1,
        created_at: r.get(9)?,
    })
}

pub fn query_camera_zones(state: &AppState, camera_id: i64) -> Result<Vec<ZoneDto>, AppError> {
    state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, camera_id, name, zone_type, polygon_norm_json, target_labels_json, \
             min_confidence, color_hex, enabled, created_at \
             FROM zones WHERE camera_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map(params![camera_id], row_to_zone_dto)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

/// Returns cached zones for `camera_id`, loading from SQLite on cache miss.
pub fn get_cached_camera_zones(state: &AppState, camera_id: i64) -> Result<Vec<ZoneDto>, AppError> {
    if let Ok(cache) = state.zone_cache.read()
        && let Some(cached) = cache.get(&camera_id)
    {
        return Ok(cached.clone());
    }
    let fresh = query_camera_zones(state, camera_id)?;
    if let Ok(mut cache) = state.zone_cache.write() {
        cache.insert(camera_id, fresh.clone());
    }
    Ok(fresh)
}

async fn invalidate_camera_zone_and_snapshot_cache(state: &AppState, camera_id: i64) {
    if let Ok(mut cache) = state.zone_cache.write() {
        cache.remove(&camera_id);
    }
    state.snapshot_cache.lock().await.remove(&camera_id);
}

pub async fn create_camera_zone(
    state: &AppState,
    actor: &AuthUser,
    camera_id: i64,
    req: CreateZoneRequest,
) -> Result<ZoneDto, AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::BadRequest(
            "Tên vùng phải dài từ 1 đến 64 ký tự".into(),
        ));
    }
    let zone_type = validate_zone_type(&req.zone_type)?;
    let poly = validate_normalized_polygon(&req.polygon_norm)?;
    let min_confidence = req.min_confidence.unwrap_or(0.5).clamp(0.0, 1.0);
    let color_hex = validate_color_hex(req.color_hex.as_deref(), &zone_type)?;
    let enabled = req.enabled.unwrap_or(true);
    let labels = req.target_labels.unwrap_or_default();

    let cam_exists: bool = state.pool.read(|conn| {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    })?;
    if !cam_exists {
        return Err(AppError::NotFound(format!(
            "Camera #{camera_id} không tồn tại"
        )));
    }

    let poly_json = serde_json::to_string(&poly).map_err(|e| AppError::Internal(e.to_string()))?;
    let labels_json =
        serde_json::to_string(&labels).map_err(|e| AppError::Internal(e.to_string()))?;
    let now_ms = unix_now_ms();
    let name_c = name.clone();
    let zt_c = zone_type.clone();
    let color_c = color_hex.clone();

    let zone_id = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO zones(\
                 camera_id, name, zone_type, polygon_norm_json, target_labels_json, \
                 min_confidence, color_hex, enabled, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    camera_id,
                    name_c,
                    zt_c,
                    poly_json,
                    labels_json,
                    min_confidence,
                    color_c,
                    i64::from(enabled),
                    now_ms
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await?;

    invalidate_camera_zone_and_snapshot_cache(state, camera_id).await;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "zones",
        "zone_created",
        Some(zone_id.to_string()),
        &actor.client_ip,
        json!({ "camera_id": camera_id, "zone_type": zone_type }),
    );

    Ok(ZoneDto {
        id: zone_id,
        camera_id,
        name,
        zone_type,
        polygon_norm: poly,
        target_labels: labels,
        min_confidence,
        color_hex,
        enabled,
        created_at: now_ms,
    })
}

pub fn lookup_zone_camera_id(
    pool: &Arc<crate::db::sqlite_pool::SqlitePool>,
    zone_id: i64,
) -> Result<i64, AppError> {
    pool.read(|conn| {
        conn.query_row(
            "SELECT camera_id FROM zones WHERE id = ?1",
            params![zone_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("Vùng #{zone_id} không tồn tại")))
    })
}

pub async fn update_zone(
    state: &AppState,
    actor: &AuthUser,
    zone_id: i64,
    req: UpdateZoneRequest,
) -> Result<ZoneDto, AppError> {
    let current = state.pool.read(|conn| {
        conn.query_row(
            "SELECT id, camera_id, name, zone_type, polygon_norm_json, target_labels_json, \
             min_confidence, color_hex, enabled, created_at \
             FROM zones WHERE id = ?1",
            params![zone_id],
            row_to_zone_dto,
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("Vùng #{zone_id} không tồn tại")))
    })?;

    let next_name = match req.name {
        Some(raw) => {
            let t = raw.trim().to_string();
            if t.is_empty() || t.chars().count() > 64 {
                return Err(AppError::BadRequest(
                    "Tên vùng phải dài từ 1 đến 64 ký tự".into(),
                ));
            }
            t
        }
        None => current.name,
    };
    let next_type = match req.zone_type {
        Some(ref zt) => validate_zone_type(zt)?,
        None => current.zone_type,
    };
    let next_poly = match req.polygon_norm {
        Some(ref pts) => validate_normalized_polygon(pts)?,
        None => current.polygon_norm,
    };
    let next_labels = req.target_labels.unwrap_or(current.target_labels);
    let next_conf = req
        .min_confidence
        .unwrap_or(current.min_confidence)
        .clamp(0.0, 1.0);
    let next_color = match req.color_hex {
        Some(ref c) => validate_color_hex(Some(c), &next_type)?,
        None => current.color_hex,
    };
    let next_enabled = req.enabled.unwrap_or(current.enabled);

    let poly_json =
        serde_json::to_string(&next_poly).map_err(|e| AppError::Internal(e.to_string()))?;
    let labels_json =
        serde_json::to_string(&next_labels).map_err(|e| AppError::Internal(e.to_string()))?;

    let name_c = next_name.clone();
    let type_c = next_type.clone();
    let color_c = next_color.clone();
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE zones SET name = ?1, zone_type = ?2, polygon_norm_json = ?3, \
                 target_labels_json = ?4, min_confidence = ?5, color_hex = ?6, enabled = ?7 \
                 WHERE id = ?8",
                params![
                    name_c,
                    type_c,
                    poly_json,
                    labels_json,
                    next_conf,
                    color_c,
                    i64::from(next_enabled),
                    zone_id
                ],
            )?;
            Ok(())
        })
        .await?;

    invalidate_camera_zone_and_snapshot_cache(state, current.camera_id).await;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "zones",
        "zone_updated",
        Some(zone_id.to_string()),
        &actor.client_ip,
        json!({ "camera_id": current.camera_id, "enabled": next_enabled }),
    );

    Ok(ZoneDto {
        id: zone_id,
        camera_id: current.camera_id,
        name: next_name,
        zone_type: next_type,
        polygon_norm: next_poly,
        target_labels: next_labels,
        min_confidence: next_conf,
        color_hex: next_color,
        enabled: next_enabled,
        created_at: current.created_at,
    })
}

pub async fn delete_zone(state: &AppState, actor: &AuthUser, zone_id: i64) -> Result<(), AppError> {
    let camera_id = lookup_zone_camera_id(&state.pool, zone_id)?;
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute("DELETE FROM zones WHERE id = ?1", params![zone_id])?;
            Ok(())
        })
        .await?;

    invalidate_camera_zone_and_snapshot_cache(state, camera_id).await;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "zones",
        "zone_deleted",
        Some(zone_id.to_string()),
        &actor.client_ip,
        json!({ "camera_id": camera_id }),
    );
    Ok(())
}
