use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rusqlite::params;
use serde::Serialize;

use crate::app_state::AppState;
use crate::config::app_config::get_setting;
use crate::config::config_backup_service::{ConfigBackupEnvelope, export_config_backup};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::sha256_hex;
use crate::utils::time_formatter::unix_now_ms;

pub const AUTO_BACKUP_DIR_NAME: &str = "backups";
pub const AUTO_BACKUP_PREFIX: &str = "auto-config-";
pub const AUTO_BACKUP_SUFFIX: &str = ".json";
pub const MAX_AUTO_BACKUPS: usize = 7;
pub const MIRROR_BACKUP_DIR_NAME: &str = ".swatch_backups";
pub const MIRROR_BACKUP_FILE_NAME: &str = "latest-config-backup.json";
pub const DAILY_AUTO_BACKUP_INTERVAL_MS: i64 = 86_400_000;
const VOLATILE_SETTING_KEYS: [&str; 5] = [
    "auto_backup_last_hash",
    "auto_backup_last_at_ms",
    "update_last_checked_at_ms",
    "update_last_error",
    "update_last_etag",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoBackupReason {
    PreUpdate,
    DailyIfChanged,
    Forced,
}

#[derive(Debug, Clone, Serialize)]
pub struct AutoBackupOutcome {
    pub created: bool,
    pub backup_path: Option<PathBuf>,
    pub config_hash: String,
    pub mirrored_paths: Vec<PathBuf>,
    pub pruned_count: usize,
}

fn stable_config_hash(envelope: &ConfigBackupEnvelope) -> Result<String, AppError> {
    let mut payload = envelope.payload.clone();
    payload
        .settings
        .retain(|item| !VOLATILE_SETTING_KEYS.contains(&item.key.as_str()));
    let bytes = serde_json::to_vec(&payload)
        .map_err(|e| AppError::Internal(format!("Lỗi băm cấu hình sao lưu tự động: {e}")))?;
    Ok(sha256_hex(&bytes))
}

fn write_private_atomic(path: &Path, body: &[u8]) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "backup".to_string()),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut file: File = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp_path)?;
    file.write_all(body)?;
    file.sync_all()?;
    drop(file);
    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp_path, path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

pub fn list_auto_config_backups(data_dir: &Path) -> Vec<PathBuf> {
    let dir = data_dir.join(AUTO_BACKUP_DIR_NAME);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| {
                        name.starts_with(AUTO_BACKUP_PREFIX) && name.ends_with(AUTO_BACKUP_SUFFIX)
                    })
        })
        .collect();
    files.sort();
    files
}

