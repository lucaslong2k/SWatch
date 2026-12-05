use std::fs;
use std::path::Path;
use std::time::Duration;

use rusqlite::params;

use crate::app_state::AppState;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::db::sqlite_pool::SqlitePool;
use crate::events::event_bus::EventBus;
use crate::events::system_event::SystemEvent;
use crate::middlewares::audit_logger::log_audit_event;
use crate::utils::api_response::AppError;
use crate::utils::path_validator::resolve_inside_base;
use crate::utils::time_formatter::unix_now_ms;

use super::storage_pool::check_volume_health;

#[derive(Debug, Clone)]
pub struct PruneOutcome {
    pub deleted_segments: usize,
    pub freed_bytes: u64,
    pub paused_for_safety_floor: bool,
    pub meta_missing: bool,
    pub volume_offline: bool,
}

#[derive(Debug, Clone)]
struct VolumePolicy {
    uuid: String,
    mount_path: String,
    max_quota_bytes: u64,
    reserved_free_bytes: u64,
    min_free_percent: f64,
    retention_continuous_days: i64,
    retention_event_days: i64,
    prev_status: String,
}

/// Enforces OS Disk Safety Floor (`min_free_percent` / `reserved_free_bytes`), 2-tier retention,
/// and `.swatch_volume_meta` guard while strictly preserving every `is_pinned = 1` segment.
pub fn enforce_volume_safety_and_prune(
    pool: &SqlitePool,
    writer: &DbBatchWriter,
    event_bus: &EventBus,
    volume_id: i64,
    db_uuid: &str,
) -> Result<PruneOutcome, AppError> {
    let policy = pool.read(|conn| {
        conn.query_row(
            "SELECT uuid, mount_path, max_quota_bytes, reserved_free_bytes, min_free_percent, \
             retention_continuous_days, retention_event_days, status \
             FROM storage_volumes WHERE id = ?1",
            params![volume_id],
            |r| {
                Ok(VolumePolicy {
                    uuid: r.get(0)?,
                    mount_path: r.get(1)?,
                    max_quota_bytes: r.get::<_, i64>(2)?.max(0) as u64,
                    reserved_free_bytes: r.get::<_, i64>(3)?.max(0) as u64,
                    min_free_percent: r.get::<_, f64>(4)?,
                    retention_continuous_days: r.get(5)?,
                    retention_event_days: r.get(6)?,
                    prev_status: r.get(7)?,
                })
            },
        )
        .map_err(AppError::from)
    })?;

    let data_dir = pool.db_path().parent().map(Path::to_path_buf);
    let mount_path = Path::new(&policy.mount_path);
    let health = check_volume_health(
        mount_path,
        &policy.uuid,
        db_uuid,
        policy.min_free_percent,
        policy.reserved_free_bytes,
    )?;

    if !health.mount_accessible {
        writer.exec_blocking(move |conn| {
            conn.execute(
                "UPDATE storage_volumes SET status = 'offline' WHERE id = ?1",
                params![volume_id],
            )?;
            Ok(())
        })?;
        if policy.prev_status != "offline" {
            event_bus.publish(SystemEvent::StorageVolumeOffline {
                volume_id,
                mount_path: policy.mount_path.clone(),
                reason: "unmounted".to_string(),
            });
            log_audit_event(
                writer,
                None,
                "system",
                "storage",
                "volume_offline",
                Some(volume_id.to_string()),
                "127.0.0.1",
                serde_json::json!({ "mount_path": policy.mount_path, "reason": "unmounted" }),
            );
        }
        return Ok(PruneOutcome {
            deleted_segments: 0,
            freed_bytes: 0,
            paused_for_safety_floor: true,
            meta_missing: true,
            volume_offline: true,
        });
    }

    if !health.meta_valid {
        writer.exec_blocking(move |conn| {
            conn.execute(
                "UPDATE storage_volumes SET status = 'missing_meta' WHERE id = ?1",
                params![volume_id],
            )?;
            Ok(())
        })?;
        if policy.prev_status != "missing_meta" {
            event_bus.publish(SystemEvent::StorageVolumeOffline {
                volume_id,
                mount_path: policy.mount_path.clone(),
                reason: "missing_meta".to_string(),
            });
            event_bus.publish(SystemEvent::StorageSafetyFloorHit {
                volume_id,
                mount_path: policy.mount_path.clone(),
                free_percent: health.disk.free_percent,
                paused: true,
            });
            log_audit_event(
                writer,
                None,
                "system",
                "storage",
                "volume_meta_missing",
                Some(volume_id.to_string()),
                "127.0.0.1",
                serde_json::json!({ "mount_path": policy.mount_path }),
            );
        }
        return Ok(PruneOutcome {
            deleted_segments: 0,
            freed_bytes: 0,
            paused_for_safety_floor: true,
            meta_missing: true,
            volume_offline: false,
        });
    }

    let mut deleted_segments = 0usize;
    let mut freed_bytes = 0u64;
    let now_ms = unix_now_ms();
    let cont_cutoff_ms = now_ms - policy.retention_continuous_days.max(1) * 86_400_000;
    let event_cutoff_ms = now_ms - policy.retention_event_days.max(1) * 86_400_000;

    // 1. Prune segments past 2-tier retention (NEVER delete is_pinned = 1 or in_progress)
    let expired: Vec<(i64, String, u64)> = pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, relative_path, size_bytes FROM recording_segments \
             WHERE volume_id = ?1 AND is_pinned = 0 AND status != 'in_progress' \
             AND ((has_events = 0 AND end_time_ms < ?2) OR (has_events = 1 AND end_time_ms < ?3)) \
             ORDER BY end_time_ms ASC LIMIT 200",
        )?;
        let rows = stmt
            .query_map(params![volume_id, cont_cutoff_ms, event_cutoff_ms], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?.max(0) as u64,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;

    for (seg_id, rel_path, size) in expired {
        delete_one_segment(pool, writer, data_dir.as_deref(), mount_path, seg_id, &rel_path)?;
        deleted_segments += 1;
        freed_bytes += size;
    }

    // 2. Prune FIFO while Safety Floor or max_quota_bytes is breached (again NEVER touching is_pinned = 1)
    let mut current_health = check_volume_health(
        mount_path,
        &policy.uuid,
        db_uuid,
        policy.min_free_percent,
        policy.reserved_free_bytes,
    )?;

    let mut volume_used_bytes: u64 = pool.read(|conn| {
        conn.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM recording_segments WHERE volume_id = ?1",
            params![volume_id],
            |r| Ok(r.get::<_, i64>(0)?.max(0) as u64),
        )
        .map_err(AppError::from)
    })?;

    while current_health.safety_floor_reached
        || (policy.max_quota_bytes > 0 && volume_used_bytes > policy.max_quota_bytes)
    {
        let candidates: Vec<(i64, String, u64)> = pool.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, relative_path, size_bytes FROM recording_segments \
                 WHERE volume_id = ?1 AND is_pinned = 0 AND status != 'in_progress' \
                 ORDER BY has_events ASC, end_time_ms ASC LIMIT 32",
            )?;
            let rows = stmt
                .query_map(params![volume_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?.max(0) as u64,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;

        if candidates.is_empty() {
            break;
        }

        for (seg_id, rel_path, size) in candidates {
            delete_one_segment(pool, writer, data_dir.as_deref(), mount_path, seg_id, &rel_path)?;
            deleted_segments += 1;
            freed_bytes += size;
            volume_used_bytes = volume_used_bytes.saturating_sub(size);
        }

        current_health = check_volume_health(
            mount_path,
            &policy.uuid,
            db_uuid,
            policy.min_free_percent,
            policy.reserved_free_bytes,
        )?;
        if !current_health.safety_floor_reached
            && !(policy.max_quota_bytes > 0 && volume_used_bytes > policy.max_quota_bytes)
        {
            break;
        }
    }

    let paused = current_health.safety_floor_reached;
    let new_status = if paused { "full_paused" } else { "online" };
    writer.exec_blocking(move |conn| {
        conn.execute(
            "UPDATE storage_volumes SET status = ?1 WHERE id = ?2",
            params![new_status, volume_id],
        )?;
        Ok(())
    })?;

    if paused {
        event_bus.publish(SystemEvent::StorageSafetyFloorHit {
            volume_id,
            mount_path: policy.mount_path.clone(),
            free_percent: current_health.disk.free_percent,
            paused: true,
        });
        event_bus.publish(SystemEvent::StorageFloorReached {
            volume_id,
            mount_path: policy.mount_path.clone(),
            free_percent: current_health.disk.free_percent,
            free_bytes: current_health.disk.free_bytes,
            paused: true,
        });
        if policy.prev_status != "full_paused" {
            log_audit_event(
                writer,
                None,
                "system",
                "storage",
                "os_disk_safety_floor_paused",
                Some(volume_id.to_string()),
                "127.0.0.1",
                serde_json::json!({
                    "mount_path": policy.mount_path,
                    "free_percent": current_health.disk.free_percent,
                    "min_free_percent": policy.min_free_percent,
                }),
            );
        }
    }

    // 3. Prune expired unpinned events and delete their JPEG thumbnails on disk safely
    let expired_events: Vec<(i64, Option<String>)> = pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, thumbnail_path FROM events \
             WHERE is_pinned = 0 AND end_time_ms < ?1 \
             AND camera_id IN (SELECT id FROM cameras WHERE storage_volume_id = ?2) \
             ORDER BY end_time_ms ASC LIMIT 500",
        )?;
        let rows = stmt
            .query_map(params![event_cutoff_ms, volume_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;
    if !expired_events.is_empty() {
        let mut ids_to_del = Vec::with_capacity(expired_events.len());
        for (ev_id, thumb_opt) in expired_events {
            if let Some(ref rel) = thumb_opt {
                remove_event_thumbnail_file(data_dir.as_deref(), mount_path, rel);
            }
            ids_to_del.push(ev_id);
        }
        writer.exec_blocking(move |conn| {
            let mut stmt = conn.prepare("DELETE FROM events WHERE id = ?1 AND is_pinned = 0")?;
            for eid in ids_to_del {
                stmt.execute(params![eid])?;
            }
            Ok(())
        })?;
    }

    // 4. Bound long-term audit_logs retention (<= 90 days and max 10,000 newest rows)
    let audit_cutoff_ms = now_ms - 90 * 86_400_000;
    writer.exec_blocking(move |conn| {
        conn.execute(
            "DELETE FROM audit_logs \
             WHERE created_at < ?1 \
                OR id NOT IN (SELECT id FROM audit_logs ORDER BY created_at DESC, id DESC LIMIT 10000)",
            params![audit_cutoff_ms],
        )?;
        Ok(())
    })?;

    Ok(PruneOutcome {
        deleted_segments,
        freed_bytes,
        paused_for_safety_floor: paused,
        meta_missing: false,
        volume_offline: false,
    })
}

/// Spawns a 60-second background task checking `.swatch_volume_meta`, OS Disk Safety Floor, and
/// 2-tier retention across all configured `storage_volumes`.
pub fn spawn_storage_pruner_loop(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            let vol_ids: Vec<i64> = state
                .pool
                .read(|conn| {
                    let mut stmt = conn.prepare("SELECT id FROM storage_volumes ORDER BY id ASC")?;
                    let rows = stmt
                        .query_map([], |r| r.get::<_, i64>(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(rows)
                })
                .unwrap_or_default();

            for vol_id in vol_ids {
                let pool = state.pool.clone();
                let writer = state.writer.clone();
                let bus = state.event_bus.clone();
                let db_uuid = state.db_uuid.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Err(err) =
                        enforce_volume_safety_and_prune(&pool, &writer, &bus, vol_id, &db_uuid)
                    {
                        tracing::warn!("Storage pruner error for volume #{vol_id}: {err}");
                    }
                })
                .await;
            }
        }
    })
}

