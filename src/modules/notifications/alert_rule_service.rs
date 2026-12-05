use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app_state::AppState;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{
    decrypt_secret, encrypt_secret, mask_secret_fields, merge_preserved_secrets,
};
use crate::utils::ssrf_guard::validate_outbound_service_url;
use crate::utils::time_formatter::{unix_now_ms, utc_components};

pub const ALLOWED_MODES: &[&str] = &["home", "away", "night"];
pub const ALLOWED_TRIGGERS: &[&str] = &[
    "motion",
    "tamper",
    "line_crossing",
    "ai_object",
    "onvif",
    "ac_power_lost",
    "battery_critical",
    "storage_floor",
    "smart_warning",
    "system_update",
];

#[derive(Debug, Clone, Serialize)]
pub struct NotificationChannelDto {
    pub id: i64,
    pub name: String,
    pub channel_type: String,
    pub config: Value,
    pub attach_snapshot: bool,
    pub attach_clip: bool,
    pub cooldown_secs: i64,
    pub enabled: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct NotificationChannelDecrypted {
    pub id: i64,
    pub name: String,
    pub logical_type: String,
    pub config: Value,
    pub attach_snapshot: bool,
    pub attach_clip: bool,
    pub cooldown_secs: i64,
    pub enabled: bool,
    pub created_at: i64,
}

impl NotificationChannelDecrypted {
    pub fn into_masked_dto(self) -> NotificationChannelDto {
        NotificationChannelDto {
            id: self.id,
            name: self.name,
            channel_type: self.logical_type,
            config: mask_secret_fields(&self.config),
            attach_snapshot: self.attach_snapshot,
            attach_clip: self.attach_clip,
            cooldown_secs: self.cooldown_secs,
            enabled: self.enabled,
            created_at: self.created_at,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateChannelRequest {
    pub name: String,
    pub channel_type: String,
    pub config: Option<Value>,
    pub attach_snapshot: Option<bool>,
    pub attach_clip: Option<bool>,
    pub cooldown_secs: Option<i64>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateChannelRequest {
    pub name: Option<String>,
    pub channel_type: Option<String>,
    pub config: Option<Value>,
    pub attach_snapshot: Option<bool>,
    pub attach_clip: Option<bool>,
    pub cooldown_secs: Option<i64>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AlertRuleDto {
    pub id: i64,
    pub name: String,
    pub camera_id: Option<i64>,
    pub zone_id: Option<i64>,
    pub active_modes: Vec<String>,
    pub trigger_types: Vec<String>,
    pub target_labels: Vec<String>,
    pub min_confidence: f64,
    pub schedule: Value,
    pub channel_ids: Vec<i64>,
    pub sync_offsite: bool,
    pub enabled: bool,
    pub created_at: i64,
}

#[derive(Debug, Deserialize)]
pub struct CreateAlertRuleRequest {
    pub name: String,
    pub camera_id: Option<i64>,
    pub zone_id: Option<i64>,
    pub active_modes: Option<Vec<String>>,
    pub trigger_types: Option<Vec<String>>,
    pub target_labels: Option<Vec<String>>,
    pub min_confidence: Option<f64>,
    pub schedule: Option<Value>,
    pub channel_ids: Option<Vec<i64>>,
    pub sync_offsite: Option<bool>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateAlertRuleRequest {
    pub name: Option<String>,
    pub camera_id: Option<Option<i64>>,
    pub zone_id: Option<Option<i64>>,
    pub active_modes: Option<Vec<String>>,
    pub trigger_types: Option<Vec<String>>,
    pub target_labels: Option<Vec<String>>,
    pub min_confidence: Option<f64>,
    pub schedule: Option<Value>,
    pub channel_ids: Option<Vec<i64>>,
    pub sync_offsite: Option<bool>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct AlertEvalContext {
    pub camera_id: Option<i64>,
    pub zone_id: Option<i64>,
    pub event_type: String,
    pub label: String,
    pub confidence: f64,
    pub alert_mode: String,
    pub is_snoozed: bool,
    pub timestamp_ms: i64,
}

fn validate_nonempty_name(raw: &str, entity: &str) -> Result<String, AppError> {
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() || trimmed.chars().count() > 64 {
        return Err(AppError::BadRequest(format!(
            "Tên {entity} phải dài từ 1 đến 64 ký tự"
        )));
    }
    Ok(trimmed)
}

/// Maps logical API channel types (`zalo_bridge`, `telegram`, etc.) onto the SQLite CHECK constraint
/// (`telegram | zalo_bot | zalo_oa | discord | webhook | mqtt`) without altering database schema.
fn map_logical_to_storage_type(
    logical: &str,
    cfg: &mut Value,
) -> Result<(String, &'static str), AppError> {
    let norm = logical.trim().to_ascii_lowercase();
    let db_type = match norm.as_str() {
        "telegram" => "telegram",
        "zalo_bot" => {
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert("zalo_mode".to_string(), json!("zalo_bot"));
            }
            "zalo_bot"
        }
        "zalo_bridge" => {
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert("zalo_mode".to_string(), json!("zalo_bridge"));
            }
            "zalo_bot"
        }
        "zalo_oa" => {
            if let Some(obj) = cfg.as_object_mut() {
                obj.insert("zalo_mode".to_string(), json!("zalo_oa"));
            }
            "zalo_oa"
        }
        "discord" => "discord",
        "webhook" => "webhook",
        "mqtt" => "mqtt",
        _ => {
            return Err(AppError::BadRequest(format!(
                "channel_type '{logical}' không được hỗ trợ"
            )));
        }
    };
    Ok((norm, db_type))
}

fn map_storage_to_logical_type(db_type: &str, cfg: &Value) -> String {
    if db_type == "zalo_bot"
        && cfg.get("zalo_mode").and_then(|v| v.as_str()) == Some("zalo_bridge")
    {
        return "zalo_bridge".to_string();
    }
    db_type.to_string()
}

fn validate_channel_config(logical_type: &str, cfg: &Value) -> Result<(), AppError> {
    let str_field = |keys: &[&str]| -> String {
        for k in keys {
            if let Some(v) = cfg.get(*k).and_then(|x| x.as_str()) {
                let t = v.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
        String::new()
    };

    match logical_type {
        "telegram" => {
            if str_field(&["bot_token"]).is_empty() || str_field(&["chat_id"]).is_empty() {
                return Err(AppError::BadRequest(
                    "Telegram yêu cầu bot_token và chat_id".into(),
                ));
            }
            let api_base = str_field(&["api_base_url"]);
            if !api_base.is_empty() {
                validate_outbound_service_url(&api_base)?;
            }
        }
        "zalo_bot" => {
            let url = str_field(&["webhook_url", "url"]);
            if url.is_empty() {
                return Err(AppError::BadRequest("Zalo Bot yêu cầu webhook_url".into()));
            }
            validate_outbound_service_url(&url)?;
        }
        "zalo_oa" => {
            if str_field(&["access_token"]).is_empty()
                || str_field(&["recipient_id", "recipient_user_id"]).is_empty()
            {
                return Err(AppError::BadRequest(
                    "Zalo OA v3 yêu cầu access_token và recipient_id".into(),
                ));
            }
            let api_url = str_field(&["api_url", "endpoint_url"]);
            if !api_url.is_empty() {
                validate_outbound_service_url(&api_url)?;
            }
        }
        "zalo_bridge" => {
            let url = str_field(&["bridge_url", "webhook_url", "url"]);
            if url.is_empty() {
                return Err(AppError::BadRequest("Zalo Bridge yêu cầu bridge_url".into()));
            }
            validate_outbound_service_url(&url)?;
        }
        "discord" | "webhook" => {
            let url = str_field(&["webhook_url", "url"]);
            if url.is_empty() {
                return Err(AppError::BadRequest(format!(
                    "Kênh {logical_type} yêu cầu URL đích"
                )));
            }
            validate_outbound_service_url(&url)?;
        }
        "mqtt" => {}
        _ => {}
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_channel_row(
    key: &str,
    id: i64,
    name: String,
    db_type: String,
    cfg_enc: String,
    attach_snapshot: bool,
    attach_clip: bool,
    cooldown_secs: i64,
    enabled: bool,
    created_at: i64,
) -> Result<NotificationChannelDecrypted, AppError> {
    let cfg = if cfg_enc.trim().is_empty() || cfg_enc.trim() == "{}" {
        json!({})
    } else if cfg_enc.trim_start().starts_with('{') {
        serde_json::from_str(&cfg_enc).unwrap_or_else(|_| json!({}))
    } else {
        let dec = decrypt_secret(key, &cfg_enc)?;
        serde_json::from_str(&dec).unwrap_or_else(|_| json!({}))
    };
    let logical_type = map_storage_to_logical_type(&db_type, &cfg);
    Ok(NotificationChannelDecrypted {
        id,
        name,
        logical_type,
        config: cfg,
        attach_snapshot,
        attach_clip,
        cooldown_secs,
        enabled,
        created_at,
    })
}

pub fn list_channels(state: &AppState) -> Result<Vec<NotificationChannelDto>, AppError> {
    let rows = state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, channel_type, config_enc_json, attach_snapshot, attach_clip, \
             cooldown_secs, enabled, created_at FROM notification_channels ORDER BY id ASC",
        )?;
        let out = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)? == 1,
                    r.get::<_, i64>(5)? == 1,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)? == 1,
                    r.get::<_, i64>(8)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(out)
    })?;

    rows.into_iter()
        .map(
            |(id, name, db_type, enc, snap, clip, cd, en, created)| {
                Ok(decode_channel_row(
                    &state.master_enc_key,
                    id,
                    name,
                    db_type,
                    enc,
                    snap,
                    clip,
                    cd,
                    en,
                    created,
                )?
                .into_masked_dto())
            },
        )
        .collect()
}

pub fn get_channel_decrypted(
    state: &AppState,
    channel_id: i64,
) -> Result<NotificationChannelDecrypted, AppError> {
    let row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT id, name, channel_type, config_enc_json, attach_snapshot, attach_clip, \
             cooldown_secs, enabled, created_at FROM notification_channels WHERE id = ?1",
            params![channel_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)? == 1,
                    r.get::<_, i64>(5)? == 1,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)? == 1,
                    r.get::<_, i64>(8)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("Kênh thông báo #{channel_id} không tồn tại")))
    })?;
    decode_channel_row(
        &state.master_enc_key,
        row.0,
        row.1,
        row.2,
        row.3,
        row.4,
        row.5,
        row.6,
        row.7,
        row.8,
    )
}