fn allocate_backup_path(backups_dir: &Path, now_ms: i64) -> PathBuf {
    let base_ts = now_ms.max(0) as u64;
    for seq in 0u64..1_000 {
        let candidate = if seq == 0 {
            backups_dir.join(format!(
                "{AUTO_BACKUP_PREFIX}{base_ts:013}{AUTO_BACKUP_SUFFIX}"
            ))
        } else {
            backups_dir.join(format!(
                "{AUTO_BACKUP_PREFIX}{base_ts:013}-{seq:03}{AUTO_BACKUP_SUFFIX}"
            ))
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    backups_dir.join(format!(
        "{AUTO_BACKUP_PREFIX}{base_ts:013}-{}{AUTO_BACKUP_SUFFIX}",
        std::process::id()
    ))
}

fn prune_old_backups(data_dir: &Path) -> usize {
    let files = list_auto_config_backups(data_dir);
    if files.len() <= MAX_AUTO_BACKUPS {
        return 0;
    }
    let remove_count = files.len() - MAX_AUTO_BACKUPS;
    let mut removed = 0usize;
    for old in files.into_iter().take(remove_count) {
        if fs::remove_file(&old).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn mirror_backup_to_volumes(state: &AppState, body: &[u8]) -> Vec<PathBuf> {
    let mount_paths: Vec<String> = state
        .pool
        .read(|conn| {
            let mut stmt =
                conn.prepare("SELECT mount_path FROM storage_volumes ORDER BY id ASC")?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap_or_default();

    let data_canon = fs::canonicalize(&state.data_dir).unwrap_or_else(|_| state.data_dir.clone());
    let mut mirrored = Vec::new();
    for raw in mount_paths {
        let mount = Path::new(&raw);
        if !mount.is_dir() {
            continue;
        }
        let mount_canon = fs::canonicalize(mount).unwrap_or_else(|_| mount.to_path_buf());
        if mount_canon.starts_with(&data_canon) {
            continue;
        }
        let target = mount
            .join(MIRROR_BACKUP_DIR_NAME)
            .join(MIRROR_BACKUP_FILE_NAME);
        if write_private_atomic(&target, body).is_ok() {
            mirrored.push(target);
        }
    }
    mirrored
}

pub fn should_run_daily_auto_backup(state: &AppState, now_ms: i64) -> bool {
    let last_at = state
        .pool
        .read(|conn| get_setting(conn, "auto_backup_last_at_ms"))
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0);
    last_at <= 0 || now_ms.saturating_sub(last_at) >= DAILY_AUTO_BACKUP_INTERVAL_MS
}

pub async fn run_auto_config_backup(
    state: &AppState,
    reason: AutoBackupReason,
) -> Result<AutoBackupOutcome, AppError> {
    let envelope = export_config_backup(state)?;
    let config_hash = stable_config_hash(&envelope)?;
    let (last_hash, existing_count) = {
        let prev = state
            .pool
            .read(|conn| get_setting(conn, "auto_backup_last_hash"))?
            .unwrap_or_default();
        let count = list_auto_config_backups(&state.data_dir).len();
        (prev, count)
    };

    if reason == AutoBackupReason::DailyIfChanged
        && existing_count > 0
        && !last_hash.is_empty()
        && last_hash == config_hash
    {
        let checked_at_ms = unix_now_ms();
        state
            .writer
            .exec_immediate(move |conn| {
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) VALUES('auto_backup_last_at_ms', ?1, 'int', ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, value_type = excluded.value_type, updated_at = excluded.updated_at",
                    params![checked_at_ms.to_string(), checked_at_ms],
                )?;
                Ok(())
            })
            .await?;
        return Ok(AutoBackupOutcome {
            created: false,
            backup_path: None,
            config_hash,
            mirrored_paths: Vec::new(),
            pruned_count: 0,
        });
    }

    let now_ms = unix_now_ms();
    let body = serde_json::to_vec_pretty(&envelope)
        .map_err(|e| AppError::Internal(format!("Lỗi tuần tự hóa bản sao lưu tự động: {e}")))?;
    let backups_dir = state.data_dir.join(AUTO_BACKUP_DIR_NAME);
    fs::create_dir_all(&backups_dir)?;
    let backup_path = allocate_backup_path(&backups_dir, now_ms);
    write_private_atomic(&backup_path, &body)?;
    let pruned_count = prune_old_backups(&state.data_dir);
    let mirrored_paths = mirror_backup_to_volumes(state, &body);

    let hash_c = config_hash.clone();
    state
        .writer
        .exec_immediate(move |conn| {
            let upsert = |k: &str, v: &str, vt: &str| -> Result<(), AppError> {
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, value_type = excluded.value_type, updated_at = excluded.updated_at",
                    params![k, v, vt, now_ms],
                )?;
                Ok(())
            };
            upsert("auto_backup_last_hash", &hash_c, "string")?;
            upsert("auto_backup_last_at_ms", &now_ms.to_string(), "int")?;
            Ok(())
        })
        .await?;

    Ok(AutoBackupOutcome {
        created: true,
        backup_path: Some(backup_path),
        config_hash,
        mirrored_paths,
        pruned_count,
    })
}
