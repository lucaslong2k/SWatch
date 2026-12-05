use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::utils::api_response::{ApiResponse, ApiResult, AppError};
use crate::utils::time_formatter::unix_now_ms;

use super::smart_disk_monitor::SmartDiskReport;
use super::watchdog_service::{HardwareHealthSnapshot, run_smart_scan_and_update};

#[derive(Debug, Deserialize)]
pub struct HealthHistoryQuery {
    pub hours: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct HealthSampleDto {
    pub timestamp_ms: i64,
    pub cpu_usage_pct: f64,
    pub mem_used_mb: f64,
    pub disk_write_bps: i64,
    pub cpu_temp_c: Option<f64>,
    pub ac_online: bool,
    pub battery_pct: Option<f64>,
    pub active_cameras: i64,
    pub dropped_frames: i64,
}

#[derive(Debug, Serialize)]
pub struct HealthHistoryDto {
    pub hours: i64,
    pub samples: Vec<HealthSampleDto>,
}

#[derive(Debug, Serialize)]
pub struct SmartScanResponseDto {
    pub smart_disks: Vec<SmartDiskReport>,
}

pub async fn handle_get_hardware_health(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<HardwareHealthSnapshot> {
    let mut snap = state
        .hardware_snapshot
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();

    if !user.is_admin() {
        for disk in &mut snap.smart_disks {
            disk.mount_paths.clear();
            disk.device = "disk".to_string();
        }
    }
    Ok(ApiResponse::ok(snap, "OK"))
}

pub async fn handle_get_health_history(
    State(state): State<AppState>,
    _user: AuthUser,
    Query(query): Query<HealthHistoryQuery>,
) -> ApiResult<HealthHistoryDto> {
    let hours = query.hours.unwrap_or(24).clamp(1, 168);
    let since_ms = unix_now_ms() - hours * 3_600_000;

    let samples = state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT timestamp_ms, cpu_usage_pct, mem_used_mb, disk_write_bps, \
             cpu_temp_c, ac_online, battery_pct, active_cameras, dropped_frames \
             FROM system_health WHERE timestamp_ms >= ?1 ORDER BY timestamp_ms ASC LIMIT 2000",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![since_ms], |r| {
                Ok(HealthSampleDto {
                    timestamp_ms: r.get(0)?,
                    cpu_usage_pct: r.get(1)?,
                    mem_used_mb: r.get(2)?,
                    disk_write_bps: r.get(3)?,
                    cpu_temp_c: r.get(4)?,
                    ac_online: r.get::<_, i64>(5)? == 1,
                    battery_pct: r.get(6)?,
                    active_cameras: r.get(7)?,
                    dropped_frames: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;

    Ok(ApiResponse::ok(HealthHistoryDto { hours, samples }, "OK"))
}

pub async fn handle_trigger_smart_scan(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<SmartScanResponseDto> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "Chỉ admin mới có quyền quét S.M.A.R.T ổ đĩa".into(),
        ));
    }
    let smart_disks = run_smart_scan_and_update(&state).await;
    Ok(ApiResponse::ok(
        SmartScanResponseDto { smart_disks },
        "Đã hoàn tất kiểm tra S.M.A.R.T",
    ))
}