pub async fn create_channel(
    state: &AppState,
    actor: &AuthUser,
    req: CreateChannelRequest,
) -> Result<NotificationChannelDto, AppError> {
    let name = validate_nonempty_name(&req.name, "kênh thông báo")?;
    let mut cfg = match req.config {
        Some(Value::Object(m)) => Value::Object(m),
        Some(Value::Null) | None => json!({}),
        Some(_) => return Err(AppError::BadRequest("config phải là JSON object".into())),
    };
    let (logical_type, db_type) = map_logical_to_storage_type(&req.channel_type, &mut cfg)?;
    validate_channel_config(&logical_type, &cfg)?;

    let attach_snapshot = req.attach_snapshot.unwrap_or(true);
    let attach_clip = req.attach_clip.unwrap_or(false);
    let cooldown_secs = req.cooldown_secs.unwrap_or(30).clamp(0, 3600);
    let enabled = req.enabled.unwrap_or(true);
    let cfg_enc = encrypt_secret(&state.master_enc_key, &cfg.to_string())?;
    let now_ms = unix_now_ms();

    let name_c = name.clone();
    let db_type_s = db_type.to_string();
    let cid = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO notification_channels(\
                 name, channel_type, config_enc_json, attach_snapshot, attach_clip, \
                 cooldown_secs, enabled, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    name_c,
                    db_type_s,
                    cfg_enc,
                    i64::from(attach_snapshot),
                    i64::from(attach_clip),
                    cooldown_secs,
                    i64::from(enabled),
                    now_ms
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "notifications",
        "channel_created",
        Some(cid.to_string()),
        &actor.client_ip,
        json!({ "name": name, "channel_type": logical_type }),
    );

    Ok(NotificationChannelDto {
        id: cid,
        name,
        channel_type: logical_type,
        config: mask_secret_fields(&cfg),
        attach_snapshot,
        attach_clip,
        cooldown_secs,
        enabled,
        created_at: now_ms,
    })
}

