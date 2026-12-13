use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::admin_init_mode::AdminInitMode;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::db::sqlite_pool::SqlitePool;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{hash_password, random_alphanumeric, random_hex};
use crate::utils::path_validator::validate_volume_mount_path;
use crate::utils::time_formatter::unix_now_ms;

pub const VOLUME_META_FILENAME: &str = ".swatch_volume_meta";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeMetaFile {
    pub volume_uuid: String,
    pub db_uuid: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BootstrapReport {
    pub db_uuid: String,
    pub master_enc_key: String,
    pub jwt_secret: String,
    pub initial_admin_password: Option<String>,
    pub admin_created: bool,
    pub default_volume_path: PathBuf,
}

#[derive(Debug, Clone, Copy)]
pub struct WatchdogSettingsCache {
    pub low_battery_pct: i64,
    pub eco_mode_auto: bool,
    pub health_retention_days: i64,
}

impl WatchdogSettingsCache {
    pub fn from_system_settings(settings: &SystemSettingsDto) -> Self {
        Self {
            low_battery_pct: settings.low_battery_pct.clamp(5, 50),
            eco_mode_auto: settings.eco_mode_auto,
            health_retention_days: settings.health_retention_days.clamp(1, 90),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemSettingsDto {
    pub trusted_proxies: Vec<String>,
    pub prerecord_secs: i64,
    pub prerecord_ram_limit_pct: i64,
    pub default_rotate_secs: i64,
    pub segment_duration_secs: i64,
    pub server_port: i64,
    pub alert_mode: String,
    pub alerts_snoozed_until_ms: i64,
    pub low_battery_pct: i64,
    pub eco_mode_auto: bool,
    pub health_retention_days: i64,
    pub webrtc_public_ip: String,
    pub webrtc_udp_port_range: String,
}

pub fn default_trusted_proxies() -> Vec<String> {
    vec![
        "127.0.0.1/32".to_string(),
        "::1/128".to_string(),
        "10.0.0.0/8".to_string(),
        "100.64.0.0/10".to_string(),
    ]
}

fn upsert_setting_if_missing(
    conn: &Connection,
    key: &str,
    value: &str,
    value_type: &str,
    now_ms: i64,
) -> Result<String, AppError> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(val) = existing {
        return Ok(val);
    }
    conn.execute(
        "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4)",
        params![key, value, value_type, now_ms],
    )?;
    Ok(value.to_string())
}

pub fn write_volume_meta(
    mount_path: &Path,
    volume_uuid: &str,
    db_uuid: &str,
    created_at_ms: i64,
) -> Result<(), AppError> {
    fs::create_dir_all(mount_path)?;
    let meta = VolumeMetaFile {
        volume_uuid: volume_uuid.to_string(),
        db_uuid: db_uuid.to_string(),
        created_at_ms,
    };
    let json = serde_json::to_string_pretty(&meta)
        .map_err(|e| AppError::Internal(format!("Lỗi serialize .swatch_volume_meta: {e}")))?;
    fs::write(mount_path.join(VOLUME_META_FILENAME), json)?;
    Ok(())
}

pub fn read_volume_meta(mount_path: &Path) -> Option<VolumeMetaFile> {
    let raw = fs::read_to_string(mount_path.join(VOLUME_META_FILENAME)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub async fn bootstrap_system(
    pool: &SqlitePool,
    writer: &DbBatchWriter,
    data_dir: &Path,
    default_port: u16,
) -> Result<BootstrapReport, AppError> {
    bootstrap_with_flags(pool, writer, data_dir, default_port, (false, false)).await
}

pub async fn bootstrap_system_with_mode(
    pool: &SqlitePool,
    writer: &DbBatchWriter,
    data_dir: &Path,
    default_port: u16,
    mode: AdminInitMode,
) -> Result<BootstrapReport, AppError> {
    let flags = (mode.must_change_password(), mode.password_locked());
    let mut report = bootstrap_with_flags(pool, writer, data_dir, default_port, flags).await?;
    if mode.password_locked() {
        report.initial_admin_password = None;
    }
    Ok(report)
}

async fn bootstrap_with_flags(
    pool: &SqlitePool,
    writer: &DbBatchWriter,
    data_dir: &Path,
    default_port: u16,
    (must_change_password, password_locked): (bool, bool),
) -> Result<BootstrapReport, AppError> {
    let now_ms = unix_now_ms();
    let rec_raw = data_dir.join("recordings").to_string_lossy().to_string();
    let default_rec_path = validate_volume_mount_path(&rec_raw)?;

    let user_count: i64 = pool.read(|c| {
        c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
            .map_err(AppError::from)
    })?;

    let initial_pwd = if user_count == 0 {
        Some(random_alphanumeric(16))
    } else {
        None
    };
    let pwd_hash = match &initial_pwd {
        Some(pwd) => Some(hash_password(pwd).await?),
        None => None,
    };

    let gen_db_uuid = Uuid::new_v4().to_string();
    let gen_master_key = random_hex(32);
    let gen_jwt_secret = random_hex(32);
    let proxies_json = serde_json::to_string(&default_trusted_proxies())
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let default_rec_str = default_rec_path.to_string_lossy().to_string();
    let default_port_str = default_port.to_string();

    let report = writer
        .exec_immediate(move |conn| {
            let db_uuid =
                upsert_setting_if_missing(conn, "db_uuid", &gen_db_uuid, "string", now_ms)?;
            let master_enc_key = upsert_setting_if_missing(
                conn,
                "master_enc_key",
                &gen_master_key,
                "string",
                now_ms,
            )?;
            let jwt_secret =
                upsert_setting_if_missing(conn, "jwt_secret", &gen_jwt_secret, "string", now_ms)?;
            upsert_setting_if_missing(conn, "trusted_proxies", &proxies_json, "json", now_ms)?;
            upsert_setting_if_missing(conn, "prerecord_secs", "6", "int", now_ms)?;
            upsert_setting_if_missing(conn, "prerecord_ram_limit_pct", "15", "int", now_ms)?;
            upsert_setting_if_missing(conn, "default_rotate_secs", "60", "int", now_ms)?;
            upsert_setting_if_missing(conn, "segment_duration_secs", "60", "int", now_ms)?;
            upsert_setting_if_missing(conn, "server_port", &default_port_str, "int", now_ms)?;
            upsert_setting_if_missing(conn, "alert_mode", "away", "string", now_ms)?;
            upsert_setting_if_missing(conn, "alerts_snoozed_until_ms", "0", "int", now_ms)?;
            upsert_setting_if_missing(conn, "eco_battery_pct", "10", "int", now_ms)?;
            upsert_setting_if_missing(conn, "low_battery_pct", "10", "int", now_ms)?;
            upsert_setting_if_missing(conn, "eco_mode_auto", "1", "bool", now_ms)?;
            upsert_setting_if_missing(conn, "health_retention_days", "7", "int", now_ms)?;

            let mut admin_created = false;
            if let Some(hash) = pwd_hash {
                let exists: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
                if exists == 0 {
                    conn.execute(
                        "INSERT INTO users(username, password_hash, role, is_active, created_at, \
                         must_change_password, password_locked) \
                         VALUES('admin', ?1, 'admin', 1, ?2, ?3, ?4)",
                        params![hash, now_ms, must_change_password, password_locked],
                    )?;
                    admin_created = true;
                }
            }

            let vol_count: i64 =
                conn.query_row("SELECT COUNT(*) FROM storage_volumes", [], |r| r.get(0))?;
            if vol_count == 0 {
                let vol_uuid = Uuid::new_v4().to_string();
                write_volume_meta(&default_rec_path, &vol_uuid, &db_uuid, now_ms)?;
                conn.execute(
                    "INSERT INTO storage_volumes(uuid, name, mount_path, max_quota_bytes, \
                     reserved_free_bytes, min_free_percent, retention_continuous_days, \
                     retention_event_days, status, is_default, created_at) \
                     VALUES(?1, 'Default Storage', ?2, 0, 0, 10.0, 7, 30, 'online', 1, ?3)",
                    params![vol_uuid, default_rec_str, now_ms],
                )?;
            } else {
                let existing_default: Option<(String, String)> = conn
                    .query_row(
                        "SELECT uuid, mount_path FROM storage_volumes WHERE is_default = 1 LIMIT 1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((vol_uuid, mount_str)) = existing_default {
                    let mp = PathBuf::from(mount_str);
                    if read_volume_meta(&mp).is_none() {
                        let _ = write_volume_meta(&mp, &vol_uuid, &db_uuid, now_ms);
                    }
                }
            }

            Ok(BootstrapReport {
                db_uuid,
                master_enc_key,
                jwt_secret,
                initial_admin_password: initial_pwd,
                admin_created,
                default_volume_path: default_rec_path,
            })
        })
        .await?;

    Ok(report)
}

pub async fn persist_setting(
    writer: &DbBatchWriter,
    key: &'static str,
    value: String,
    value_type: &'static str,
) -> Result<(), AppError> {
    let now_ms = unix_now_ms();
    writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key, value, value_type, now_ms],
            )?;
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            Ok(())
        })
        .await
}

pub async fn persist_server_port(writer: &DbBatchWriter, port: u16) -> Result<(), AppError> {
    persist_setting(writer, "server_port", port.to_string(), "int").await
}

pub fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>, AppError> {
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![key],
        |r| r.get(0),
    )
    .optional()
    .map_err(AppError::from)
}

