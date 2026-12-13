use std::sync::OnceLock;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app_state::AppState;
use crate::cli::cli_config_ops::validate_public_setting_kv;
use crate::config::app_config::{SystemSettingsDto, WatchdogSettingsCache, read_system_settings};
use crate::config::config_backup_service::{
    ConfigBackupEnvelope, RestoreSummaryDto, export_config_backup, restore_config_backup,
};
use crate::config::hardware_profile::HardwareProfile;
use crate::db::schema_migrator::current_schema_version;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::trusted_proxy_extractor::parse_trusted_proxies;
use crate::modules::cameras::camera_service::{
    CameraDto, list_cameras, start_all_enabled_cameras, stop_all_camera_workers,
};
use crate::modules::storage::storage_controller::{
    StorageVolumeDto, list_volumes_with_health, redact_volumes_for_role,
};
use crate::utils::api_response::{ApiResponse, ApiResult, AppError};
use crate::utils::executable_finder::find_in_path;
use crate::utils::time_formatter::unix_now_ms;

use super::updater_service::{
    CURRENT_VERSION, UpdatePolicySettingsRequest, UpdateStatusDto, apply_pending_update,
    check_for_updates, detect_runtime_environment, get_update_status, update_policy_settings,
};

#[derive(Debug, Serialize)]
pub struct HealthCheckDto {
    pub status: &'static str,
    pub version: String,
    pub uptime_secs: u64,
    pub schema_version: i64,
}

#[derive(Debug, Serialize)]
pub struct SystemInfoDto {
    pub version: String,
    pub api_version: String,
    pub db_uuid: String,
    pub environment: String,
    pub host_os: String,
    pub host_arch: String,
    pub cpu_cores: usize,
    pub ram_total_mb: u64,
}

#[derive(Debug, Serialize)]
pub struct SystemOverviewDto {
    pub version: String,
    pub api_version: String,
    pub hardware: HardwareProfile,
    pub cpu_usage_pct: f64,
    pub load_avg_1m: f64,
    pub process_rss_mb: f64,
    pub total_bitrate_kbps: u64,
    pub storage_used_pct: f64,
    pub storage_used_bytes: u64,
    pub storage_total_bytes: u64,
    pub cameras: Vec<CameraDto>,
    pub volumes: Vec<StorageVolumeDto>,
    pub total_segments: i64,
    pub recovered_segments: i64,
    pub go2rtc_whep_available: bool,
    pub ffmpeg_available: bool,
    pub offsite_s3_enabled: bool,
}

static FFMPEG_AVAILABLE_CACHE: OnceLock<bool> = OnceLock::new();

fn is_ffmpeg_available() -> bool {
    *FFMPEG_AVAILABLE_CACHE.get_or_init(|| find_in_path("ffmpeg").is_some())
}

#[derive(Debug, Deserialize)]
pub struct UpdateSettingsRequest {
    pub trusted_proxies: Option<Vec<String>>,
    pub prerecord_secs: Option<i64>,
    pub prerecord_ram_limit_pct: Option<i64>,
    pub default_rotate_secs: Option<i64>,
    pub segment_duration_secs: Option<i64>,
    pub server_port: Option<i64>,
    pub alert_mode: Option<String>,
    pub low_battery_pct: Option<i64>,
    pub eco_mode_auto: Option<bool>,
    pub health_retention_days: Option<i64>,
    pub webrtc_public_ip: Option<String>,
    pub webrtc_udp_port_range: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpsertSettingKvRequest {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Serialize)]
pub struct UpsertSettingKvDto {
    pub key: String,
    pub value: String,
    pub value_type: String,
}

#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    pub category: Option<String>,
    pub page: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct AuditLogItemDto {
    pub id: i64,
    pub user_id: Option<i64>,
    pub username: String,
    pub category: String,
    pub action: String,
    pub target_id: Option<String>,
    pub client_ip: String,
    pub details_json: String,
    pub created_at: i64,
}

#[derive(Debug, Serialize)]
pub struct AuditLogPageDto {
    pub total: i64,
    pub page: i64,
    pub limit: i64,
    pub items: Vec<AuditLogItemDto>,
}