pub async fn update_channel(
    state: &AppState,
    actor: &AuthUser,
    channel_id: i64,
    req: UpdateChannelRequest,
) -> Result<NotificationChannelDto, AppError> {
    let existing = get_channel_decrypted(state, channel_id)?;
    let next_name = match req.name {
        Some(ref raw) => validate_nonempty_name(raw, "kênh thông báo")?,
        None => existing.name,
    };

    let mut next_cfg = match req.config {
        Some(Value::Object(m)) => Value::Object(m),
        Some(Value::Null) | None => existing.config.clone(),
        Some(_) => return Err(AppError::BadRequest("config phải là JSON object".into())),
    };
    merge_preserved_secrets(&mut next_cfg, &existing.config);

    let want_logical = req
        .channel_type
        .as_deref()
        .unwrap_or(&existing.logical_type);
    let (logical_type, db_type) = map_logical_to_storage_type(want_logical, &mut next_cfg)?;
    validate_channel_config(&logical_type, &next_cfg)?;

    let attach_snapshot = req.attach_snapshot.unwrap_or(existing.attach_snapshot);
    let attach_clip = req.attach_clip.unwrap_or(existing.attach_clip);
    let cooldown_secs = req
        .cooldown_secs
        .unwrap_or(existing.cooldown_secs)
        .clamp(0, 3600);
    let enabled = req.enabled.unwrap_or(existing.enabled);
    let cfg_enc = encrypt_secret(&state.master_enc_key, &next_cfg.to_string())?;

    let name_c = next_name.clone();
    let db_type_s = db_type.to_string();
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE notification_channels SET name = ?1, channel_type = ?2, config_enc_json = ?3, \
                 attach_snapshot = ?4, attach_clip = ?5, cooldown_secs = ?6, enabled = ?7 \
                 WHERE id = ?8",
                params![
                    name_c,
                    db_type_s,
                    cfg_enc,
                    i64::from(attach_snapshot),
                    i64::from(attach_clip),
                    cooldown_secs,
                    i64::from(enabled),
                    channel_id
                ],
            )?;
            Ok(())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "notifications",
        "channel_updated",
        Some(channel_id.to_string()),
        &actor.client_ip,
        json!({ "name": next_name, "channel_type": logical_type, "enabled": enabled }),
    );

    Ok(NotificationChannelDto {
        id: channel_id,
        name: next_name,
        channel_type: logical_type,
        config: mask_secret_fields(&next_cfg),
        attach_snapshot,
        attach_clip,
        cooldown_secs,
        enabled,
        created_at: existing.created_at,
    })
}

