use std::path::Path;

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::app_state::AppState;
use crate::cli::install_manifest::InstallManifest;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::modules::cameras::camera_service::restart_camera_worker;
use crate::utils::api_response::{ApiResponse, ApiResult, AppError};
use crate::utils::path_validator::{normalize_clean_path, validate_volume_mount_path};
use crate::utils::time_formatter::unix_now_ms;

use super::fifo_pruner::enforce_volume_safety_and_prune;
use super::storage_grant::{
    StorageBrowseResponseDto, browse_storage_locations, ensure_volume_writable,
};
use super::storage_pool::check_volume_health;

#[derive(Debug, Serialize)]
pub struct StorageVolumeDto {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub mount_path: String,
    pub max_quota_bytes: i64,
    pub reserved_free_bytes: i64,
    pub min_free_percent: f64,
    pub retention_continuous_days: i64,
    pub retention_event_days: i64,
    pub status: String,
    pub is_default: bool,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub free_percent: f64,
    pub safety_floor_reached: bool,
    pub meta_valid: bool,
    pub segment_count: i64,
    pub swatch_used_bytes: i64,
}

#[derive(Debug, Deserialize)]
pub struct CreateVolumeRequest {
    pub name: String,
    pub mount_path: String,
    pub max_quota_bytes: Option<i64>,
    pub reserved_free_bytes: Option<i64>,
    pub min_free_percent: Option<f64>,
    pub retention_continuous_days: Option<i64>,
    pub retention_event_days: Option<i64>,
    pub is_default: Option<bool>,
    #[serde(default)]
    pub apply_to_existing_cameras: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct SetDefaultVolumeRequest {
    #[serde(default)]
    pub apply_to_existing_cameras: bool,
}

#[derive(Debug, Serialize)]
pub struct SetDefaultVolumeOutcomeDto {
    pub volume_id: i64,
    pub is_default: bool,
    pub updated_cameras: usize,
    pub reloaded_workers: usize,
}

#[derive(Debug, Deserialize)]
pub struct BrowseStorageQuery {
    pub path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateVolumeRequest {
    pub name: Option<String>,
    pub max_quota_bytes: Option<i64>,
    pub reserved_free_bytes: Option<i64>,
    pub min_free_percent: Option<f64>,
    pub retention_continuous_days: Option<i64>,
    pub retention_event_days: Option<i64>,
    pub is_default: Option<bool>,
}

fn ensure_admin(user: &AuthUser) -> Result<(), AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "Chỉ admin mới được cấu hình vùng lưu trữ".into(),
        ));
    }
    Ok(())
}

pub fn list_volumes_with_health(state: &AppState) -> Result<Vec<StorageVolumeDto>, AppError> {
    let rows = state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT v.id, v.uuid, v.name, v.mount_path, v.max_quota_bytes, v.reserved_free_bytes, \
             v.min_free_percent, v.retention_continuous_days, v.retention_event_days, v.status, \
             v.is_default, \
             (SELECT COUNT(*) FROM recording_segments r WHERE r.volume_id = v.id), \
             (SELECT COALESCE(SUM(size_bytes), 0) FROM recording_segments r WHERE r.volume_id = v.id) \
             FROM storage_volumes v ORDER BY v.is_default DESC, v.id ASC",
        )?;
        let items = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, f64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, i64>(10)? == 1,
                    r.get::<_, i64>(11)?,
                    r.get::<_, i64>(12)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(items)
    })?;

    let mut out = Vec::with_capacity(rows.len());
    for (
        id,
        uuid,
        name,
        mount_path,
        max_quota_bytes,
        reserved_free_bytes,
        min_free_percent,
        ret_cont,
        ret_ev,
        status,
        is_default,
        segment_count,
        swatch_used_bytes,
    ) in rows
    {
        let clean_mount = normalize_clean_path(Path::new(&mount_path))
            .to_string_lossy()
            .to_string();
        let health = check_volume_health(
            Path::new(&clean_mount),
            &uuid,
            &state.db_uuid,
            min_free_percent,
            reserved_free_bytes.max(0) as u64,
        )
        .ok();
        let effective_status = match health.as_ref() {
            Some(h) if !h.mount_accessible => "offline".to_string(),
            Some(h) if !h.meta_valid => "missing_meta".to_string(),
            _ => status,
        };
        out.push(StorageVolumeDto {
            id,
            uuid,
            name,
            mount_path: clean_mount,
            max_quota_bytes,
            reserved_free_bytes,
            min_free_percent,
            retention_continuous_days: ret_cont,
            retention_event_days: ret_ev,
            status: effective_status,
            is_default,
            total_bytes: health.as_ref().map(|h| h.disk.total_bytes).unwrap_or(0),
            free_bytes: health.as_ref().map(|h| h.disk.free_bytes).unwrap_or(0),
            free_percent: health.as_ref().map(|h| h.disk.free_percent).unwrap_or(0.0),
            safety_floor_reached: health
                .as_ref()
                .map(|h| h.safety_floor_reached)
                .unwrap_or(false),
            meta_valid: health.as_ref().map(|h| h.meta_valid).unwrap_or(false),
            segment_count,
            swatch_used_bytes,
        });
    }
    Ok(out)
}