fn ensure_admin(user: &AuthUser) -> Result<(), AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "Chỉ admin mới có quyền thực hiện thao tác hệ thống này".into(),
        ));
    }
    Ok(())
}

fn validate_udp_port_range(raw: &str) -> Result<(u16, u16), AppError> {
    let parts: Vec<&str> = raw.split('-').map(str::trim).collect();
    if parts.len() != 2 {
        return Err(AppError::BadRequest(
            "webrtc_udp_port_range phải có dạng min-max (VD: 50000-50100)".into(),
        ));
    }
    let start: u16 = parts[0]
        .parse()
        .map_err(|_| AppError::BadRequest("Cổng bắt đầu UDP WebRTC không hợp lệ".into()))?;
    let end: u16 = parts[1]
        .parse()
        .map_err(|_| AppError::BadRequest("Cổng kết thúc UDP WebRTC không hợp lệ".into()))?;
    if start < 1024 || end <= start {
        return Err(AppError::BadRequest(
            "webrtc_udp_port_range yêu cầu 1024 <= start < end <= 65535".into(),
        ));
    }
    Ok((start, end))
}

pub async fn handle_health(
    State(state): State<AppState>,
) -> Result<Json<HealthCheckDto>, AppError> {
    let schema_version = state
        .pool
        .read(current_schema_version)
        .map_err(|e| AppError::ServiceUnavailable(format!("Cơ sở dữ liệu chưa sẵn sàng: {e}")))?;
    let uptime_secs = unix_now_ms().saturating_sub(state.started_at_ms).max(0) as u64 / 1_000;
    Ok(Json(HealthCheckDto {
        status: "ok",
        version: CURRENT_VERSION.to_string(),
        uptime_secs,
        schema_version,
    }))
}

pub async fn handle_system_info(
    State(state): State<AppState>,
    _user: AuthUser,
) -> ApiResult<SystemInfoDto> {
    let hardware = HardwareProfile::cached();
    Ok(ApiResponse::ok(
        SystemInfoDto {
            version: CURRENT_VERSION.to_string(),
            api_version: "v1".to_string(),
            db_uuid: state.db_uuid.clone(),
            environment: detect_runtime_environment().to_string(),
            host_os: std::env::consts::OS.to_string(),
            host_arch: hardware.host_arch,
            cpu_cores: hardware.cpu_cores,
            ram_total_mb: hardware.ram_total_mb,
        },
        "OK",
    ))
}

pub async fn handle_overview(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<SystemOverviewDto> {
    let hardware = HardwareProfile::cached();
    let cameras = list_cameras(&state, &user).await?;
    let mut volumes = list_volumes_with_health(&state)?;
    redact_volumes_for_role(&mut volumes, user.is_admin());
    let (total_segments, recovered_segments, offsite_s3_enabled): (i64, i64, bool) =
        state.pool.read(|conn| {
            let total: i64 =
                conn.query_row("SELECT COUNT(*) FROM recording_segments", [], |r| r.get(0))?;
            let rec: i64 = conn.query_row(
                "SELECT COUNT(*) FROM recording_segments WHERE status = 'recovered'",
                [],
                |r| r.get(0),
            )?;
            let s3_enabled: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM plugins WHERE plugin_type = 's3_offsite' AND enabled = 1)",
                [],
                |r| r.get(0),
            )?;
            Ok((total, rec, s3_enabled == 1))
        })?;

    let total_bitrate_kbps: u64 = cameras
        .iter()
        .map(|c| {
            c.runtime
                .as_ref()
                .map(|r| r.bitrate_bps / 1000)
                .unwrap_or(0)
        })
        .sum();
    let storage_total_bytes: u64 = volumes.iter().map(|v| v.total_bytes).sum();
    let storage_used_bytes: u64 = volumes
        .iter()
        .map(|v| v.total_bytes.saturating_sub(v.free_bytes))
        .sum();
    let storage_used_pct = if storage_total_bytes > 0 {
        (((storage_used_bytes as f64 / storage_total_bytes as f64) * 1000.0).round() / 10.0)
            .clamp(0.0, 100.0)
    } else {
        0.0
    };

    let go2rtc_whep_available = crate::modules::ingest::go2rtc_bridge::is_go2rtc_whep_available(
        &state.pool,
        &state.master_enc_key,
    );

    Ok(ApiResponse::ok(
        SystemOverviewDto {
            version: CURRENT_VERSION.to_string(),
            api_version: "v1".to_string(),
            cpu_usage_pct: hardware.cpu_usage_pct,
            load_avg_1m: hardware.load_avg_1m,
            process_rss_mb: hardware.process_rss_mb,
            total_bitrate_kbps,
            storage_used_pct,
            storage_used_bytes,
            storage_total_bytes,
            hardware,
            cameras,
            volumes,
            total_segments,
            recovered_segments,
            go2rtc_whep_available,
            ffmpeg_available: is_ffmpeg_available(),
            offsite_s3_enabled,
        },
        "OK",
    ))
}