pub async fn delete_channel(
    state: &AppState,
    actor: &AuthUser,
    channel_id: i64,
) -> Result<(), AppError> {
    let existing = get_channel_decrypted(state, channel_id)?;
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "DELETE FROM notification_channels WHERE id = ?1",
                params![channel_id],
            )?;
            Ok(())
        })
        .await?;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "notifications",
        "channel_deleted",
        Some(channel_id.to_string()),
        &actor.client_ip,
        json!({ "name": existing.name, "channel_type": existing.logical_type }),
    );
    Ok(())
}

fn validate_mode_list(raw: Option<Vec<String>>) -> Result<Vec<String>, AppError> {
    let list = raw.unwrap_or_else(|| vec!["away".into(), "night".into()]);
    let mut out = Vec::new();
    for item in list {
        let m = item.trim().to_ascii_lowercase();
        if !ALLOWED_MODES.contains(&m.as_str()) {
            return Err(AppError::BadRequest(format!("Chế độ '{item}' không hợp lệ")));
        }
        if !out.contains(&m) {
            out.push(m);
        }
    }
    if out.is_empty() {
        return Err(AppError::BadRequest(
            "active_modes phải chọn ít nhất 1 chế độ (home/away/night)".into(),
        ));
    }
    Ok(out)
}

