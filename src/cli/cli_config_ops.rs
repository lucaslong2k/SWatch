use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use http::Method;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use serde_json::json;

use crate::app_state::AppState;
use crate::config::app_config::bootstrap_system;
use crate::config::config_backup_service::{
    BACKUP_SCHEMA_VERSION, ConfigBackupEnvelope,
    restore_config_backup as apply_config_backup_envelope,
};
use crate::config::hardware_profile::HardwareProfile;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::db::schema_migrator::{LATEST_SCHEMA_VERSION, current_schema_version};
use crate::db::sqlite_pool::SqlitePool;
use crate::utils::api_response::AppError;
use crate::utils::cli_table::format_table;
use crate::utils::crypto_helper::sha256_hex;
use crate::utils::time_formatter::unix_now_ms;

use super::cli_json_output::{render_json, render_json_list};
use super::cli_local_daemon_client::{daemon_message, try_local_daemon_json};
use super::cli_offline_write_guard::{
    acquire_lifecycle_guard, acquire_offline_write_guard, open_offline_write_session,
};
use super::cli_readonly_db::open_readonly_pool;
use super::cli_runner::{
    run_backup_config_command, run_set_port_command_detailed, sync_sqlite_ownership_to_dir,
};

const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";

const SECRET_KEY_SUFFIXES: [&str; 5] =
    ["_secret", "_password", "_token", "_private_key", "_api_key"];
const MAX_SETTING_KEY_LEN: usize = 64;
const MAX_SETTING_VALUE_LEN: usize = 4096;

#[derive(Debug, Clone, Serialize)]
pub struct CliSettingRow {
    pub key: String,
    pub value: String,
    pub value_type: String,
}

pub fn is_secret_setting_key(key: &str) -> bool {
    key == "master_enc_key"
        || key == "jwt_secret"
        || SECRET_KEY_SUFFIXES
            .iter()
            .any(|suffix| key.ends_with(suffix))
}

fn hidden_key_error(key: &str) -> AppError {
    AppError::BadRequest(format!(
        "Khóa '{key}' là bí mật nội bộ và bị ẩn khỏi dòng lệnh"
    ))
}