pub async fn handle_list_volumes(
    State(state): State<AppState>,
    _user: AuthUser,
) -> ApiResult<Vec<StorageVolumeDto>> {
    Ok(ApiResponse::ok(list_volumes_with_health(&state)?, "OK"))
}

fn sync_manifest_volume(state: &AppState, volume_id: i64, is_default: bool) {
    let mount = state
        .pool
        .read(move |conn| {
            conn.query_row(
                "SELECT mount_path FROM storage_volumes WHERE id = ?1",
                params![volume_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(AppError::from)
        })
        .ok()
        .flatten();
    if let Some(mount) = mount
        && let Err(e) = InstallManifest::sync_volume(&state.data_dir, Path::new(&mount), is_default)
    {
        tracing::warn!("Không đồng bộ được install-manifest.json cho ổ lưu trữ {mount}: {e}");
    }
}

pub async fn handle_create_volume(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreateVolumeRequest>,
) -> ApiResult<StorageVolumeDto> {
    ensure_admin(&user)?;
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::BadRequest("Tên vùng lưu trữ không được để trống".into()));
    }
    let abs_path = validate_volume_mount_path(&req.mount_path)?;
    let mount_str = abs_path.to_string_lossy().to_string();
    let vol_uuid = Uuid::new_v4().to_string();
    let now_ms = unix_now_ms();
    let min_free_pct = req.min_free_percent.unwrap_or(10.0).clamp(5.0, 50.0);
    let reserved = req.reserved_free_bytes.unwrap_or(0).max(0);
    let max_quota = req.max_quota_bytes.unwrap_or(0).max(0);
    let ret_cont = req.retention_continuous_days.unwrap_or(7).clamp(1, 3650);
    let ret_ev = req.retention_event_days.unwrap_or(30).clamp(1, 3650);
    let is_def = req.is_default.unwrap_or(false);
    let apply_existing = req.apply_to_existing_cameras;

    ensure_volume_writable(&abs_path, &vol_uuid, &state.db_uuid, now_ms)?;

    let vol_uuid_c = vol_uuid.clone();
    let mount_c = mount_str.clone();
    let name_c = name.clone();
    let id = state
        .writer
        .exec_immediate(move |conn| {
            if is_def {
                conn.execute("UPDATE storage_volumes SET is_default = 0", [])?;
            }
            conn.execute(
                "INSERT INTO storage_volumes(uuid, name, mount_path, max_quota_bytes, \
                 reserved_free_bytes, min_free_percent, retention_continuous_days, \
                 retention_event_days, status, is_default, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'online', ?9, ?10)",
                params![
                    vol_uuid_c,
                    name_c,
                    mount_c,
                    max_quota,
                    reserved,
                    min_free_pct,
                    ret_cont,
                    ret_ev,
                    i64::from(is_def),
                    now_ms
                ],
            )?;
            let new_id = conn.last_insert_rowid();
            if is_def {
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) \
                     VALUES('default_storage_volume_id', ?1, 'int', ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![new_id.to_string(), now_ms],
                )?;
            }
            Ok(new_id)
        })
        .await?;

    sync_manifest_volume(&state, id, is_def);
    if is_def && apply_existing {
        let _ = apply_default_volume_to_cameras(&state, id, now_ms).await?;
    }

    log_audit_event(
        &state.writer,
        Some(user.user_id),
        user.username,
        "storage",
        "volume_created",
        Some(id.to_string()),
        user.client_ip,
        json!({
            "mount_path": mount_str,
            "is_default": is_def,
            "apply_to_existing_cameras": is_def && apply_existing,
        }),
    );

    let list = list_volumes_with_health(&state)?;
    let dto = list
        .into_iter()
        .find(|v| v.id == id)
        .ok_or_else(|| AppError::Internal("Không tìm thấy volume vừa tạo".into()))?;
    Ok(ApiResponse::ok(dto, "Đã thêm vùng lưu trữ"))
}