fn validate_trigger_list(raw: Option<Vec<String>>) -> Result<Vec<String>, AppError> {
    let list = raw.unwrap_or_else(|| {
        vec!["motion".into(), "onvif".into(), "ai_object".into()]
    });
    let mut out = Vec::new();
    for item in list {
        let t = item.trim().to_ascii_lowercase();
        if !ALLOWED_TRIGGERS.contains(&t.as_str()) {
            return Err(AppError::BadRequest(format!(
                "Loại sự kiện trigger '{item}' không hợp lệ"
            )));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if out.is_empty() {
        return Err(AppError::BadRequest(
            "trigger_types phải chọn ít nhất 1 loại sự kiện".into(),
        ));
    }
    Ok(out)
}

fn clean_labels(raw: Option<Vec<String>>) -> Vec<String> {
    raw.unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn map_alert_rule_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AlertRuleDto> {
    let modes_s: String = r.get(4)?;
    let triggers_s: String = r.get(5)?;
    let labels_s: String = r.get(6)?;
    let sched_s: String = r.get(8)?;
    let ch_s: String = r.get(9)?;
    Ok(AlertRuleDto {
        id: r.get(0)?,
        name: r.get(1)?,
        camera_id: r.get(2)?,
        zone_id: r.get(3)?,
        active_modes: serde_json::from_str(&modes_s).unwrap_or_default(),
        trigger_types: serde_json::from_str(&triggers_s).unwrap_or_default(),
        target_labels: serde_json::from_str(&labels_s).unwrap_or_default(),
        min_confidence: r.get(7)?,
        schedule: serde_json::from_str(&sched_s).unwrap_or_else(|_| json!({})),
        channel_ids: serde_json::from_str(&ch_s).unwrap_or_default(),
        sync_offsite: r.get::<_, i64>(10)? == 1,
        enabled: r.get::<_, i64>(11)? == 1,
        created_at: r.get(12)?,
    })
}

pub fn list_alert_rules(state: &AppState) -> Result<Vec<AlertRuleDto>, AppError> {
    state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, camera_id, zone_id, active_modes_json, trigger_types_json, \
             target_labels_json, min_confidence, schedule_json, channel_ids_json, \
             sync_offsite, enabled, created_at FROM alert_rules ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], map_alert_rule_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

pub fn get_alert_rule(state: &AppState, rule_id: i64) -> Result<AlertRuleDto, AppError> {
    state.pool.read(|conn| {
        conn.query_row(
            "SELECT id, name, camera_id, zone_id, active_modes_json, trigger_types_json, \
             target_labels_json, min_confidence, schedule_json, channel_ids_json, \
             sync_offsite, enabled, created_at FROM alert_rules WHERE id = ?1",
            params![rule_id],
            map_alert_rule_row,
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("Luật cảnh báo #{rule_id} không tồn tại")))
    })
}

pub async fn create_alert_rule(
    state: &AppState,
    actor: &AuthUser,
    req: CreateAlertRuleRequest,
) -> Result<AlertRuleDto, AppError> {
    let name = validate_nonempty_name(&req.name, "luật cảnh báo")?;
    let active_modes = validate_mode_list(req.active_modes)?;
    let trigger_types = validate_trigger_list(req.trigger_types)?;
    let target_labels = clean_labels(req.target_labels);
    let min_confidence = req.min_confidence.unwrap_or(0.5).clamp(0.0, 1.0);
    let schedule = req.schedule.unwrap_or_else(|| json!({}));
    let channel_ids = req.channel_ids.unwrap_or_default();
    let sync_offsite = req.sync_offsite.unwrap_or(false);
    let enabled = req.enabled.unwrap_or(true);
    let now_ms = unix_now_ms();

    let modes_j = serde_json::to_string(&active_modes).unwrap_or_else(|_| "[]".into());
    let trig_j = serde_json::to_string(&trigger_types).unwrap_or_else(|_| "[]".into());
    let lbl_j = serde_json::to_string(&target_labels).unwrap_or_else(|_| "[]".into());
    let sched_j = schedule.to_string();
    let ch_j = serde_json::to_string(&channel_ids).unwrap_or_else(|_| "[]".into());
    let name_c = name.clone();
    let cam_id = req.camera_id;
    let zone_id = req.zone_id;

    let rule_id = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO alert_rules(\
                 name, camera_id, zone_id, active_modes_json, trigger_types_json, \
                 target_labels_json, min_confidence, schedule_json, channel_ids_json, \
                 sync_offsite, enabled, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    name_c,
                    cam_id,
                    zone_id,
                    modes_j,
                    trig_j,
                    lbl_j,
                    min_confidence,
                    sched_j,
                    ch_j,
                    i64::from(sync_offsite),
                    i64::from(enabled),
                    now_ms
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "notifications",
        "alert_rule_created",
        Some(rule_id.to_string()),
        &actor.client_ip,
        json!({ "name": name, "sync_offsite": sync_offsite }),
    );

    Ok(AlertRuleDto {
        id: rule_id,
        name,
        camera_id: cam_id,
        zone_id,
        active_modes,
        trigger_types,
        target_labels,
        min_confidence,
        schedule,
        channel_ids,
        sync_offsite,
        enabled,
        created_at: now_ms,
    })
}

pub async fn update_alert_rule(
    state: &AppState,
    actor: &AuthUser,
    rule_id: i64,
    req: UpdateAlertRuleRequest,
) -> Result<AlertRuleDto, AppError> {
    let existing = get_alert_rule(state, rule_id)?;
    let next_name = match req.name {
        Some(ref raw) => validate_nonempty_name(raw, "luật cảnh báo")?,
        None => existing.name,
    };
    let cam_id = req.camera_id.unwrap_or(existing.camera_id);
    let zone_id = req.zone_id.unwrap_or(existing.zone_id);
    let active_modes = match req.active_modes {
        Some(v) => validate_mode_list(Some(v))?,
        None => existing.active_modes,
    };
    let trigger_types = match req.trigger_types {
        Some(v) => validate_trigger_list(Some(v))?,
        None => existing.trigger_types,
    };
    let target_labels = match req.target_labels {
        Some(v) => clean_labels(Some(v)),
        None => existing.target_labels,
    };
    let min_confidence = req
        .min_confidence
        .unwrap_or(existing.min_confidence)
        .clamp(0.0, 1.0);
    let schedule = req.schedule.unwrap_or(existing.schedule);
    let channel_ids = req.channel_ids.unwrap_or(existing.channel_ids);
    let sync_offsite = req.sync_offsite.unwrap_or(existing.sync_offsite);
    let enabled = req.enabled.unwrap_or(existing.enabled);

    let modes_j = serde_json::to_string(&active_modes).unwrap_or_else(|_| "[]".into());
    let trig_j = serde_json::to_string(&trigger_types).unwrap_or_else(|_| "[]".into());
    let lbl_j = serde_json::to_string(&target_labels).unwrap_or_else(|_| "[]".into());
    let sched_j = schedule.to_string();
    let ch_j = serde_json::to_string(&channel_ids).unwrap_or_else(|_| "[]".into());
    let name_c = next_name.clone();

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE alert_rules SET name = ?1, camera_id = ?2, zone_id = ?3, \
                 active_modes_json = ?4, trigger_types_json = ?5, target_labels_json = ?6, \
                 min_confidence = ?7, schedule_json = ?8, channel_ids_json = ?9, \
                 sync_offsite = ?10, enabled = ?11 WHERE id = ?12",
                params![
                    name_c,
                    cam_id,
                    zone_id,
                    modes_j,
                    trig_j,
                    lbl_j,
                    min_confidence,
                    sched_j,
                    ch_j,
                    i64::from(sync_offsite),
                    i64::from(enabled),
                    rule_id
                ],
            )?;
            Ok(())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "notifications",
        "alert_rule_updated",
        Some(rule_id.to_string()),
        &actor.client_ip,
        json!({ "name": next_name, "enabled": enabled }),
    );

    Ok(AlertRuleDto {
        id: rule_id,
        name: next_name,
        camera_id: cam_id,
        zone_id,
        active_modes,
        trigger_types,
        target_labels,
        min_confidence,
        schedule,
        channel_ids,
        sync_offsite,
        enabled,
        created_at: existing.created_at,
    })
}

