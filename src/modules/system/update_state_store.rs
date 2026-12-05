use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cli::install_manifest::map_system_path;
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::{format_iso8601_utc, unix_now_ms};

use super::update_manifest::CURRENT_VERSION;

pub const STAGED_DIR_NAME: &str = "staged";
pub const STAGED_PART_FILENAME: &str = "swatch.staged.part";
pub const STAGED_BINARY_FILENAME: &str = "swatch.staged";
pub const APPLY_TRIGGER_FILENAME: &str = "apply-trigger.json";
pub const UPDATE_STATUS_FILENAME: &str = "update-status.json";
pub const UPDATE_LOG_FILENAME: &str = "update.log";
const SYSTEM_LOG_DIR: &str = "/var/log/swatch";
const MAX_UPDATE_LOG_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UpdaterMachineState {
    #[default]
    Idle,
    Checking,
    Downloading,
    Verifying,
    SelfTesting,
    StagedPendingGate,
    TriggeredRootApply,
    PostVerifying,
    Succeeded,
    MajorAvailableManualOnly,
    Rejected,
    Failed,
    RolledBack,
}

impl UpdaterMachineState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Checking => "Checking",
            Self::Downloading => "Downloading",
            Self::Verifying => "Verifying",
            Self::SelfTesting => "SelfTesting",
            Self::StagedPendingGate => "StagedPendingGate",
            Self::TriggeredRootApply => "TriggeredRootApply",
            Self::PostVerifying => "PostVerifying",
            Self::Succeeded => "Succeeded",
            Self::MajorAvailableManualOnly => "MajorAvailableManualOnly",
            Self::Rejected => "Rejected",
            Self::Failed => "Failed",
            Self::RolledBack => "RolledBack",
        }
    }

    pub fn legacy_state_str(self, has_newer_notify: bool) -> &'static str {
        match self {
            Self::Idle | Self::Succeeded => {
                if has_newer_notify {
                    "awaiting_confirmation"
                } else {
                    "up_to_date"
                }
            }
            Self::Checking => "checking",
            Self::Downloading | Self::Verifying | Self::SelfTesting => "patch_downloading",
            Self::StagedPendingGate => "staged_pending_gate",
            Self::TriggeredRootApply | Self::PostVerifying => "applying",
            Self::MajorAvailableManualOnly => "awaiting_confirmation",
            Self::Rejected => "rejected",
            Self::Failed => "error",
            Self::RolledBack => "rolled_back",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApplyTriggerFile {
    pub target_version: String,
    pub arch: String,
    pub staged_binary_path: PathBuf,
    pub expected_sha256: String,
    pub sig_ed25519: String,
    pub requested_at_ms: i64,
    #[serde(default)]
    pub deferred_count: u32,
    #[serde(default)]
    pub first_deferred_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedUpdateStatus {
    pub status: UpdaterMachineState,
    pub current_version: String,
    #[serde(default)]
    pub target_version: Option<String>,
    #[serde(default)]
    pub update_type: Option<String>,
    #[serde(default)]
    pub has_db_migration: bool,
    #[serde(default)]
    pub changelog_vi: String,
    #[serde(default)]
    pub changelog_en: String,
    #[serde(default)]
    pub last_checked_at_ms: Option<i64>,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub deferred_count: u32,
    #[serde(default)]
    pub first_deferred_at_ms: Option<i64>,
    #[serde(default)]
    pub next_retry_at_ms: Option<i64>,
    #[serde(default)]
    pub previous_version: Option<String>,
    #[serde(default)]
    pub staged_arch: Option<String>,
    #[serde(default)]
    pub staged_sha256: Option<String>,
    #[serde(default)]
    pub staged_sig_ed25519: Option<String>,
}

impl Default for PersistedUpdateStatus {
    fn default() -> Self {
        Self {
            status: UpdaterMachineState::Idle,
            current_version: CURRENT_VERSION.to_string(),
            target_version: None,
            update_type: None,
            has_db_migration: false,
            changelog_vi: String::new(),
            changelog_en: String::new(),
            last_checked_at_ms: None,
            updated_at_ms: unix_now_ms(),
            last_error: None,
            deferred_count: 0,
            first_deferred_at_ms: None,
            next_retry_at_ms: None,
            previous_version: None,
            staged_arch: None,
            staged_sha256: None,
            staged_sig_ed25519: None,
        }
    }
}

pub fn staged_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(STAGED_DIR_NAME)
}

pub fn staged_part_path(data_dir: &Path) -> PathBuf {
    staged_dir(data_dir).join(STAGED_PART_FILENAME)
}

pub fn staged_binary_path(data_dir: &Path) -> PathBuf {
    staged_dir(data_dir).join(STAGED_BINARY_FILENAME)
}

pub fn apply_trigger_path(data_dir: &Path) -> PathBuf {
    staged_dir(data_dir).join(APPLY_TRIGGER_FILENAME)
}

pub fn update_status_path(data_dir: &Path) -> PathBuf {
    staged_dir(data_dir).join(UPDATE_STATUS_FILENAME)
}

pub fn data_update_log_path(data_dir: &Path) -> PathBuf {
    data_dir.join(UPDATE_LOG_FILENAME)
}

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T, mode: u32) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_vec_pretty(value)
        .map_err(|e| AppError::Internal(format!("Không tuần tự hóa được JSON: {e}")))?;
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "state".to_string()),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut file: File = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&tmp_path)?;
    file.write_all(&body)?;
    file.sync_all()?;
    drop(file);
    let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode));
    fs::rename(&tmp_path, path)?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    Ok(())
}

