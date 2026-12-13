use std::collections::HashMap;
use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app_state::AppState;
use crate::config::app_config::{WatchdogSettingsCache, read_system_settings, write_volume_meta};
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::trusted_proxy_extractor::parse_trusted_proxies;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{decrypt_secret, encrypt_secret, sha256_hex};
use crate::utils::path_validator::validate_volume_mount_path;
use crate::utils::time_formatter::unix_now_ms;

pub use super::auto_config_backup::{
    AUTO_BACKUP_DIR_NAME, AUTO_BACKUP_PREFIX, AUTO_BACKUP_SUFFIX, AutoBackupOutcome,
    AutoBackupReason, DAILY_AUTO_BACKUP_INTERVAL_MS, MAX_AUTO_BACKUPS, MIRROR_BACKUP_DIR_NAME,
    MIRROR_BACKUP_FILE_NAME, list_auto_config_backups, run_auto_config_backup,
    should_run_daily_auto_backup,
};

pub const BACKUP_SCHEMA_VERSION: &str = "1.1.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupSettingItem {
    pub key: String,
    pub value: String,
    pub value_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupVolumeItem {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub mount_path: String,
    pub max_quota_bytes: i64,
    pub reserved_free_bytes: i64,
    pub min_free_percent: f64,
    pub retention_continuous_days: i64,
    pub retention_event_days: i64,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupCameraItem {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub ip_address: String,
    pub onvif_port: i64,
    pub rtsp_port: i64,
    pub brand: String,
    pub model: String,
    pub username: String,
    pub password_plain: String,
    pub ingest_engine: String,
    pub main_rtsp_url: String,
    pub sub_rtsp_url: Option<String>,
    pub snapshot_url: Option<String>,
    pub onvif_xaddr: Option<String>,
    pub ptz_xaddr: Option<String>,
    pub events_xaddr: Option<String>,
    pub sync_time_onvif: bool,
    pub rtsp_transport: String,
    pub record_mode: String,
    pub record_schedule_json: String,
    pub record_stream: String,
    pub detect_source: String,
    pub pre_record_secs: i64,
    pub post_record_secs: i64,
    pub storage_volume_uuid: String,
    pub rotate_offset_sec: i64,
    pub has_ptz: bool,
    pub has_audio: bool,
    pub has_two_way_audio: bool,
    pub enabled: bool,
    #[serde(default)]
    pub onvif_events_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupZoneItem {
    pub camera_uuid: String,
    pub name: String,
    pub zone_type: String,
    pub polygon_norm_json: String,
    pub target_labels_json: String,
    pub min_confidence: f64,
    pub color_hex: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupPluginItem {
    pub name: String,
    pub plugin_type: String,
    pub endpoint_url: String,
    pub config_plain_json: String,
    pub max_fps: f64,
    pub timeout_ms: i64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupChannelItem {
    pub id: i64,
    pub name: String,
    pub channel_type: String,
    pub config_plain_json: String,
    pub attach_snapshot: bool,
    pub attach_clip: bool,
    pub cooldown_secs: i64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupAlertRuleItem {
    pub name: String,
    pub camera_uuid: Option<String>,
    pub active_modes_json: String,
    pub trigger_types_json: String,
    pub target_labels_json: String,
    pub min_confidence: f64,
    pub schedule_json: String,
    pub channel_ids_json: String,
    pub sync_offsite: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupUserItem {
    pub id: i64,
    pub username: String,
    pub password_hash: String,
    pub role: String,
    pub is_active: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupCameraPermItem {
    pub username: Option<String>,
    pub camera_uuid: String,
    pub can_view_live: bool,
    pub can_view_playback: bool,
    pub can_export: bool,
    pub can_ptz: bool,
    pub can_configure: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigBackupPayload {
    pub settings: Vec<BackupSettingItem>,
    pub storage_volumes: Vec<BackupVolumeItem>,
    pub cameras: Vec<BackupCameraItem>,
    pub zones: Vec<BackupZoneItem>,
    pub plugins: Vec<BackupPluginItem>,
    pub notification_channels: Vec<BackupChannelItem>,
    pub alert_rules: Vec<BackupAlertRuleItem>,
    pub users: Vec<BackupUserItem>,
    pub camera_permissions: Vec<BackupCameraPermItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigBackupEnvelope {
    pub schema_version: String,
    pub exported_at_ms: i64,
    pub checksum_sha256: String,
    pub payload: ConfigBackupPayload,
}

#[derive(Debug, Serialize)]
pub struct RestoreSummaryDto {
    pub settings_restored: usize,
    pub volumes_restored: usize,
    pub cameras_restored: usize,
    pub zones_restored: usize,
    pub alert_rules_restored: usize,
    pub users_restored: usize,
    pub permissions_restored: usize,
}

pub fn export_config_backup(state: &AppState) -> Result<ConfigBackupEnvelope, AppError> {
    let master_key = state.master_enc_key.clone();
    let payload = state.pool.read(|conn| {
        let mut settings = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT key, value, value_type FROM settings \
                 WHERE key NOT IN ('db_uuid', 'master_enc_key', 'jwt_secret') ORDER BY key ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(BackupSettingItem {
                    key: r.get(0)?,
                    value: r.get(1)?,
                    value_type: r.get(2)?,
                })
            })?;
            for r in rows {
                settings.push(r?);
            }
        }

        let mut vol_uuid_by_id = HashMap::new();
        let mut storage_volumes = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT id, uuid, name, mount_path, max_quota_bytes, reserved_free_bytes, \
                 min_free_percent, retention_continuous_days, retention_event_days, is_default \
                 FROM storage_volumes ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(BackupVolumeItem {
                    id: r.get(0)?,
                    uuid: r.get(1)?,
                    name: r.get(2)?,
                    mount_path: r.get(3)?,
                    max_quota_bytes: r.get(4)?,
                    reserved_free_bytes: r.get(5)?,
                    min_free_percent: r.get(6)?,
                    retention_continuous_days: r.get(7)?,
                    retention_event_days: r.get(8)?,
                    is_default: r.get::<_, i64>(9)? == 1,
                })
            })?;
            for r in rows {
                let v = r?;
                vol_uuid_by_id.insert(v.id, v.uuid.clone());
                storage_volumes.push(v);
            }
        }

        let mut cam_uuid_by_id = HashMap::new();
        let mut cameras = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT id, uuid, name, ip_address, onvif_port, rtsp_port, brand, model, \
                 username, password_enc, ingest_engine, main_rtsp_url, sub_rtsp_url, snapshot_url, \
                 onvif_xaddr, ptz_xaddr, events_xaddr, sync_time_onvif, rtsp_transport, record_mode, \
                 record_schedule_json, record_stream, detect_source, pre_record_secs, \
                 post_record_secs, storage_volume_id, rotate_offset_sec, has_ptz, has_audio, \
                 has_two_way_audio, enabled, onvif_events_enabled \
                 FROM cameras ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let id: i64 = r.get(0)?;
                let uuid: String = r.get(1)?;
                let pass_enc: String = r.get(9)?;
                let vol_id: i64 = r.get(25)?;
                Ok((id, uuid, pass_enc, vol_id, (
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, Option<String>>(13)?,
                    r.get::<_, Option<String>>(14)?,
                    r.get::<_, Option<String>>(15)?,
                    r.get::<_, Option<String>>(16)?,
                    r.get::<_, i64>(17)? == 1,
                    r.get::<_, String>(18)?,
                    r.get::<_, String>(19)?,
                    r.get::<_, String>(20)?,
                    r.get::<_, String>(21)?,
                    r.get::<_, String>(22)?,
                    r.get::<_, i64>(23)?,
                    r.get::<_, i64>(24)?,
                    r.get::<_, i64>(26)?,
                    r.get::<_, i64>(27)? == 1,
                    r.get::<_, i64>(28)? == 1,
                    r.get::<_, i64>(29)? == 1,
                    r.get::<_, i64>(30)? == 1,
                    r.get::<_, i64>(31)? == 1,
                )))
            })?;
            for r in rows {
                let (id, uuid, pass_enc, vol_id, t) = r?;
                cam_uuid_by_id.insert(id, uuid.clone());
                let password_plain = decrypt_secret(&master_key, &pass_enc).unwrap_or_default();
                let vol_uuid = vol_uuid_by_id
                    .get(&vol_id)
                    .cloned()
                    .unwrap_or_default();
                cameras.push(BackupCameraItem {
                    id,
                    uuid,
                    name: t.0,
                    ip_address: t.1,
                    onvif_port: t.2,
                    rtsp_port: t.3,
                    brand: t.4,
                    model: t.5,
                    username: t.6,
                    password_plain,
                    ingest_engine: t.7,
                    main_rtsp_url: t.8,
                    sub_rtsp_url: t.9,
                    snapshot_url: t.10,
                    onvif_xaddr: t.11,
                    ptz_xaddr: t.12,
                    events_xaddr: t.13,
                    sync_time_onvif: t.14,
                    rtsp_transport: t.15,
                    record_mode: t.16,
                    record_schedule_json: t.17,
                    record_stream: t.18,
                    detect_source: t.19,
                    pre_record_secs: t.20,
                    post_record_secs: t.21,
                    storage_volume_uuid: vol_uuid,
                    rotate_offset_sec: t.22,
                    has_ptz: t.23,
                    has_audio: t.24,
                    has_two_way_audio: t.25,
                    enabled: t.26,
                    onvif_events_enabled: t.27,
                });
            }
        }

        let mut zones = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT camera_id, name, zone_type, polygon_norm_json, target_labels_json, \
                 min_confidence, color_hex, enabled FROM zones ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, f64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)? == 1,
                ))
            })?;
            for r in rows {
                let (cam_id, name, zone_type, poly, labels, conf, color, enabled) = r?;
                if let Some(cuuid) = cam_uuid_by_id.get(&cam_id) {
                    zones.push(BackupZoneItem {
                        camera_uuid: cuuid.clone(),
                        name,
                        zone_type,
                        polygon_norm_json: poly,
                        target_labels_json: labels,
                        min_confidence: conf,
                        color_hex: color,
                        enabled,
                    });
                }
            }
        }

        let mut plugins = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT name, plugin_type, endpoint_url, config_enc_json, max_fps, timeout_ms, enabled \
                 FROM plugins ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, f64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)? == 1,
                ))
            })?;
            for r in rows {
                let (name, plugin_type, endpoint_url, enc_cfg, max_fps, timeout_ms, enabled) = r?;
                let plain = decrypt_secret(&master_key, &enc_cfg).unwrap_or(enc_cfg);
                plugins.push(BackupPluginItem {
                    name,
                    plugin_type,
                    endpoint_url,
                    config_plain_json: plain,
                    max_fps,
                    timeout_ms,
                    enabled,
                });
            }
        }

        let mut notification_channels = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT id, name, channel_type, config_enc_json, attach_snapshot, attach_clip, \
                 cooldown_secs, enabled FROM notification_channels ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)? == 1,
                    r.get::<_, i64>(5)? == 1,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)? == 1,
                ))
            })?;
            for r in rows {
                let (id, name, channel_type, enc_cfg, snap, clip, cooldown, enabled) = r?;
                let plain = decrypt_secret(&master_key, &enc_cfg).unwrap_or(enc_cfg);
                notification_channels.push(BackupChannelItem {
                    id,
                    name,
                    channel_type,
                    config_plain_json: plain,
                    attach_snapshot: snap,
                    attach_clip: clip,
                    cooldown_secs: cooldown,
                    enabled,
                });
            }
        }

        let mut alert_rules = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT name, camera_id, active_modes_json, trigger_types_json, target_labels_json, \
                 min_confidence, schedule_json, channel_ids_json, sync_offsite, enabled \
                 FROM alert_rules ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let cam_id: Option<i64> = r.get(1)?;
                Ok(BackupAlertRuleItem {
                    name: r.get(0)?,
                    camera_uuid: cam_id.and_then(|cid| cam_uuid_by_id.get(&cid).cloned()),
                    active_modes_json: r.get(2)?,
                    trigger_types_json: r.get(3)?,
                    target_labels_json: r.get(4)?,
                    min_confidence: r.get(5)?,
                    schedule_json: r.get(6)?,
                    channel_ids_json: r.get(7)?,
                    sync_offsite: r.get::<_, i64>(8)? == 1,
                    enabled: r.get::<_, i64>(9)? == 1,
                })
            })?;
            for r in rows {
                alert_rules.push(r?);
            }
        }

        let mut users = Vec::new();
        let mut username_by_id = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT id, username, password_hash, role, is_active, created_at \
                 FROM users ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(BackupUserItem {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    password_hash: r.get(2)?,
                    role: r.get(3)?,
                    is_active: r.get::<_, i64>(4)? == 1,
                    created_at: r.get(5)?,
                })
            })?;
            for r in rows {
                let u = r?;
                username_by_id.insert(u.id, u.username.clone());
                users.push(u);
            }
        }

        let mut camera_permissions = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT subject_type, subject_id, camera_id, can_view_live, can_view_playback, \
                 can_export, can_ptz, can_configure FROM camera_permissions",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)? == 1,
                    r.get::<_, i64>(4)? == 1,
                    r.get::<_, i64>(5)? == 1,
                    r.get::<_, i64>(6)? == 1,
                    r.get::<_, i64>(7)? == 1,
                ))
            })?;
            for r in rows {
                let (st, sid, cid, vl, vp, ex, ptz, cfg) = r?;
                if st == "user"
                    && let Some(cuuid) = cam_uuid_by_id.get(&cid)
                {
                    camera_permissions.push(BackupCameraPermItem {
                        username: username_by_id.get(&sid).cloned(),
                        camera_uuid: cuuid.clone(),
                        can_view_live: vl,
                        can_view_playback: vp,
                        can_export: ex,
                        can_ptz: ptz,
                        can_configure: cfg,
                    });
                }
            }
        }

        Ok(ConfigBackupPayload {
            settings,
            storage_volumes,
            cameras,
            zones,
            plugins,
            notification_channels,
            alert_rules,
            users,
            camera_permissions,
        })
    })?;

    let payload_bytes = serde_json::to_vec(&payload)
        .map_err(|e| AppError::Internal(format!("Lỗi serialize backup payload: {e}")))?;
    let checksum_sha256 = sha256_hex(&payload_bytes);

    Ok(ConfigBackupEnvelope {
        schema_version: BACKUP_SCHEMA_VERSION.to_string(),
        exported_at_ms: unix_now_ms(),
        checksum_sha256,
        payload,
    })
}