async fn apply_default_volume_to_cameras(
    state: &AppState,
    volume_id: i64,
    now_ms: i64,
) -> Result<(usize, usize), AppError> {
    let affected: Vec<(i64, bool)> = state
        .writer
        .exec_immediate(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, enabled FROM cameras WHERE storage_volume_id != ?1 ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map(params![volume_id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? == 1))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if !rows.is_empty() {
                conn.execute(
                    "UPDATE cameras SET storage_volume_id = ?1 WHERE storage_volume_id != ?1",
                    params![volume_id],
                )?;
            }
            conn.execute(
                "INSERT INTO settings(key, value, value_type, updated_at) \
                 VALUES('default_storage_volume_id', ?1, 'int', ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![volume_id.to_string(), now_ms],
            )?;
            Ok(rows)
        })
        .await?;

    let updated_cameras = affected.len();
    let mut reloaded_workers = 0usize;
    for (cam_id, enabled) in affected {
        if enabled && restart_camera_worker(state, cam_id).await.is_ok() {
            reloaded_workers += 1;
        }
    }
    Ok((updated_cameras, reloaded_workers))
}

pub async fn handle_set_default_volume(
    State(state): State<AppState>,
    user: AuthUser,
    AxumPath(id): AxumPath<i64>,
    body: Option<Json<SetDefaultVolumeRequest>>,
) -> ApiResult<SetDefaultVolumeOutcomeDto> {
    ensure_admin(&user)?;
    let apply_existing = body.map(|Json(r)| r.apply_to_existing_cameras).unwrap_or(false);
    let now_ms = unix_now_ms();

    let vol_row: Option<(String, String)> = state.pool.read(|conn| {
        conn.query_row(
            "SELECT uuid, mount_path FROM storage_volumes WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(AppError::from)
    })?;
    let Some((vol_uuid, mount_str)) = vol_row else {
        return Err(AppError::NotFound("Không tìm thấy vùng lưu trữ".into()));
    };

    let abs_path = normalize_clean_path(Path::new(&mount_str));
    ensure_volume_writable(&abs_path, &vol_uuid, &state.db_uuid, now_ms)?;

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute("UPDATE storage_volumes SET is_default = 0", [])?;
            conn.execute(
                "UPDATE storage_volumes SET is_default = 1 WHERE id = ?1",
                params![id],
            )?;
            conn.execute(
                "INSERT INTO settings(key, value, value_type, updated_at) \
                 VALUES('default_storage_volume_id', ?1, 'int', ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![id.to_string(), now_ms],
            )?;
            Ok(())
        })
        .await?;

    let (updated_cameras, reloaded_workers) = if apply_existing {
        apply_default_volume_to_cameras(&state, id, now_ms).await?
    } else {
        (0, 0)
    };

    sync_manifest_volume(&state, id, true);
    log_audit_event(
        &state.writer,
        Some(user.user_id),
        user.username,
        "storage",
        "volume_set_default",
        Some(id.to_string()),
        user.client_ip,
        json!({
            "apply_to_existing_cameras": apply_existing,
            "updated_cameras": updated_cameras,
            "reloaded_workers": reloaded_workers,
        }),
    );

    Ok(ApiResponse::ok(
        SetDefaultVolumeOutcomeDto {
            volume_id: id,
            is_default: true,
            updated_cameras,
            reloaded_workers,
        },
        "Đã đặt làm vị trí lưu mặc định",
    ))
}