pub async fn handle_export_config_backup(
    State(state): State<AppState>,
    user: AuthUser,
) -> Result<Response, AppError> {
    ensure_admin(&user)?;
    let envelope = export_config_backup(&state)?;
    let json_bytes =
        serde_json::to_vec_pretty(&envelope).map_err(|e| AppError::Internal(e.to_string()))?;

    log_audit_event(
        &state.writer,
        Some(user.user_id),
        user.username,
        "system",
        "config_backup_exported",
        None,
        user.client_ip,
        json!({}),
    );

    let mut resp = (StatusCode::OK, json_bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"swatch-config-backup.json\""),
    );
    Ok(resp)
}

pub async fn handle_restore_config_backup(
    State(state): State<AppState>,
    user: AuthUser,
    Json(envelope): Json<ConfigBackupEnvelope>,
) -> ApiResult<RestoreSummaryDto> {
    ensure_admin(&user)?;

    let _ = stop_all_camera_workers(&state).await;

    let summary = restore_config_backup(&state, Some(&user), envelope).await?;
    let _ = start_all_enabled_cameras(&state).await;

    Ok(ApiResponse::ok(summary, "Khôi phục cấu hình thành công"))
}

pub async fn handle_get_settings(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<SystemSettingsDto> {
    ensure_admin(&user)?;
    let dto = state.pool.read(read_system_settings)?;
    Ok(ApiResponse::ok(dto, "OK"))
}

pub async fn handle_update_settings(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<UpdateSettingsRequest>,
) -> ApiResult<SystemSettingsDto> {
    ensure_admin(&user)?;
    let now_ms = unix_now_ms();

    let proxies_json = match req.trusted_proxies {
        Some(ref list) => {
            let parsed = parse_trusted_proxies(list);
            if parsed.len() != list.iter().filter(|s| !s.trim().is_empty()).count() {
                return Err(AppError::BadRequest(
                    "trusted_proxies chứa IP hoặc CIDR không hợp lệ".into(),
                ));
            }
            if let Ok(mut guard) = state.trusted_proxies.write() {
                *guard = parsed;
            }
            Some(serde_json::to_string(list).map_err(|e| AppError::Internal(e.to_string()))?)
        }
        None => None,
    };

    let prev_settings = state.pool.read(read_system_settings)?;
    let prerecord_secs = req.prerecord_secs.map(|v| v.clamp(2, 60));
    let prerecord_ram_pct = req.prerecord_ram_limit_pct.map(|v| v.clamp(5, 80));
    let rotate_secs = req
        .segment_duration_secs
        .or(req.default_rotate_secs)
        .map(|v| v.clamp(10, 600));
    let rotate_changed = rotate_secs.is_some_and(|v| v != prev_settings.default_rotate_secs);
    let port = req.server_port.map(|v| v.clamp(1024, 65535));
    let alert_mode = req
        .alert_mode
        .filter(|m| matches!(m.as_str(), "home" | "away" | "night"));
    let low_battery_pct = req.low_battery_pct.map(|v| v.clamp(5, 50));
    let eco_mode_auto = req.eco_mode_auto;
    let health_retention_days = req.health_retention_days.map(|v| v.clamp(1, 90));
    let webrtc_public_ip = req.webrtc_public_ip.map(|s| s.trim().to_string());
    let webrtc_udp_port_range = match req.webrtc_udp_port_range {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if !trimmed.is_empty() {
                validate_udp_port_range(&trimmed)?;
            }
            Some(trimmed)
        }
        None => None,
    };

    state
        .writer
        .exec_immediate(move |conn| {
            let upsert = |k: &str, v: String, vt: &str| -> Result<(), AppError> {
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![k, v, vt, now_ms],
                )?;
                Ok(())
            };
            if let Some(p) = proxies_json {
                upsert("trusted_proxies", p, "json")?;
            }
            if let Some(s) = prerecord_secs {
                upsert("prerecord_secs", s.to_string(), "int")?;
            }
            if let Some(pct) = prerecord_ram_pct {
                upsert("prerecord_ram_limit_pct", pct.to_string(), "int")?;
            }
            if let Some(rot) = rotate_secs {
                upsert("default_rotate_secs", rot.to_string(), "int")?;
                upsert("segment_duration_secs", rot.to_string(), "int")?;
            }
            if let Some(pt) = port {
                upsert("server_port", pt.to_string(), "int")?;
            }
            if let Some(am) = alert_mode {
                upsert("alert_mode", am, "string")?;
            }
            if let Some(lb) = low_battery_pct {
                upsert("low_battery_pct", lb.to_string(), "int")?;
                upsert("eco_battery_pct", lb.to_string(), "int")?;
            }
            if let Some(ea) = eco_mode_auto {
                upsert("eco_mode_auto", if ea { "1" } else { "0" }.to_string(), "bool")?;
            }
            if let Some(hr) = health_retention_days {
                upsert("health_retention_days", hr.to_string(), "int")?;
            }
            if let Some(ref ip) = webrtc_public_ip {
                upsert("webrtc_public_ip", ip.clone(), "string")?;
            }
            if let Some(ref range) = webrtc_udp_port_range {
                upsert("webrtc_udp_port_range", range.clone(), "string")?;
            }
            Ok(())
        })
        .await?;

    if rotate_changed {
        let _ = start_all_enabled_cameras(&state).await;
    }

    log_audit_event(
        &state.writer,
        Some(user.user_id),
        user.username,
        "system",
        "settings_updated",
        None,
        user.client_ip,
        json!({}),
    );

    let updated = state.pool.read(read_system_settings)?;
    if let Ok(mut guard) = state.watchdog_settings.write() {
        *guard = WatchdogSettingsCache::from_system_settings(&updated);
    }
    crate::modules::notifications::alert_mode_service::sync_alert_mode_cache(
        &state,
        &updated.alert_mode,
        updated.alerts_snoozed_until_ms,
    );
    Ok(ApiResponse::ok(updated, "Đã cập nhật cấu hình hệ thống"))
}