pub async fn restore_config_backup(
    state: &AppState,
    actor: Option<&AuthUser>,
    envelope: ConfigBackupEnvelope,
) -> Result<RestoreSummaryDto, AppError> {
    if envelope.schema_version != BACKUP_SCHEMA_VERSION {
        return Err(AppError::Unprocessable(format!(
            "Phiên bản schema sao lưu không tương thích: {}",
            envelope.schema_version
        )));
    }
    let payload_bytes = serde_json::to_vec(&envelope.payload)
        .map_err(|e| AppError::BadRequest(format!("Dữ liệu sao lưu không hợp lệ: {e}")))?;
    let computed = sha256_hex(&payload_bytes);
    if computed != envelope.checksum_sha256 {
        return Err(AppError::Unprocessable(
            "Checksum SHA-256 của tệp sao lưu không khớp (tệp bị sửa đổi hoặc hỏng)".into(),
        ));
    }

    let mut sanitized_volumes = Vec::with_capacity(envelope.payload.storage_volumes.len());
    for mut v in envelope.payload.storage_volumes.clone() {
        let valid_path = validate_volume_mount_path(&v.mount_path)?;
        let _ = write_volume_meta(&valid_path, &v.uuid, &state.db_uuid, unix_now_ms());
        v.mount_path = valid_path.to_string_lossy().to_string();
        sanitized_volumes.push(v);
    }

    let master_key = state.master_enc_key.clone();
    let payload = envelope.payload;
    let now_ms = unix_now_ms();
    let new_trusted_proxies = payload
        .settings
        .iter()
        .find(|s| s.key == "trusted_proxies")
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s.value).ok());

    let summary = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute("DELETE FROM alert_rules", [])?;
            conn.execute("DELETE FROM zones", [])?;
            conn.execute("DELETE FROM plugins", [])?;
            conn.execute("DELETE FROM notification_channels", [])?;
            conn.execute("DELETE FROM camera_permissions", [])?;
            conn.execute("DELETE FROM cameras", [])?;

            if !sanitized_volumes.is_empty() {
                conn.execute("DELETE FROM storage_volumes", [])?;
            }
            if !payload.users.is_empty() {
                conn.execute("DELETE FROM users", [])?;
            }

            let mut settings_restored = 0usize;
            for s in &payload.settings {
                if matches!(
                    s.key.as_str(),
                    "db_uuid" | "master_enc_key" | "jwt_secret"
                ) {
                    continue;
                }
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, value_type = excluded.value_type, updated_at = excluded.updated_at",
                    params![s.key, s.value, s.value_type, now_ms],
                )?;
                settings_restored += 1;
            }

            let mut vol_id_by_uuid = HashMap::new();
            let mut default_vol_id = None;
            let mut volumes_restored = 0usize;
            for v in &sanitized_volumes {
                conn.execute(
                    "INSERT INTO storage_volumes(uuid, name, mount_path, max_quota_bytes, \
                     reserved_free_bytes, min_free_percent, retention_continuous_days, \
                     retention_event_days, status, is_default, created_at) \
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'online', ?9, ?10)",
                    params![
                        v.uuid,
                        v.name,
                        v.mount_path,
                        v.max_quota_bytes,
                        v.reserved_free_bytes,
                        v.min_free_percent,
                        v.retention_continuous_days,
                        v.retention_event_days,
                        i64::from(v.is_default),
                        now_ms
                    ],
                )?;
                let new_vid = conn.last_insert_rowid();
                if v.is_default || default_vol_id.is_none() {
                    default_vol_id = Some(new_vid);
                }
                vol_id_by_uuid.insert(v.uuid.clone(), new_vid);
                volumes_restored += 1;
            }

            if default_vol_id.is_none() {
                default_vol_id = conn
                    .query_row("SELECT id FROM storage_volumes LIMIT 1", [], |r| r.get(0))
                    .ok();
            }
            let fallback_vid = default_vol_id
                .ok_or_else(|| AppError::BadRequest("Không có storage_volume nào sau khôi phục".into()))?;

            let mut cam_id_by_uuid = HashMap::new();
            let mut cameras_restored = 0usize;
            for c in &payload.cameras {
                let vid = vol_id_by_uuid
                    .get(&c.storage_volume_uuid)
                    .copied()
                    .unwrap_or(fallback_vid);
                let pwd_enc = encrypt_secret(&master_key, &c.password_plain)?;
                conn.execute(
                    "INSERT INTO cameras(\
                     uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, \
                     ingest_engine, main_rtsp_url, sub_rtsp_url, snapshot_url, onvif_xaddr, ptz_xaddr, \
                     events_xaddr, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, \
                     record_stream, detect_source, pre_record_secs, post_record_secs, storage_volume_id, \
                     rotate_offset_sec, has_ptz, has_audio, has_two_way_audio, enabled, onvif_events_enabled, status, created_at) \
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
                            ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, 'offline', ?32)",
                    params![
                        c.uuid,
                        c.name,
                        c.ip_address,
                        c.onvif_port,
                        c.rtsp_port,
                        c.brand,
                        c.model,
                        c.username,
                        pwd_enc,
                        c.ingest_engine,
                        c.main_rtsp_url,
                        c.sub_rtsp_url,
                        c.snapshot_url,
                        c.onvif_xaddr,
                        c.ptz_xaddr,
                        c.events_xaddr,
                        i64::from(c.sync_time_onvif),
                        c.rtsp_transport,
                        c.record_mode,
                        c.record_schedule_json,
                        c.record_stream,
                        c.detect_source,
                        c.pre_record_secs,
                        c.post_record_secs,
                        vid,
                        c.rotate_offset_sec,
                        i64::from(c.has_ptz),
                        i64::from(c.has_audio),
                        i64::from(c.has_two_way_audio),
                        i64::from(c.enabled),
                        i64::from(c.onvif_events_enabled),
                        now_ms
                    ],
                )?;
                let new_cid = conn.last_insert_rowid();
                cam_id_by_uuid.insert(c.uuid.clone(), new_cid);
                cameras_restored += 1;
            }

            let mut zones_restored = 0usize;
            for z in &payload.zones {
                if let Some(&cid) = cam_id_by_uuid.get(&z.camera_uuid) {
                    conn.execute(
                        "INSERT INTO zones(camera_id, name, zone_type, polygon_norm_json, \
                         target_labels_json, min_confidence, color_hex, enabled, created_at) \
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            cid,
                            z.name,
                            z.zone_type,
                            z.polygon_norm_json,
                            z.target_labels_json,
                            z.min_confidence,
                            z.color_hex,
                            i64::from(z.enabled),
                            now_ms
                        ],
                    )?;
                    zones_restored += 1;
                }
            }

            for p in &payload.plugins {
                let enc = encrypt_secret(&master_key, &p.config_plain_json)?;
                conn.execute(
                    "INSERT INTO plugins(name, plugin_type, endpoint_url, config_enc_json, \
                     max_fps, timeout_ms, enabled, updated_at) \
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        p.name,
                        p.plugin_type,
                        p.endpoint_url,
                        enc,
                        p.max_fps,
                        p.timeout_ms,
                        i64::from(p.enabled),
                        now_ms
                    ],
                )?;
            }

            for ch in &payload.notification_channels {
                let enc = encrypt_secret(&master_key, &ch.config_plain_json)?;
                conn.execute(
                    "INSERT INTO notification_channels(name, channel_type, config_enc_json, \
                     attach_snapshot, attach_clip, cooldown_secs, enabled, created_at) \
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        ch.name,
                        ch.channel_type,
                        enc,
                        i64::from(ch.attach_snapshot),
                        i64::from(ch.attach_clip),
                        ch.cooldown_secs,
                        i64::from(ch.enabled),
                        now_ms
                    ],
                )?;
            }

            let mut alert_rules_restored = 0usize;
            for r in &payload.alert_rules {
                let cid = r
                    .camera_uuid
                    .as_ref()
                    .and_then(|u| cam_id_by_uuid.get(u).copied());
                conn.execute(
                    "INSERT INTO alert_rules(name, camera_id, active_modes_json, trigger_types_json, \
                     target_labels_json, min_confidence, schedule_json, channel_ids_json, \
                     sync_offsite, enabled, created_at) \
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        r.name,
                        cid,
                        r.active_modes_json,
                        r.trigger_types_json,
                        r.target_labels_json,
                        r.min_confidence,
                        r.schedule_json,
                        r.channel_ids_json,
                        i64::from(r.sync_offsite),
                        i64::from(r.enabled),
                        now_ms
                    ],
                )?;
                alert_rules_restored += 1;
            }

            let mut user_id_by_name = HashMap::new();
            let mut users_restored = 0usize;
            for u in &payload.users {
                conn.execute(
                    "INSERT INTO users(username, password_hash, role, is_active, created_at) \
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![
                        u.username,
                        u.password_hash,
                        u.role,
                        i64::from(u.is_active),
                        u.created_at
                    ],
                )?;
                let uid = conn.last_insert_rowid();
                user_id_by_name.insert(u.username.clone(), uid);
                users_restored += 1;
            }

            let mut permissions_restored = 0usize;
            for cp in &payload.camera_permissions {
                if let (Some(uname), Some(&cid)) =
                    (cp.username.as_ref(), cam_id_by_uuid.get(&cp.camera_uuid))
                    && let Some(&uid) = user_id_by_name.get(uname)
                {
                    conn.execute(
                        "INSERT INTO camera_permissions(subject_type, subject_id, camera_id, \
                         can_view_live, can_view_playback, can_export, can_ptz, can_configure) \
                         VALUES('user', ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            uid,
                            cid,
                            i64::from(cp.can_view_live),
                            i64::from(cp.can_view_playback),
                            i64::from(cp.can_export),
                            i64::from(cp.can_ptz),
                            i64::from(cp.can_configure)
                        ],
                    )?;
                    permissions_restored += 1;
                }
            }

            Ok(RestoreSummaryDto {
                settings_restored,
                volumes_restored,
                cameras_restored,
                zones_restored,
                alert_rules_restored,
                users_restored,
                permissions_restored,
            })
        })
        .await?;

    if let Some(ref raw_proxies) = new_trusted_proxies
        && let Ok(mut guard) = state.trusted_proxies.write()
    {
        *guard = parse_trusted_proxies(raw_proxies);
    }
    let _ =
        crate::modules::notifications::alert_mode_service::reload_alert_mode_cache_from_db(state);
    if let Ok(sys_settings) = state.pool.read(read_system_settings)
        && let Ok(mut guard) = state.watchdog_settings.write()
    {
        *guard = WatchdogSettingsCache::from_system_settings(&sys_settings);
    }

    if let Some(a) = actor {
        log_audit_event(
            &state.writer,
            Some(a.user_id),
            a.username.clone(),
            "system",
            "config_restored",
            None,
            a.client_ip.clone(),
            json!({
                "cameras_restored": summary.cameras_restored,
                "volumes_restored": summary.volumes_restored,
            }),
        );
    }

    for v in state.pool.read(|conn| {
        let mut stmt = conn.prepare("SELECT uuid, mount_path FROM storage_volumes")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })? {
        let _ = write_volume_meta(Path::new(&v.1), &v.0, &state.db_uuid, now_ms);
    }

    Ok(summary)
}