pub fn read_system_settings(conn: &Connection) -> Result<SystemSettingsDto, AppError> {
    let proxies_raw = get_setting(conn, "trusted_proxies")?
        .unwrap_or_else(|| "[\"127.0.0.1/32\",\"::1/128\"]".to_string());
    let trusted_proxies: Vec<String> =
        serde_json::from_str(&proxies_raw).unwrap_or_else(|_| default_trusted_proxies());
    let prerecord_secs = get_setting(conn, "prerecord_secs")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(6)
        .clamp(2, 60);
    let prerecord_ram_limit_pct = get_setting(conn, "prerecord_ram_limit_pct")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(15)
        .clamp(5, 80);
    let default_rotate_secs = get_setting(conn, "segment_duration_secs")?
        .or(get_setting(conn, "default_rotate_secs")?)
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(60)
        .clamp(10, 600);
    let server_port = get_setting(conn, "server_port")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(8080);
    let alert_mode = get_setting(conn, "alert_mode")?.unwrap_or_else(|| "away".to_string());
    let alerts_snoozed_until_ms = get_setting(conn, "alerts_snoozed_until_ms")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let low_battery_pct = get_setting(conn, "low_battery_pct")?
        .or(get_setting(conn, "eco_battery_pct")?)
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(10)
        .clamp(5, 50);
    let eco_mode_auto = get_setting(conn, "eco_mode_auto")?
        .map(|v| matches!(v.trim(), "1" | "true" | "yes"))
        .unwrap_or(true);
    let health_retention_days = get_setting(conn, "health_retention_days")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(7)
        .clamp(1, 90);
    let webrtc_public_ip = get_setting(conn, "webrtc_public_ip")?
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let webrtc_udp_port_range = get_setting(conn, "webrtc_udp_port_range")?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "50000-50100".to_string());
    Ok(SystemSettingsDto {
        trusted_proxies,
        prerecord_secs,
        prerecord_ram_limit_pct,
        default_rotate_secs,
        segment_duration_secs: default_rotate_secs,
        server_port,
        alert_mode,
        alerts_snoozed_until_ms,
        low_battery_pct,
        eco_mode_auto,
        health_retention_days,
        webrtc_public_ip,
        webrtc_udp_port_range,
    })
}