pub fn read_update_status_file(data_dir: &Path) -> Option<PersistedUpdateStatus> {
    let raw = fs::read_to_string(update_status_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_update_status_file(
    data_dir: &Path,
    status: &PersistedUpdateStatus,
) -> Result<(), AppError> {
    write_json_atomic(&update_status_path(data_dir), status, 0o644)
}

pub fn write_apply_trigger(
    data_dir: &Path,
    trigger: &ApplyTriggerFile,
) -> Result<PathBuf, AppError> {
    let path = apply_trigger_path(data_dir);
    write_json_atomic(&path, trigger, 0o640)?;
    Ok(path)
}

pub fn read_apply_trigger(data_dir: &Path) -> Result<Option<ApplyTriggerFile>, AppError> {
    let path = apply_trigger_path(data_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(AppError::Internal(format!(
                "Không đọc được {}: {e}",
                path.display()
            )));
        }
    };
    let parsed: ApplyTriggerFile = serde_json::from_str(&raw).map_err(|e| {
        AppError::BadRequest(format!(
            "Tệp kích hoạt cập nhật {} không hợp lệ: {e}",
            path.display()
        ))
    })?;
    Ok(Some(parsed))
}

pub fn remove_apply_trigger(data_dir: &Path) {
    let _ = fs::remove_file(apply_trigger_path(data_dir));
}

fn append_rotated_line(path: &Path, line: &str) {
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= MAX_UPDATE_LOG_BYTES
    {
        let rotated = path.with_file_name(format!("{UPDATE_LOG_FILENAME}.1"));
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(path, rotated);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

pub fn append_update_log(data_dir: &Path, level: &str, message: &str) {
    let ts = format_iso8601_utc(unix_now_ms() / 1_000);
    let sanitized = message.replace(['\r', '\n'], " ");
    let line = format!("{ts} [{level}] {sanitized}");
    append_rotated_line(&data_update_log_path(data_dir), &line);
    let sys_log_dir = map_system_path(SYSTEM_LOG_DIR);
    if sys_log_dir.is_dir() {
        let sys_log = sys_log_dir.join(UPDATE_LOG_FILENAME);
        if sys_log != data_update_log_path(data_dir) {
            append_rotated_line(&sys_log, &line);
        }
    }
}