pub fn query_setting_rows(
    data_dir: &Path,
    key: Option<&str>,
) -> Result<Vec<CliSettingRow>, AppError> {
    if let Some(k) = key
        && is_secret_setting_key(k)
    {
        return Err(hidden_key_error(k));
    }
    let pool = open_readonly_pool(data_dir)?;
    let mut rows = pool.read(|conn| {
        let mut stmt =
            conn.prepare("SELECT key, value, value_type FROM settings ORDER BY key ASC")?;
        let all = stmt
            .query_map([], |r| {
                Ok(CliSettingRow {
                    key: r.get(0)?,
                    value: r.get(1)?,
                    value_type: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(all)
    })?;
    rows.retain(|row| !is_secret_setting_key(&row.key));
    if let Some(k) = key {
        rows.retain(|row| row.key == k);
        if rows.is_empty() {
            return Err(AppError::NotFound(format!("Không tìm thấy cấu hình '{k}'")));
        }
    }
    Ok(rows)
}

pub fn run_config_get_command(
    data_dir: &Path,
    key: Option<&str>,
    json_output: bool,
) -> Result<String, AppError> {
    let rows = query_setting_rows(data_dir, key)?;
    if json_output {
        return render_json_list("settings", &rows);
    }
    if key.is_some() && rows.len() == 1 {
        return Ok(format!("{}\n", rows[0].value));
    }
    let table_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| vec![r.key.clone(), r.value.clone(), r.value_type.clone()])
        .collect();
    Ok(format_table(&["KEY", "VALUE", "TYPE"], &table_rows))
}

fn validate_setting_key(key: &str) -> Result<(), AppError> {
    let valid = !key.is_empty()
        && key.len() <= MAX_SETTING_KEY_LEN
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !valid {
        return Err(AppError::BadRequest(format!(
            "Tên khóa cấu hình không hợp lệ: '{key}' (chỉ a-z, 0-9, _; tối đa {MAX_SETTING_KEY_LEN} ký tự)"
        )));
    }
    if is_secret_setting_key(key) {
        return Err(hidden_key_error(key));
    }
    Ok(())
}

fn infer_value_type(value: &str) -> &'static str {
    if matches!(value, "true" | "false") {
        "bool"
    } else if value.parse::<i64>().is_ok() {
        "int"
    } else {
        "string"
    }
}

fn validate_value_for_type(key: &str, value: &str, value_type: &str) -> Result<(), AppError> {
    let ok = match value_type {
        "int" => value.parse::<i64>().is_ok(),
        "bool" => matches!(value, "true" | "false" | "1" | "0"),
        _ => true,
    };
    if !ok {
        return Err(AppError::BadRequest(format!(
            "Giá trị '{value}' không hợp lệ cho khóa '{key}' (kiểu {value_type})"
        )));
    }
    if key == "server_port" {
        let port = value.parse::<u16>().ok().filter(|p| *p >= 1024);
        if port.is_none() {
            return Err(AppError::BadRequest(
                "server_port phải nằm trong khoảng 1024..=65535".into(),
            ));
        }
    }
    Ok(())
}

pub fn validate_public_setting_kv(
    key: &str,
    value: &str,
    existing_type: Option<&str>,
) -> Result<String, AppError> {
    validate_setting_key(key)?;
    if value.len() > MAX_SETTING_VALUE_LEN {
        return Err(AppError::BadRequest(format!(
            "Giá trị cấu hình quá dài (tối đa {MAX_SETTING_VALUE_LEN} ký tự)"
        )));
    }
    let value_type = existing_type
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| infer_value_type(value).to_string());
    validate_value_for_type(key, value, &value_type)?;
    Ok(value_type)
}

#[derive(Debug, Clone, Serialize)]
pub struct CliConfigSetOutcome {
    pub key: String,
    pub value: String,
    pub value_type: String,
}

pub async fn run_config_set_command(
    data_dir: &Path,
    key: &str,
    value: &str,
    json_output: bool,
) -> Result<String, AppError> {
    validate_setting_key(key)?;
    if value.len() > MAX_SETTING_VALUE_LEN {
        return Err(AppError::BadRequest(format!(
            "Giá trị cấu hình quá dài (tối đa {MAX_SETTING_VALUE_LEN} ký tự)"
        )));
    }
    open_readonly_pool(data_dir)?;
    let lifecycle = acquire_lifecycle_guard(data_dir)?;
    if let Some((status, body)) = try_local_daemon_json(
        data_dir,
        Method::PUT,
        "/api/v1/settings/kv",
        Some(json!({ "key": key, "value": value })),
    )
    .await?
    {
        drop(lifecycle);
        if !status.is_success() {
            return Err(AppError::BadRequest(daemon_message(
                &body,
                "Không cập nhật được cấu hình qua daemon",
            )));
        }
        let value_type = body["data"]["value_type"]
            .as_str()
            .unwrap_or_else(|| infer_value_type(value))
            .to_string();
        let outcome = CliConfigSetOutcome {
            key: key.to_string(),
            value: value.to_string(),
            value_type,
        };
        if json_output {
            return render_json(&outcome);
        }
        return Ok(format!(
            "Đã đặt {} = {} (kiểu {}).\n",
            outcome.key, outcome.value, outcome.value_type
        ));
    }
    drop(lifecycle);
    let session = open_offline_write_session(data_dir)?;
    let writer = DbBatchWriter::start(session.pool.open_writer_conn()?);
    let key_owned = key.to_string();
    let value_owned = value.to_string();
    let now_ms = unix_now_ms();
    let res = writer
        .exec_immediate(move |conn| {
            let existing_type: Option<String> = conn
                .query_row(
                    "SELECT value_type FROM settings WHERE key = ?1",
                    params![key_owned],
                    |r| r.get(0),
                )
                .optional()?;
            let value_type =
                validate_public_setting_kv(&key_owned, &value_owned, existing_type.as_deref())?;
            conn.execute(
                "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key_owned, value_owned, value_type, now_ms],
            )?;
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            Ok(value_type)
        })
        .await;
    writer.shutdown().await;
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    let outcome = CliConfigSetOutcome {
        key: key.to_string(),
        value: value.to_string(),
        value_type: res?,
    };
    if json_output {
        return render_json(&outcome);
    }
    Ok(format!(
        "Đã đặt {} = {} (kiểu {}).\n",
        outcome.key, outcome.value, outcome.value_type
    ))
}

pub async fn run_config_backup_command(
    data_dir: &Path,
    output: Option<PathBuf>,
    json_output: bool,
) -> Result<String, AppError> {
    let path = run_backup_config_command(data_dir, output).await?;
    if json_output {
        return render_json(&json!({
            "backup_path": path.display().to_string(),
            "db_path": data_dir.join("swatch.db").display().to_string(),
        }));
    }
    Ok(format!("Đã sao lưu cấu hình vào: {}\n", path.display()))
}

#[derive(Debug, Clone, Serialize)]
pub struct CliConfigRestoreOutcome {
    pub restored_from: String,
    pub previous_db_backup: Option<String>,
    pub schema_version: i64,
}

enum ParsedBackupSource {
    SqliteDb,
    JsonEnvelope(Box<ConfigBackupEnvelope>),
}

fn is_sqlite_file(file: &Path) -> Result<bool, AppError> {
    let mut handle = File::open(file)?;
    let mut header = [0u8; 16];
    let read = handle.read(&mut header)?;
    Ok(read == 16 && &header == SQLITE_HEADER_MAGIC)
}

fn parse_and_validate_backup_file(file: &Path) -> Result<ParsedBackupSource, AppError> {
    if !file.is_file() {
        return Err(AppError::BadRequest(format!(
            "Không tìm thấy tệp sao lưu: {}",
            file.display()
        )));
    }
    let invalid = || {
        AppError::BadRequest(format!(
            "{} không phải bản sao lưu cấu hình SWatch hợp lệ",
            file.display()
        ))
    };
    if is_sqlite_file(file)? {
        let conn = Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|_| invalid())?;
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(|_| invalid())?;
        let has_settings: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'settings'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| invalid())?;
        if integrity != "ok" || has_settings == 0 {
            return Err(invalid());
        }
        return Ok(ParsedBackupSource::SqliteDb);
    }
    let raw = fs::read_to_string(file).map_err(|_| invalid())?;
    let envelope: ConfigBackupEnvelope = serde_json::from_str(&raw).map_err(|_| invalid())?;
    if envelope.schema_version != BACKUP_SCHEMA_VERSION {
        return Err(AppError::BadRequest(format!(
            "Phiên bản schema sao lưu JSON không tương thích: {}",
            envelope.schema_version
        )));
    }
    let payload_bytes = serde_json::to_vec(&envelope.payload).map_err(|_| invalid())?;
    if sha256_hex(&payload_bytes) != envelope.checksum_sha256 {
        return Err(AppError::BadRequest(
            "Checksum SHA-256 của tệp sao lưu JSON không khớp".into(),
        ));
    }
    Ok(ParsedBackupSource::JsonEnvelope(Box::new(envelope)))
}