pub async fn handle_upsert_setting_kv(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<UpsertSettingKvRequest>,
) -> ApiResult<UpsertSettingKvDto> {
    ensure_admin(&user)?;
    let key = req.key.trim().to_string();
    let value = req.value;
    if key == "webrtc_udp_port_range" && !value.trim().is_empty() {
        validate_udp_port_range(value.trim())?;
    }
    if key == "trusted_proxies" {
        let list: Vec<String> = serde_json::from_str(&value)
            .map_err(|_| AppError::BadRequest("trusted_proxies phải là mảng JSON hợp lệ".into()))?;
        let parsed = parse_trusted_proxies(&list);
        if parsed.len() != list.iter().filter(|s| !s.trim().is_empty()).count() {
            return Err(AppError::BadRequest(
                "trusted_proxies chứa IP hoặc CIDR không hợp lệ".into(),
            ));
        }
        if let Ok(mut guard) = state.trusted_proxies.write() {
            *guard = parsed;
        }
    }
    let now_ms = unix_now_ms();
    let key_c = key.clone();
    let value_c = value.clone();
    let value_type = state
        .writer
        .exec_immediate(move |conn| {
            let existing_type: Option<String> = conn
                .query_row(
                    "SELECT value_type FROM settings WHERE key = ?1",
                    params![key_c],
                    |r| r.get(0),
                )
                .optional()?;
            let resolved_type =
                validate_public_setting_kv(&key_c, &value_c, existing_type.as_deref())?;
            conn.execute(
                "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key_c, value_c, resolved_type, now_ms],
            )?;
            Ok(resolved_type)
        })
        .await?;

    let updated = state.pool.read(read_system_settings)?;
    if let Ok(mut guard) = state.watchdog_settings.write() {
        *guard = WatchdogSettingsCache::from_system_settings(&updated);
    }
    crate::modules::notifications::alert_mode_service::sync_alert_mode_cache(
        &state,
        &updated.alert_mode,
        updated.alerts_snoozed_until_ms,
    );
    log_audit_event(
        &state.writer,
        Some(user.user_id),
        user.username,
        "system",
        "setting_kv_updated",
        Some(key.clone()),
        user.client_ip,
        json!({ "key": key, "value_type": value_type }),
    );
    Ok(ApiResponse::ok(
        UpsertSettingKvDto {
            key,
            value,
            value_type,
        },
        "Đã cập nhật cấu hình",
    ))
}