pub async fn delete_alert_rule(
    state: &AppState,
    actor: &AuthUser,
    rule_id: i64,
) -> Result<(), AppError> {
    let existing = get_alert_rule(state, rule_id)?;
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute("DELETE FROM alert_rules WHERE id = ?1", params![rule_id])?;
            Ok(())
        })
        .await?;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "notifications",
        "alert_rule_deleted",
        Some(rule_id.to_string()),
        &actor.client_ip,
        json!({ "name": existing.name }),
    );
    Ok(())
}

fn schedule_allows_timestamp(schedule: &Value, ts_ms: i64) -> bool {
    let Some(obj) = schedule.as_object() else {
        return true;
    };
    let (Some(start_s), Some(end_s)) = (
        obj.get("start").and_then(|v| v.as_str()),
        obj.get("end").and_then(|v| v.as_str()),
    ) else {
        return true;
    };
    let parse_hhmm = |s: &str| -> Option<u32> {
        let (h, m) = s.trim().split_once(':')?;
        let hh: u32 = h.parse().ok()?;
        let mm: u32 = m.parse().ok()?;
        if hh < 24 && mm < 60 {
            Some(hh * 60 + mm)
        } else {
            None
        }
    };
    let (Some(start_min), Some(end_min)) = (parse_hhmm(start_s), parse_hhmm(end_s)) else {
        return true;
    };
    let (_, _, _, hh, mm, _, _) = utc_components(ts_ms / 1_000);
    let cur = u32::from(hh) * 60 + u32::from(mm);
    if start_min <= end_min {
        cur >= start_min && cur <= end_min
    } else {
        cur >= start_min || cur <= end_min
    }
}

