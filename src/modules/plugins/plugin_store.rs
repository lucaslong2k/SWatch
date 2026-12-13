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
use crate::utils::ssrf_guard::{
    validate_outbound_service_url, validate_outbound_service_url_schemes,
};
use crate::utils::time_formatter::unix_now_ms;

pub const ALLOWED_PLUGIN_TYPES: &[&str] = &[
    "codeproject_ai",
    "local_ai_sidecar",
    "vision_api",
    "s3_offsite",
    "mqtt",
    "go2rtc_sidecar",
];

#[derive(Debug, Clone, Serialize)]
pub struct PluginDto {
    pub id: i64,
    pub name: String,
    pub plugin_type: String,
    pub endpoint_url: String,
    pub config: Value,
    pub max_fps: f64,
    pub timeout_ms: i64,
    pub enabled: bool,
    pub last_status: String,
    pub last_error: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct PluginRowDecrypted {
    pub id: i64,
    pub name: String,
    pub plugin_type: String,
    pub endpoint_url: String,
    pub config: Value,
    pub max_fps: f64,
    pub timeout_ms: i64,
    pub enabled: bool,
    pub last_status: String,
    pub last_error: Option<String>,
    pub updated_at: i64,
}

impl PluginRowDecrypted {
    pub fn into_masked_dto(self) -> PluginDto {
        PluginDto {
            id: self.id,
            name: self.name,
            plugin_type: self.plugin_type,
            endpoint_url: self.endpoint_url,
            config: mask_secret_fields(&self.config),
            max_fps: self.max_fps,
            timeout_ms: self.timeout_ms,
            enabled: self.enabled,
            last_status: self.last_status,
            last_error: self.last_error,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CreatePluginRequest {
    pub name: String,
    pub plugin_type: String,
    pub endpoint_url: String,
    pub config: Option<Value>,
    pub max_fps: Option<f64>,
    pub timeout_ms: Option<i64>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UpdatePluginRequest {
    pub name: Option<String>,
    pub endpoint_url: Option<String>,
    pub config: Option<Value>,
    pub max_fps: Option<f64>,
    pub timeout_ms: Option<i64>,
    pub enabled: Option<bool>,
}

fn validate_plugin_type(raw: &str) -> Result<String, AppError> {
    let normalized = raw.trim().to_ascii_lowercase();
    if !ALLOWED_PLUGIN_TYPES.contains(&normalized.as_str()) {
        return Err(AppError::BadRequest(format!(
            "plugin_type '{}' không hợp lệ",
            raw
        )));
    }
    Ok(normalized)
}

fn validate_plugin_name(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() || trimmed.chars().count() > 64 {
        return Err(AppError::BadRequest(
            "Tên plugin phải dài từ 1 đến 64 ký tự".into(),
        ));
    }
    Ok(trimmed)
}

fn normalize_max_fps(val: Option<f64>) -> Result<f64, AppError> {
    let v = val.unwrap_or(2.0);
    if !v.is_finite() {
        return Err(AppError::BadRequest("max_fps không hợp lệ".into()));
    }
    Ok(v.clamp(0.2, 10.0))
}

fn normalize_timeout_ms(val: Option<i64>) -> i64 {
    val.unwrap_or(2000).clamp(200, 15_000)
}

struct RawDbPluginRow {
    id: i64,
    name: String,
    plugin_type: String,
    endpoint_url: String,
    config_enc_json: String,
    max_fps: f64,
    timeout_ms: i64,
    enabled: bool,
    last_status: String,
    last_error: Option<String>,
    updated_at: i64,
}

fn decode_row(key: &str, r: RawDbPluginRow) -> Result<PluginRowDecrypted, AppError> {
    let cfg_val = if r.config_enc_json.trim().is_empty() || r.config_enc_json.trim() == "{}" {
        json!({})
    } else if r.config_enc_json.trim_start().starts_with('{') {
        serde_json::from_str(&r.config_enc_json).unwrap_or_else(|_| json!({}))
    } else {
        let decrypted = decrypt_secret(key, &r.config_enc_json)?;
        serde_json::from_str(&decrypted).unwrap_or_else(|_| json!({}))
    };

    Ok(PluginRowDecrypted {
        id: r.id,
        name: r.name,
        plugin_type: r.plugin_type,
        endpoint_url: r.endpoint_url,
        config: cfg_val,
        max_fps: r.max_fps,
        timeout_ms: r.timeout_ms,
        enabled: r.enabled,
        last_status: r.last_status,
        last_error: r.last_error,
        updated_at: r.updated_at,
    })
}

fn map_raw_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawDbPluginRow> {
    Ok(RawDbPluginRow {
        id: r.get(0)?,
        name: r.get(1)?,
        plugin_type: r.get(2)?,
        endpoint_url: r.get(3)?,
        config_enc_json: r.get(4)?,
        max_fps: r.get(5)?,
        timeout_ms: r.get(6)?,
        enabled: r.get::<_, i64>(7)? == 1,
        last_status: r.get(8)?,
        last_error: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

pub fn list_plugins(state: &AppState) -> Result<Vec<PluginDto>, AppError> {
    let raw_rows = state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, plugin_type, endpoint_url, config_enc_json, max_fps, timeout_ms, \
             enabled, last_status, last_error, updated_at \
             FROM plugins ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], map_raw_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;

    raw_rows
        .into_iter()
        .map(|r| Ok(decode_row(&state.master_enc_key, r)?.into_masked_dto()))
        .collect()
}

pub fn get_plugin_decrypted(
    state: &AppState,
    plugin_id: i64,
) -> Result<PluginRowDecrypted, AppError> {
    let raw = state.pool.read(|conn| {
        conn.query_row(
            "SELECT id, name, plugin_type, endpoint_url, config_enc_json, max_fps, timeout_ms, \
             enabled, last_status, last_error, updated_at \
             FROM plugins WHERE id = ?1",
            params![plugin_id],
            map_raw_row,
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("Plugin #{plugin_id} không tồn tại")))
    })?;
    decode_row(&state.master_enc_key, raw)
}

pub fn list_enabled_plugins_decrypted(
    state: &AppState,
    types: &[&str],
) -> Result<Vec<PluginRowDecrypted>, AppError> {
    let raw_rows = state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, name, plugin_type, endpoint_url, config_enc_json, max_fps, timeout_ms, \
             enabled, last_status, last_error, updated_at \
             FROM plugins WHERE enabled = 1 ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], map_raw_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;

    let mut out = Vec::new();
    for raw in raw_rows {
        if types.is_empty() || types.contains(&raw.plugin_type.as_str()) {
            out.push(decode_row(&state.master_enc_key, raw)?);
        }
    }
    Ok(out)
}

fn validate_plugin_endpoint(plugin_type: &str, raw_url: &str) -> Result<String, AppError> {
    let parsed = if plugin_type == "mqtt" {
        let trimmed = raw_url.trim();
        let candidate = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("mqtt://{trimmed}")
        };
        validate_outbound_service_url_schemes(&candidate, &["mqtt", "mqtts", "http", "https"])?
    } else {
        validate_outbound_service_url(raw_url)?
    };
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

pub async fn create_plugin(
    state: &AppState,
    actor: &AuthUser,
    req: CreatePluginRequest,
) -> Result<PluginDto, AppError> {
    let name = validate_plugin_name(&req.name)?;
    let plugin_type = validate_plugin_type(&req.plugin_type)?;
    let endpoint_url = validate_plugin_endpoint(&plugin_type, &req.endpoint_url)?;
    let max_fps = normalize_max_fps(req.max_fps)?;
    let timeout_ms = normalize_timeout_ms(req.timeout_ms);
    let enabled = req.enabled.unwrap_or(true);

    let cfg_val = match req.config {
        Some(Value::Object(m)) => Value::Object(m),
        Some(Value::Null) | None => json!({}),
        Some(_) => return Err(AppError::BadRequest("config phải là JSON object".into())),
    };
    let cfg_enc = encrypt_secret(&state.master_enc_key, &cfg_val.to_string())?;
    let now_ms = unix_now_ms();

    let name_c = name.clone();
    let type_c = plugin_type.clone();
    let ep_c = endpoint_url.clone();
    let plugin_id = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO plugins(\
                 name, plugin_type, endpoint_url, config_enc_json, max_fps, timeout_ms, \
                 enabled, last_status, last_error, updated_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'idle', NULL, ?8)",
                params![
                    name_c,
                    type_c,
                    ep_c,
                    cfg_enc,
                    max_fps,
                    timeout_ms,
                    i64::from(enabled),
                    now_ms
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await?;

    state.plugin_manager.reset_circuit(plugin_id).await;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "plugins",
        "plugin_created",
        Some(plugin_id.to_string()),
        &actor.client_ip,
        json!({ "name": name, "plugin_type": plugin_type, "enabled": enabled }),
    );

    Ok(PluginDto {
        id: plugin_id,
        name,
        plugin_type,
        endpoint_url,
        config: mask_secret_fields(&cfg_val),
        max_fps,
        timeout_ms,
        enabled,
        last_status: "idle".to_string(),
        last_error: None,
        updated_at: now_ms,
    })
}

pub async fn update_plugin(
    state: &AppState,
    actor: &AuthUser,
    plugin_id: i64,
    req: UpdatePluginRequest,
) -> Result<PluginDto, AppError> {
    let existing = get_plugin_decrypted(state, plugin_id)?;

    let next_name = match req.name {
        Some(ref raw) => validate_plugin_name(raw)?,
        None => existing.name,
    };
    let next_endpoint = match req.endpoint_url {
        Some(ref raw) => validate_plugin_endpoint(&existing.plugin_type, raw)?,
        None => existing.endpoint_url,
    };
    let next_max_fps = match req.max_fps {
        Some(v) => normalize_max_fps(Some(v))?,
        None => existing.max_fps,
    };
    let next_timeout = match req.timeout_ms {
        Some(v) => normalize_timeout_ms(Some(v)),
        None => existing.timeout_ms,
    };
    let next_enabled = req.enabled.unwrap_or(existing.enabled);

    let mut next_cfg = match req.config {
        Some(Value::Object(m)) => {
            let mut incoming = Value::Object(m);
            merge_preserved_secrets(&mut incoming, &existing.config);
            incoming
        }
        Some(Value::Null) | None => existing.config.clone(),
        Some(_) => return Err(AppError::BadRequest("config phải là JSON object".into())),
    };
    merge_preserved_secrets(&mut next_cfg, &existing.config);

    let cfg_enc = encrypt_secret(&state.master_enc_key, &next_cfg.to_string())?;
    let now_ms = unix_now_ms();
    let name_c = next_name.clone();
    let ep_c = next_endpoint.clone();

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE plugins SET name = ?1, endpoint_url = ?2, config_enc_json = ?3, \
                 max_fps = ?4, timeout_ms = ?5, enabled = ?6, last_status = 'idle', last_error = NULL, updated_at = ?7 \
                 WHERE id = ?8",
                params![
                    name_c,
                    ep_c,
                    cfg_enc,
                    next_max_fps,
                    next_timeout,
                    i64::from(next_enabled),
                    now_ms,
                    plugin_id
                ],
            )?;
            Ok(())
        })
        .await?;

    state.plugin_manager.reset_circuit(plugin_id).await;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "plugins",
        "plugin_updated",
        Some(plugin_id.to_string()),
        &actor.client_ip,
        json!({ "name": next_name, "enabled": next_enabled }),
    );