fn snapshot_existing_db_if_present(data_dir: &Path) -> Result<Option<PathBuf>, AppError> {
    let db_path = data_dir.join("swatch.db");
    if !db_path.is_file() {
        return Ok(None);
    }
    if let Ok(conn) = Connection::open(&db_path) {
        let _ = conn.busy_timeout(Duration::from_secs(10));
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }
    let backup = data_dir.join(format!("swatch.db.pre-restore-{}.bak", unix_now_ms()));
    fs::copy(&db_path, &backup)?;
    Ok(Some(backup))
}

pub async fn restore_config_backup(
    data_dir: &Path,
    file: &Path,
) -> Result<CliConfigRestoreOutcome, AppError> {
    match parse_and_validate_backup_file(file)? {
        ParsedBackupSource::SqliteDb => {
            let guard = acquire_offline_write_guard(data_dir)?;
            let db_path = data_dir.join("swatch.db");
            let previous_db_backup = snapshot_existing_db_if_present(data_dir)?;
            let staging = data_dir.join("swatch.db.restore.tmp");
            fs::create_dir_all(data_dir)?;
            fs::copy(file, &staging)?;
            fs::rename(&staging, &db_path)?;
            for suffix in ["-wal", "-shm"] {
                let sidecar = data_dir.join(format!("swatch.db{suffix}"));
                if sidecar.exists() {
                    fs::remove_file(sidecar)?;
                }
            }
            let pool = SqlitePool::open(data_dir)?;
            let schema_version = pool.read(current_schema_version)?;
            sync_sqlite_ownership_to_dir(data_dir);
            drop(guard);
            Ok(CliConfigRestoreOutcome {
                restored_from: file.display().to_string(),
                previous_db_backup: previous_db_backup.map(|p| p.display().to_string()),
                schema_version,
            })
        }
        ParsedBackupSource::JsonEnvelope(envelope) => {
            let envelope_json = serde_json::to_value(envelope.as_ref())
                .map_err(|e| AppError::Internal(e.to_string()))?;
            let lifecycle = acquire_lifecycle_guard(data_dir)?;
            if let Some((status, body)) = try_local_daemon_json(
                data_dir,
                Method::POST,
                "/api/v1/system/config-restore",
                Some(envelope_json),
            )
            .await?
            {
                drop(lifecycle);
                if !status.is_success() {
                    return Err(AppError::BadRequest(daemon_message(
                        &body,
                        "Khôi phục cấu hình JSON qua daemon thất bại",
                    )));
                }
                let schema_version = open_readonly_pool(data_dir)?.read(current_schema_version)?;
                return Ok(CliConfigRestoreOutcome {
                    restored_from: file.display().to_string(),
                    previous_db_backup: None,
                    schema_version,
                });
            }
            drop(lifecycle);

            let previous_db_backup = {
                let _pre = acquire_offline_write_guard(data_dir)?;
                snapshot_existing_db_if_present(data_dir)?
            };
            let session = open_offline_write_session(data_dir)?;
            let writer = DbBatchWriter::start(session.pool.open_writer_conn()?);
            let hw = HardwareProfile::detect();
            let boot = match bootstrap_system(&session.pool, &writer, data_dir, 8080).await {
                Ok(b) => b,
                Err(err) => {
                    writer.shutdown().await;
                    return Err(err);
                }
            };
            let state = match AppState::from_bootstrap(
                data_dir.to_path_buf(),
                session.pool.clone(),
                writer.clone(),
                boot,
                hw,
            ) {
                Ok(s) => s,
                Err(err) => {
                    writer.shutdown().await;
                    return Err(err);
                }
            };
            let res = apply_config_backup_envelope(&state, None, *envelope).await;
            writer.shutdown().await;
            let _ = session.pool.checkpoint_truncate();
            let schema_version = session.pool.read(current_schema_version)?;
            sync_sqlite_ownership_to_dir(data_dir);
            drop(session);
            res?;
            Ok(CliConfigRestoreOutcome {
                restored_from: file.display().to_string(),
                previous_db_backup: previous_db_backup.map(|p| p.display().to_string()),
                schema_version,
            })
        }
    }
}