/// Evaluates alert rules against an event context, honoring `Home/Away/Night`, `Snooze`,
/// camera/zone filters, trigger types, target AI labels, minimum confidence, and urgent infrastructure bypass.
pub fn evaluate_matching_rules(rules: &[AlertRuleDto], ctx: &AlertEvalContext) -> Vec<AlertRuleDto> {
    let is_urgent_infra = matches!(
        ctx.event_type.as_str(),
        "ac_power_lost"
            | "battery_critical"
            | "storage_floor"
            | "smart_warning"
            | "system_update"
    );

    if ctx.is_snoozed && !is_urgent_infra {
        return Vec::new();
    }

    rules
        .iter()
        .filter(|rule| {
            if !rule.enabled {
                return false;
            }
            let trigger_matches = rule
                .trigger_types
                .iter()
                .any(|t| t.eq_ignore_ascii_case(&ctx.event_type))
                || (ctx.label.eq_ignore_ascii_case("person")
                    && ctx.event_type.eq_ignore_ascii_case("onvif")
                    && rule.trigger_types.iter().any(|t| {
                        t.eq_ignore_ascii_case("ai_object") || t.eq_ignore_ascii_case("motion")
                    }));
            if !trigger_matches {
                return false;
            }
            if !schedule_allows_timestamp(&rule.schedule, ctx.timestamp_ms) {
                return false;
            }
            if is_urgent_infra {
                return true;
            }
            if !rule
                .active_modes
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&ctx.alert_mode))
            {
                return false;
            }
            if let Some(req_cam) = rule.camera_id
                && ctx.camera_id != Some(req_cam)
            {
                return false;
            }
            if let Some(req_zone) = rule.zone_id
                && ctx.zone_id != Some(req_zone)
            {
                return false;
            }
            if ctx.confidence < rule.min_confidence {
                return false;
            }
            if !rule.target_labels.is_empty()
                && !rule
                    .target_labels
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case(&ctx.label))
            {
                return false;
            }
            true
        })
        .cloned()
        .collect()
}