pub async fn handle_list_audit_logs(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<AuditQuery>,
) -> ApiResult<AuditLogPageDto> {
    ensure_admin(&user)?;
    let page = q.page.unwrap_or(1).max(1);
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = (page - 1) * limit;
    let cat_filter = q.category.filter(|c| {
        !c.is_empty() && c != "all" && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    });

    let (total, items) = state.pool.read(|conn| {
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE (?1 IS NULL OR category = ?1)",
            params![cat_filter],
            |r| r.get(0),
        )?;
        let mut stmt = conn.prepare(
            "SELECT id, user_id, username, category, action, target_id, client_ip, details_json, created_at \
             FROM audit_logs WHERE (?1 IS NULL OR category = ?1) \
             ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3",
        )?;
        let rows = stmt
            .query_map(params![cat_filter, limit, offset], |r| {
                Ok(AuditLogItemDto {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    username: r.get(2)?,
                    category: r.get(3)?,
                    action: r.get(4)?,
                    target_id: r.get(5)?,
                    client_ip: r.get(6)?,
                    details_json: r.get(7)?,
                    created_at: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((total, rows))
    })?;

    Ok(ApiResponse::ok(
        AuditLogPageDto {
            total,
            page,
            limit,
            items,
        },
        "OK",
    ))
}

pub async fn handle_get_update_status(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<UpdateStatusDto> {
    ensure_admin(&user)?;
    Ok(ApiResponse::ok(get_update_status(&state)?, "OK"))
}

pub async fn handle_check_updates(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<UpdateStatusDto> {
    ensure_admin(&user)?;
    let status = check_for_updates(&state, true).await?;
    Ok(ApiResponse::ok(status, "OK"))
}

pub async fn handle_apply_update(
    State(state): State<AppState>,
    user: AuthUser,
) -> ApiResult<UpdateStatusDto> {
    ensure_admin(&user)?;
    log_audit_event(
        &state.writer,
        Some(user.user_id),
        user.username,
        "system",
        "system_update_applied",
        None,
        user.client_ip,
        json!({}),
    );
    let status = apply_pending_update(&state).await?;
    Ok(ApiResponse::ok(status, "Đang áp dụng bản cập nhật"))
}

pub async fn handle_update_policy_settings(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<UpdatePolicySettingsRequest>,
) -> ApiResult<UpdateStatusDto> {
    ensure_admin(&user)?;
    let updated = update_policy_settings(&state, req).await?;
    log_audit_event(
        &state.writer,
        Some(user.user_id),
        user.username,
        "system",
        "system_update_policy_updated",
        None,
        user.client_ip,
        json!({
            "policy": updated.policy,
            "check_times_local": updated.check_times_local,
            "local_timezone": updated.local_timezone,
            "check_interval_hours": updated.check_interval_hours,
            "maintenance_window": updated.maintenance_window,
        }),
    );
    Ok(ApiResponse::ok(updated, "Đã cập nhật chính sách nâng cấp"))
}