pub async fn run_config_restore_command(
    data_dir: &Path,
    file: &Path,
    json_output: bool,
) -> Result<String, AppError> {
    let outcome = restore_config_backup(data_dir, file).await?;
    if json_output {
        return render_json(&outcome);
    }
    Ok(format!(
        "Đã khôi phục cấu hình từ {} (schema_version={}).\nBản sao DB trước khi khôi phục: {}\n",
        outcome.restored_from,
        outcome.schema_version,
        outcome
            .previous_db_backup
            .as_deref()
            .unwrap_or("(không có)")
    ))
}

#[derive(Debug, Clone, Serialize)]
pub struct CliMigrateOutcome {
    pub from_version: i64,
    pub to_version: i64,
    pub latest_version: i64,
    pub applied: bool,
}

pub fn run_migrate_command(data_dir: &Path, json_output: bool) -> Result<String, AppError> {
    let from_version = open_readonly_pool(data_dir)?.read(current_schema_version)?;
    let session = open_offline_write_session(data_dir)?;
    let to_version = session.pool.read(current_schema_version)?;
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    let outcome = CliMigrateOutcome {
        from_version,
        to_version,
        latest_version: LATEST_SCHEMA_VERSION,
        applied: to_version != from_version,
    };
    if json_output {
        return render_json(&outcome);
    }
    Ok(if outcome.applied {
        format!(
            "Đã nâng cấp schema cơ sở dữ liệu từ v{} lên v{}.\n",
            outcome.from_version, outcome.to_version
        )
    } else {
        format!(
            "Schema cơ sở dữ liệu đã ở phiên bản mới nhất (v{}).\n",
            outcome.to_version
        )
    })
}

pub async fn run_port_command(
    data_dir: &Path,
    port: u16,
    json_output: bool,
) -> Result<String, AppError> {
    let outcome = run_set_port_command_detailed(data_dir, port).await?;
    if json_output {
        return render_json(&outcome);
    }
    let mut out = format!("Đã cập nhật server_port = {}\n", outcome.port);
    if outcome.service_restarted {
        out.push_str("Đã đồng bộ swatch.service và khởi động lại dịch vụ.\n");
    } else if outcome.service_synced {
        out.push_str("Đã đồng bộ swatch.service (chạy `sudo sw service restart` khi sẵn sàng).\n");
    }
    Ok(out)
}