pub async fn handle_browse_storage(
    State(state): State<AppState>,
    user: AuthUser,
    Query(query): Query<BrowseStorageQuery>,
) -> ApiResult<StorageBrowseResponseDto> {
    ensure_admin(&user)?;
    let data_dir = state.data_dir.clone();
    let req_path = query.path;
    let res = tokio::task::spawn_blocking(move || {
        browse_storage_locations(&data_dir, req_path.as_deref())
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;
    Ok(ApiResponse::ok(res, "OK"))
}

pub async fn handle_update_volume(
    State(state): State<AppState>,
    user: AuthUser,
    AxumPath(id): AxumPath<i64>,
    Json(req): Json<UpdateVolumeRequest>,
) -> ApiResult<()> {
    ensure_admin(&user)?;
    let min_pct = req.min_free_percent.map(|p| p.clamp(5.0, 50.0));
    let makes_default = req.is_default == Some(true);
    state
        .writer
        .exec_immediate(move |conn| {
            if req.is_default == Some(true) {
                conn.execute("UPDATE storage_volumes SET is_default = 0", [])?;
            }
            let updated = conn.execute(
                "UPDATE storage_volumes SET \
                 name = COALESCE(?1, name), \
                 max_quota_bytes = COALESCE(?2, max_quota_bytes), \
                 reserved_free_bytes = COALESCE(?3, reserved_free_bytes), \
                 min_free_percent = COALESCE(?4, min_free_percent), \
                 retention_continuous_days = COALESCE(?5, retention_continuous_days), \
                 retention_event_days = COALESCE(?6, retention_event_days), \
                 is_default = COALESCE(?7, is_default) \
                 WHERE id = ?8",
                params![
                    req.name,
                    req.max_quota_bytes,
                    req.reserved_free_bytes,
                    min_pct,
                    req.retention_continuous_days,
                    req.retention_event_days,
                    req.is_default.map(i64::from),
                    id
                ],
            )?;
            if updated == 0 {
                return Err(AppError::NotFound("Không tìm thấy vùng lưu trữ".into()));
            }
            Ok(())
        })
        .await?;
    if makes_default {
        sync_manifest_volume(&state, id, true);
    }
    Ok(ApiResponse::ok((), "Đã cập nhật vùng lưu trữ"))
}

pub async fn handle_delete_volume(
    State(state): State<AppState>,
    user: AuthUser,
    AxumPath(id): AxumPath<i64>,
) -> ApiResult<()> {
    ensure_admin(&user)?;
    let mount_path = state
        .writer
        .exec_immediate(move |conn| {
            let mount_path: Option<String> = conn
                .query_row(
                    "SELECT mount_path FROM storage_volumes WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            let in_use: i64 = conn.query_row(
                "SELECT COUNT(*) FROM cameras WHERE storage_volume_id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            if in_use > 0 {
                return Err(AppError::BadRequest(
                    "Không thể xóa vùng lưu trữ đang gắn với camera".into(),
                ));
            }
            let deleted = conn.execute("DELETE FROM storage_volumes WHERE id = ?1", params![id])?;
            if deleted == 0 {
                return Err(AppError::NotFound("Không tìm thấy vùng lưu trữ".into()));
            }
            Ok(mount_path)
        })
        .await?;
    if let Some(mount) = mount_path
        && let Err(e) = InstallManifest::unsync_volume(&state.data_dir, Path::new(&mount))
    {
        tracing::warn!("Không đồng bộ được install-manifest.json khi xóa ổ lưu trữ {mount}: {e}");
    }
    Ok(ApiResponse::ok((), "Đã xóa vùng lưu trữ"))
}

pub async fn handle_prune_volume(
    State(state): State<AppState>,
    user: AuthUser,
    AxumPath(id): AxumPath<i64>,
) -> ApiResult<serde_json::Value> {
    ensure_admin(&user)?;
    let pool = state.pool.clone();
    let writer = state.writer.clone();
    let bus = state.event_bus.clone();
    let db_uuid = state.db_uuid.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        enforce_volume_safety_and_prune(&pool, &writer, &bus, id, &db_uuid)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;

    Ok(ApiResponse::ok(
        json!({
            "deleted_segments": outcome.deleted_segments,
            "freed_bytes": outcome.freed_bytes,
            "paused_for_safety_floor": outcome.paused_for_safety_floor,
            "meta_missing": outcome.meta_missing,
        }),
        "Đã kiểm tra sàn an toàn và dọn dẹp vùng lưu trữ",
    ))
}