    Ok(PluginDto {
        id: plugin_id,
        name: next_name,
        plugin_type: existing.plugin_type,
        endpoint_url: next_endpoint,
        config: mask_secret_fields(&next_cfg),
        max_fps: next_max_fps,
        timeout_ms: next_timeout,
        enabled: next_enabled,
        last_status: "idle".to_string(),
        last_error: None,
        updated_at: now_ms,
    })
}

pub async fn delete_plugin(
    state: &AppState,
    actor: &AuthUser,
    plugin_id: i64,
) -> Result<(), AppError> {
    let existing = get_plugin_decrypted(state, plugin_id)?;
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute("DELETE FROM plugins WHERE id = ?1", params![plugin_id])?;
            Ok(())
        })
        .await?;
    state.plugin_manager.reset_circuit(plugin_id).await;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "plugins",
        "plugin_deleted",
        Some(plugin_id.to_string()),
        &actor.client_ip,
        json!({ "name": existing.name, "plugin_type": existing.plugin_type }),
    );
    Ok(())
}

pub async fn update_plugin_runtime_status(
    state: &AppState,
    plugin_id: i64,
    status: &str,
    last_error: Option<&str>,
) {
    let status_c = status.to_string();
    let err_c = last_error.map(|s| s.chars().take(512).collect::<String>());
    let now_ms = unix_now_ms();
    let _ = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE plugins SET last_status = ?1, last_error = ?2, updated_at = ?3 WHERE id = ?4",
                params![status_c, err_c, now_ms, plugin_id],
            )?;
            Ok(())
        })
        .await;
}