fn remove_event_thumbnail_file(data_dir: Option<&Path>, mount_path: &Path, thumb_rel: &str) {
    let trimmed = thumb_rel.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(dir) = data_dir
        && let Ok(abs) = resolve_inside_base(dir, trimmed)
        && abs.exists()
    {
        let _ = fs::remove_file(&abs);
    }
    if let Ok(abs) = resolve_inside_base(mount_path, trimmed)
        && abs.exists()
    {
        let _ = fs::remove_file(&abs);
    }
}

fn delete_one_segment(
    pool: &SqlitePool,
    writer: &DbBatchWriter,
    data_dir: Option<&Path>,
    mount_path: &Path,
    seg_id: i64,
    rel_path: &str,
) -> Result<(), AppError> {
    if let Ok(abs) = resolve_inside_base(mount_path, rel_path)
        && abs.exists()
    {
        let _ = fs::remove_file(&abs);
    }
    let seg_thumbs: Vec<String> = pool
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT thumbnail_path FROM events \
                 WHERE segment_id = ?1 AND is_pinned = 0 AND thumbnail_path IS NOT NULL",
            )?;
            let rows = stmt
                .query_map(params![seg_id], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap_or_default();
    for thumb in seg_thumbs {
        remove_event_thumbnail_file(data_dir, mount_path, &thumb);
    }
    writer.exec_blocking(move |conn| {
        conn.execute(
            "DELETE FROM events WHERE segment_id = ?1 AND is_pinned = 0",
            params![seg_id],
        )?;
        conn.execute("DELETE FROM recording_segments WHERE id = ?1", params![seg_id])?;
        Ok(())
    })
}
