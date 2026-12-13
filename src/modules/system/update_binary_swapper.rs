use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use http::Method;
use serde::Serialize;

use crate::cli::cli_readonly_db::open_readonly_pool_optional;
use crate::cli::cli_runtime_listener::{
    format_local_probe_url_base, read_runtime_listener, resolve_effective_listener,
};
use crate::cli::install_manifest::{InstallManifest, map_system_path, resolve_lifecycle_root};
use crate::cli::lifecycle_systemctl::SystemctlControl;
use crate::cli::single_instance_guard::acquire_lifecycle_lock;
use crate::config::app_config::get_setting;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::sha256_file_hex;
use crate::utils::ed25519_verifier::{
    ALLOW_TEST_KEYS_ENV, canonical_release_payload, verify_ed25519_any_trusted,
};
use crate::utils::http_client::{MAX_RESPONSE_BODY_BYTES, send_http_request_raw};
use crate::utils::http_stream_download::{MAX_DOWNLOAD_BYTES, MIN_DOWNLOAD_BYTES};
use crate::utils::time_formatter::unix_now_ms;

use super::update_apply_gate::ensure_staged_inside_dir;
use super::update_manifest::{
    CURRENT_VERSION, UPDATE_PENDING_MARKER, current_arch_key, is_valid_hex, parse_semver3,
};
use super::update_state_store::{
    ApplyTriggerFile, PersistedUpdateStatus, UpdaterMachineState, append_update_log,
    read_apply_trigger, read_update_status_file, remove_apply_trigger, write_update_status_file,
};

pub const DEFAULT_POST_VERIFY_TIMEOUT_SECS: u64 = 40;
pub const DEFAULT_TOTAL_APPLY_BUDGET_SECS: u64 = 60;
pub const SELF_TEST_TIMEOUT_SECS: u64 = 5;
pub const SANDBOX_RESTART_CMD_ENV: &str = "SWATCH_UPDATE_SANDBOX_RESTART_CMD";
pub const SANDBOX_HEALTH_URL_ENV: &str = "SWATCH_UPDATE_HEALTH_URL";
pub const SANDBOX_VERIFY_TIMEOUT_ENV: &str = "SWATCH_UPDATE_VERIFY_TIMEOUT_SECS";
const DEFAULT_POLL_INTERVAL_MS: u64 = 250;
const SYSTEM_BINARY_LOGICAL: &str = "/usr/local/bin/swatch";
const SYSTEM_PREV_BINARY_LOGICAL: &str = "/usr/local/bin/swatch.prev";

#[derive(Debug, Clone)]
pub struct ApplyStagedConfig {
    pub data_dir: PathBuf,
    pub target_binary: PathBuf,
    pub prev_binary: PathBuf,
    pub health_url: String,
    pub post_verify_timeout: Duration,
    pub total_budget: Duration,
    pub poll_interval: Duration,
    pub sandbox_mode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartAction {
    Apply,
    Rollback,
    ManualRollback,
}

impl RestartAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Rollback => "rollback",
            Self::ManualRollback => "manual_rollback",
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub enum ApplyStagedOutcome {
    NoTrigger,
    Succeeded {
        target_version: String,
        elapsed_ms: u64,
    },
    RolledBack {
        target_version: String,
        reason: String,
        recovered: bool,
        elapsed_ms: u64,
    },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RollbackOutcome {
    pub restored_version: String,
    pub healthy: bool,
    pub elapsed_ms: u64,
}

fn test_overrides_allowed() -> bool {
    cfg!(test)
        || resolve_lifecycle_root().is_some()
        || std::env::var(ALLOW_TEST_KEYS_ENV).is_ok_and(|v| v == "1")
}

fn resolve_listen_port(data_dir: &Path, manifest: Option<&InstallManifest>) -> u16 {
    if let Some(m) = manifest
        && m.server_port >= 1024
    {
        return m.server_port;
    }
    if let Ok(Some(pool)) = open_readonly_pool_optional(data_dir)
        && let Ok(Some(raw)) = pool.read(|conn| get_setting(conn, "server_port"))
        && let Ok(port) = raw.trim().parse::<u16>()
        && port >= 1024
    {
        return port;
    }
    8080
}

fn resolve_post_update_health_url(data_dir: &Path, fallback_port: u16) -> String {
    let (host, port) = if let Some(rt) = read_runtime_listener(data_dir)
        && rt.port >= 1024
    {
        (rt.host, rt.port)
    } else {
        let eff = resolve_effective_listener(data_dir, Some(fallback_port));
        (eff.host, eff.port)
    };
    format!("{}/api/v1/health", format_local_probe_url_base(&host, port))
}

impl ApplyStagedConfig {
    pub fn from_data_dir(data_dir: &Path) -> Self {
        let manifest = InstallManifest::load_or_none(data_dir).ok().flatten();
        let target_binary = manifest
            .as_ref()
            .map(|m| m.paths.binary_path.clone())
            .unwrap_or_else(|| map_system_path(SYSTEM_BINARY_LOGICAL));
        let prev_binary = manifest
            .as_ref()
            .map(|m| m.paths.prev_binary_path.clone())
            .unwrap_or_else(|| map_system_path(SYSTEM_PREV_BINARY_LOGICAL));
        let port = resolve_listen_port(data_dir, manifest.as_ref());
        let sandbox_mode = resolve_lifecycle_root().is_some();

        let default_health_url = resolve_post_update_health_url(data_dir, port);
        let health_url = if test_overrides_allowed() {
            std::env::var(SANDBOX_HEALTH_URL_ENV)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or(default_health_url)
        } else {
            default_health_url
        };

        let verify_secs = if test_overrides_allowed() {
            std::env::var(SANDBOX_VERIFY_TIMEOUT_ENV)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|v| v.clamp(1, DEFAULT_POST_VERIFY_TIMEOUT_SECS))
                .unwrap_or(DEFAULT_POST_VERIFY_TIMEOUT_SECS)
        } else {
            DEFAULT_POST_VERIFY_TIMEOUT_SECS
        };

        Self {
            data_dir: data_dir.to_path_buf(),
            target_binary,
            prev_binary,
            health_url,
            post_verify_timeout: Duration::from_secs(verify_secs),
            total_budget: Duration::from_secs(DEFAULT_TOTAL_APPLY_BUDGET_SECS),
            poll_interval: Duration::from_millis(DEFAULT_POLL_INTERVAL_MS),
            sandbox_mode,
        }
    }
}

pub fn map_update_permission_error(target_exe: &Path, detail: &str) -> AppError {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        AppError::Forbidden(format!(
            "Không có quyền ghi đè {}. Hãy chạy bằng quyền root qua swatch-apply.service hoặc `sudo sw update apply`.",
            target_exe.display()
        ))
    } else {
        AppError::Forbidden(format!(
            "Không có quyền ghi đè {}. Hãy chạy bằng quyền root qua swatch-apply.service hoặc `sudo sw update apply`. ({trimmed})",
            target_exe.display()
        ))
    }
}

fn map_swap_io_error(target_exe: &Path, err: std::io::Error, ctx: &str) -> AppError {
    if matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    ) {
        map_update_permission_error(target_exe, &err.to_string())
    } else {
        AppError::Internal(format!("{ctx}: {err}"))
    }
}

pub async fn run_staged_binary_self_test(binary: &Path) -> Result<String, AppError> {
    let bin_str = binary.to_string_lossy().into_owned();
    let ld_val = std::env::var("LD_LIBRARY_PATH").ok();
    let mut env_pairs: Vec<(&str, &str)> = vec![("PATH", "/usr/local/bin:/usr/bin:/bin")];
    if let Some(ref ld) = ld_val {
        env_pairs.push(("LD_LIBRARY_PATH", ld.as_str()));
    }
    let output = crate::utils::command_runner::run_command_with_env(
        &bin_str,
        &["version", "--json"],
        true,
        &env_pairs,
        Duration::from_secs(SELF_TEST_TIMEOUT_SECS),
    )
    .await
    .map_err(|e| {
        AppError::BadGateway(format!(
            "Tệp thực thi {} lỗi tự kiểm tra: {e}",
            binary.display()
        ))
    })?;

    if output.exit_code != Some(0) {
        return Err(AppError::BadGateway(format!(
            "Self-test thất bại (mã thoát {:?}): {}",
            output.exit_code,
            output.stderr.trim()
        )));
    }
    let parsed: serde_json::Value = serde_json::from_str(&output.stdout).map_err(|e| {
        AppError::BadGateway(format!(
            "Self-test `version --json` trả JSON không hợp lệ: {e}"
        ))
    })?;
    let ver = parsed["product_version"]
        .as_str()
        .or_else(|| parsed["version"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AppError::BadGateway("Self-test `version --json` thiếu trường product_version".into())
        })?;
    Ok(ver.trim_start_matches(['v', 'V']).to_string())
}

fn copy_synced_executable(src: &Path, dest: &Path) -> Result<(), AppError> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| map_swap_io_error(dest, e, "Không tạo được thư mục chứa binary"))?;
    }
    let _ = fs::remove_file(dest);
    let mut reader = fs::File::open(src)
        .map_err(|e| map_swap_io_error(src, e, "Không mở được tệp binary nguồn"))?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o755).custom_flags(libc::O_NOFOLLOW);
    }
    let mut writer = opts
        .open(dest)
        .map_err(|e| map_swap_io_error(dest, e, "Không tạo được tệp binary tạm"))?;
    std::io::copy(&mut reader, &mut writer)
        .map_err(|e| map_swap_io_error(dest, e, "Không sao chép được tệp binary"))?;
    writer
        .sync_all()
        .map_err(|e| map_swap_io_error(dest, e, "Không đồng bộ được tệp binary xuống đĩa"))?;
    drop(writer);
    fs::set_permissions(dest, fs::Permissions::from_mode(0o755))
        .map_err(|e| map_swap_io_error(dest, e, "Không đặt được quyền 0755 cho binary"))?;
    Ok(())
}

fn atomic_swap_in(staged: &Path, target: &Path, prev: &Path) -> Result<(), AppError> {
    let parent = target
        .parent()
        .ok_or_else(|| AppError::Internal("Đường dẫn binary không có thư mục cha".into()))?;
    let fname = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "swatch".to_string());
    let temp_new = parent.join(format!(".{fname}.new.{}", std::process::id()));
    copy_synced_executable(staged, &temp_new)?;

    if target.exists() {
        let _ = fs::remove_file(prev);
        if let Err(err) = fs::rename(target, prev) {
            let _ = fs::remove_file(&temp_new);
            return Err(map_swap_io_error(
                target,
                err,
                "Không sao lưu được binary hiện tại sang .prev",
            ));
        }
    }

    if let Err(err) = fs::rename(&temp_new, target) {
        if prev.exists() {
            let _ = fs::rename(prev, target);
        }
        let _ = fs::remove_file(&temp_new);
        return Err(map_swap_io_error(
            target,
            err,
            "Không hoán đổi nguyên tử được binary mới",
        ));
    }
    Ok(())
}

fn atomic_restore_prev(prev: &Path, target: &Path) -> Result<(), AppError> {
    if !prev.is_file() {
        return Err(AppError::NotFound(format!(
            "Không tìm thấy bản thực thi trước đó tại {}",
            prev.display()
        )));
    }
    let parent = target
        .parent()
        .ok_or_else(|| AppError::Internal("Đường dẫn binary không có thư mục cha".into()))?;
    let fname = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "swatch".to_string());
    let temp_restore = parent.join(format!(".{fname}.restore.{}", std::process::id()));
    copy_synced_executable(prev, &temp_restore)?;
    fs::rename(&temp_restore, target)
        .map_err(|e| map_swap_io_error(target, e, "Không khôi phục được bản .prev"))?;
    Ok(())
}

async fn default_restart_service(
    cfg: &ApplyStagedConfig,
    action: RestartAction,
) -> Result<(), String> {
    if test_overrides_allowed()
        && let Ok(cmd_str) = std::env::var(SANDBOX_RESTART_CMD_ENV)
        && !cmd_str.trim().is_empty()
    {
        let target_str = cfg.target_binary.to_string_lossy().into_owned();
        let res = crate::utils::command_runner::run_command_with_env(
            cmd_str.trim(),
            &[action.as_str(), &target_str],
            false,
            &[("SWATCH_APPLIED_BINARY", &target_str)],
            Duration::from_secs(15),
        )
        .await
        .map_err(|e| format!("Lỗi chạy hook restart sandbox: {e}"))?;
        return if res.exit_code == Some(0) {
            Ok(())
        } else {
            Err(format!(
                "Hook restart sandbox thất bại (mã {:?})",
                res.exit_code
            ))
        };
    }
    if cfg.sandbox_mode {
        return Ok(());
    }
    let ctl = SystemctlControl::new(false);
    if ctl.restart(&["swatch"]) {
        Ok(())
    } else {
        Err("systemctl restart swatch thất bại".to_string())
    }
}

fn service_is_active(cfg: &ApplyStagedConfig) -> bool {
    if cfg.sandbox_mode || test_overrides_allowed() {
        return true;
    }
    SystemctlControl::new(false).is_active("swatch")
}

async fn probe_health_once(health_url: &str, expected_version: Option<&str>) -> Result<(), String> {
    let resp = send_http_request_raw(
        Method::GET,
        health_url,
        &[],
        Vec::new(),
        Duration::from_secs(2),
        MAX_RESPONSE_BODY_BYTES,
    )
    .await
    .map_err(|e| e.to_string())?;
    if !resp.status.is_success() {
        return Err(format!("GET /api/v1/health trả HTTP {}", resp.status));
    }
    let parsed: serde_json::Value = serde_json::from_slice(&resp.body)
        .map_err(|e| format!("JSON /api/v1/health không hợp lệ: {e}"))?;
    let status = parsed["status"].as_str().unwrap_or_default();
    if status != "ok" {
        return Err(format!("Trạng thái /api/v1/health không khỏe: {status}"));
    }
    if let Some(expected) = expected_version {
        let reported = parsed["version"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .trim_start_matches(['v', 'V']);
        let norm_expected = expected.trim().trim_start_matches(['v', 'V']);
        if reported != norm_expected {
            return Err(format!(
                "Phiên bản sau khởi động lại không khớp ({reported} != {norm_expected})"
            ));
        }
    }
    Ok(())
}

async fn wait_for_healthy(
    cfg: &ApplyStagedConfig,
    expected_version: Option<&str>,
    deadline: Instant,
) -> Result<(), String> {
    loop {
        let err = if service_is_active(cfg) {
            match probe_health_once(&cfg.health_url, expected_version).await {
                Ok(()) => return Ok(()),
                Err(e) => e,
            }
        } else {
            "Dịch vụ swatch.service chưa đạt trạng thái active".to_string()
        };
        let now = Instant::now();
        if now >= deadline {
            return Err(err);
        }
        let remaining = deadline.saturating_duration_since(now);
        tokio::time::sleep(cfg.poll_interval.min(remaining)).await;
    }
}

fn save_status(
    data_dir: &Path,
    status: UpdaterMachineState,
    target_version: Option<String>,
    last_error: Option<String>,
) {
    let mut persisted = read_update_status_file(data_dir).unwrap_or_default();
    persisted.status = status;
    persisted.updated_at_ms = unix_now_ms();
    if target_version.is_some() {
        persisted.target_version = target_version;
    }
    persisted.last_error = last_error;
    persisted.next_retry_at_ms = None;
    let _ = write_update_status_file(data_dir, &persisted);
}

fn verify_trigger_and_binary(
    data_dir: &Path,
    trigger: &ApplyTriggerFile,
) -> Result<(PathBuf, bool), AppError> {
    let staged_path =
        ensure_staged_inside_dir(data_dir, &trigger.staged_binary_path).map_err(|e| (e, false));
    let staged_path = match staged_path {
        Ok(p) => p,
        Err((e, _)) => return Err(e),
    };
    let res = verify_staged_file_contents(&staged_path, trigger);
    match res {
        Ok(()) => Ok((staged_path, true)),
        Err(err) => {
            let _ = fs::remove_file(&staged_path);
            Err(err)
        }
    }
}

fn verify_staged_file_contents(
    staged_path: &Path,
    trigger: &ApplyTriggerFile,
) -> Result<(), AppError> {
    let cur_sem = parse_semver3(CURRENT_VERSION).ok_or_else(|| {
        AppError::Internal(format!(
            "Phiên bản hiện tại không hợp lệ: {CURRENT_VERSION}"
        ))
    })?;
    let target_sem = parse_semver3(&trigger.target_version).ok_or_else(|| {
        AppError::BadGateway(format!(
            "Từ chối áp dụng: phiên bản mục tiêu '{}' không hợp lệ",
            trigger.target_version
        ))
    })?;
    if target_sem <= cur_sem {
        return Err(AppError::BadGateway(format!(
            "Từ chối áp dụng: chống hạ cấp phiên bản (target v{} <= current v{CURRENT_VERSION})",
            trigger.target_version
        )));
    }
    if trigger.arch.trim() != current_arch_key() {
        return Err(AppError::BadGateway(format!(
            "Từ chối áp dụng: kiến trúc '{}' không khớp hệ thống '{}'",
            trigger.arch,
            current_arch_key()
        )));
    }

    let size = fs::metadata(staged_path)?.len();
    if !(MIN_DOWNLOAD_BYTES..=MAX_DOWNLOAD_BYTES).contains(&size) {
        return Err(AppError::BadGateway(format!(
            "Từ chối áp dụng: kích thước binary staged ({size} B) nằm ngoài 1 MiB..=128 MiB"
        )));
    }
    let expected_sha = trigger.expected_sha256.trim().to_ascii_lowercase();
    if !is_valid_hex(&expected_sha, 64) {
        return Err(AppError::BadGateway(
            "Từ chối áp dụng: expected_sha256 trong apply-trigger.json không hợp lệ".into(),
        ));
    }
    let actual_sha = sha256_file_hex(staged_path)?.to_ascii_lowercase();
    if actual_sha != expected_sha {
        return Err(AppError::BadGateway(format!(
            "Từ chối áp dụng: SHA-256 trên đĩa không khớp ({actual_sha} != {expected_sha})"
        )));
    }
    let payload = canonical_release_payload(&trigger.target_version, &trigger.arch, &actual_sha);
    if !verify_ed25519_any_trusted(payload.as_bytes(), &trigger.sig_ed25519) {
        return Err(AppError::BadGateway(
            "Từ chối áp dụng: xác thực độc lập chữ ký ed25519 thất bại tại đặc quyền root".into(),
        ));
    }
    Ok(())
}

pub async fn apply_staged_update_with_hook<F, Fut>(
    cfg: &ApplyStagedConfig,
    mut restart_hook: F,
) -> Result<ApplyStagedOutcome, AppError>
where
    F: FnMut(RestartAction, &Path) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let _lock = acquire_lifecycle_lock(&cfg.data_dir).map_err(|e| AppError::LockBusy(e.message))?;
    let started = Instant::now();
    let total_deadline = started + cfg.total_budget;

    let trigger_res = read_apply_trigger(&cfg.data_dir);
    remove_apply_trigger(&cfg.data_dir);
    let Some(trigger) = trigger_res? else {
        return Ok(ApplyStagedOutcome::NoTrigger);
    };

    append_update_log(
        &cfg.data_dir,
        "INFO",
        &format!(
            "apply-staged bắt đầu cho v{} ({})",
            trigger.target_version, trigger.arch
        ),
    );

    let (staged_path, _) = match verify_trigger_and_binary(&cfg.data_dir, &trigger) {
        Ok(p) => p,
        Err(err) => {
            let msg = err.to_string();
            append_update_log(&cfg.data_dir, "SECURITY", &msg);
            save_status(
                &cfg.data_dir,
                UpdaterMachineState::Rejected,
                Some(trigger.target_version),
                Some(msg),
            );
            return Err(err);
        }
    };

    match run_staged_binary_self_test(&staged_path).await {
        Ok(reported_ver) => {
            let norm_reported = reported_ver.trim().trim_start_matches(['v', 'V']);
            let norm_expected = trigger.target_version.trim().trim_start_matches(['v', 'V']);
            if norm_reported != norm_expected {
                let _ = fs::remove_file(&staged_path);
                let err = AppError::BadGateway(format!(
                    "Self-test tại root apply-staged sai phiên bản ({norm_reported} != {norm_expected})"
                ));
                let msg = err.to_string();
                append_update_log(&cfg.data_dir, "SECURITY", &msg);
                save_status(
                    &cfg.data_dir,
                    UpdaterMachineState::Rejected,
                    Some(trigger.target_version),
                    Some(msg),
                );
                return Err(err);
            }
        }
        Err(err) => {
            let _ = fs::remove_file(&staged_path);
            let msg = format!("Self-test tại root apply-staged thất bại: {err}");
            append_update_log(&cfg.data_dir, "ERROR", &msg);
            save_status(
                &cfg.data_dir,
                UpdaterMachineState::Failed,
                Some(trigger.target_version),
                Some(msg),
            );
            return Err(err);
        }
    }

    save_status(
        &cfg.data_dir,
        UpdaterMachineState::PostVerifying,
        Some(trigger.target_version.clone()),
        None,
    );

    if let Err(err) = atomic_swap_in(&staged_path, &cfg.target_binary, &cfg.prev_binary) {
        let msg = err.to_string();
        append_update_log(&cfg.data_dir, "ERROR", &msg);
        save_status(
            &cfg.data_dir,
            UpdaterMachineState::Failed,
            Some(trigger.target_version),
            Some(msg),
        );
        return Err(err);
    }
    let _ = fs::remove_file(&staged_path);

    let rollback_reserve = (cfg.total_budget / 4).min(Duration::from_secs(15));
    let verify_cap = total_deadline
        .checked_sub(rollback_reserve)
        .unwrap_or(total_deadline);
    let post_verify_res = match restart_hook(RestartAction::Apply, &cfg.target_binary).await {
        Ok(()) => {
            let verify_deadline = (Instant::now() + cfg.post_verify_timeout).min(verify_cap);
            wait_for_healthy(cfg, Some(&trigger.target_version), verify_deadline).await
        }
        Err(err) => Err(err),
    };

    if post_verify_res.is_ok() {
        if let Ok(Some(mut manifest)) = InstallManifest::load_or_none(&cfg.data_dir) {
            manifest.installed_version = trigger.target_version.clone();
            let _ = manifest.save_atomic();
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        save_status(
            &cfg.data_dir,
            UpdaterMachineState::Succeeded,
            Some(trigger.target_version.clone()),
            None,
        );
        append_update_log(
            &cfg.data_dir,
            "INFO",
            &format!(
                "Cập nhật lên v{} thành công và vượt qua POST-VERIFY ({elapsed_ms} ms)",
                trigger.target_version
            ),
        );
        return Ok(ApplyStagedOutcome::Succeeded {
            target_version: trigger.target_version,
            elapsed_ms,
        });
    }

    let failure_reason = post_verify_res.unwrap_err();
    append_update_log(
        &cfg.data_dir,
        "ERROR",
        &format!(
            "POST-VERIFY v{} thất bại ({failure_reason}); kích hoạt tự hoàn tác về .prev",
            trigger.target_version
        ),
    );

    let mut recovered = false;
    if let Err(restore_err) = atomic_restore_prev(&cfg.prev_binary, &cfg.target_binary) {
        append_update_log(
            &cfg.data_dir,
            "ERROR",
            &format!("Khôi phục .prev thất bại: {restore_err}"),
        );
    } else if let Err(restart_err) = restart_hook(RestartAction::Rollback, &cfg.target_binary).await
    {
        append_update_log(
            &cfg.data_dir,
            "ERROR",
            &format!("Khởi động lại sau rollback thất bại: {restart_err}"),
        );
    } else {
        recovered = wait_for_healthy(cfg, None, total_deadline).await.is_ok();
    }

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let err_summary = format!(
        "Tự động hoàn tác về bản trước sau lỗi hậu kiểm v{}: {failure_reason}",
        trigger.target_version
    );
    save_status(
        &cfg.data_dir,
        UpdaterMachineState::RolledBack,
        Some(trigger.target_version.clone()),
        Some(err_summary.clone()),
    );
    append_update_log(
        &cfg.data_dir,
        "WARN",
        &format!("{err_summary} (recovered={recovered}, elapsed={elapsed_ms} ms)"),
    );

    Ok(ApplyStagedOutcome::RolledBack {
        target_version: trigger.target_version,
        reason: err_summary,
        recovered,
        elapsed_ms,
    })
}

pub async fn apply_staged_update_default(data_dir: &Path) -> Result<ApplyStagedOutcome, AppError> {
    let cfg = ApplyStagedConfig::from_data_dir(data_dir);
    let cfg_clone = cfg.clone();
    apply_staged_update_with_hook(&cfg, move |action, _bin| {
        let c = cfg_clone.clone();
        async move { default_restart_service(&c, action).await }
    })
    .await
}

pub async fn rollback_to_previous_with_hook<F, Fut>(
    cfg: &ApplyStagedConfig,
    mut restart_hook: F,
) -> Result<RollbackOutcome, AppError>
where
    F: FnMut(RestartAction, &Path) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let _lock = acquire_lifecycle_lock(&cfg.data_dir).map_err(|e| AppError::LockBusy(e.message))?;
    let started = Instant::now();
    if !cfg.prev_binary.is_file() {
        return Err(AppError::NotFound(format!(
            "Không tìm thấy bản thực thi trước đó để hoàn tác: {}",
            cfg.prev_binary.display()
        )));
    }
    let restored_version = run_staged_binary_self_test(&cfg.prev_binary).await?;
    atomic_restore_prev(&cfg.prev_binary, &cfg.target_binary)?;

    if let Err(err) = restart_hook(RestartAction::ManualRollback, &cfg.target_binary).await {
        return Err(AppError::Internal(format!(
            "Đã khôi phục binary v{restored_version} nhưng khởi động lại dịch vụ thất bại: {err}"
        )));
    }
    let deadline = started + cfg.post_verify_timeout;
    let healthy = wait_for_healthy(cfg, None, deadline).await.is_ok();
    let elapsed_ms = started.elapsed().as_millis() as u64;

    if let Ok(Some(mut manifest)) = InstallManifest::load_or_none(&cfg.data_dir) {
        manifest.installed_version = restored_version.clone();
        let _ = manifest.save_atomic();
    }
    let mut persisted = read_update_status_file(&cfg.data_dir).unwrap_or(PersistedUpdateStatus {
        current_version: CURRENT_VERSION.to_string(),
        ..Default::default()
    });
    persisted.status = UpdaterMachineState::RolledBack;
    persisted.updated_at_ms = unix_now_ms();
    persisted.previous_version = Some(restored_version.clone());
    persisted.last_error = Some(format!(
        "Đã hoàn tác thủ công về phiên bản v{restored_version}"
    ));
    let _ = write_update_status_file(&cfg.data_dir, &persisted);
    append_update_log(
        &cfg.data_dir,
        "WARN",
        &format!(
            "Hoàn tác thủ công về v{restored_version} (healthy={healthy}, elapsed={elapsed_ms} ms)"
        ),
    );
    Ok(RollbackOutcome {
        restored_version,
        healthy,
        elapsed_ms,
    })
}

pub async fn rollback_to_previous_default(data_dir: &Path) -> Result<RollbackOutcome, AppError> {
    let cfg = ApplyStagedConfig::from_data_dir(data_dir);
    let cfg_clone = cfg.clone();
    rollback_to_previous_with_hook(&cfg, move |action, _bin| {
        let c = cfg_clone.clone();
        async move { default_restart_service(&c, action).await }
    })
    .await
}

pub fn wait_for_pid_exit(pid: u32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
        if !alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn complete_post_update_verification(data_dir: &Path, exe_path_override: Option<&Path>) {
    let marker = data_dir.join(UPDATE_PENDING_MARKER);
    if marker.exists() {
        let _ = fs::remove_file(&marker);
        tracing::info!("Verified updated SWatch instance startup; cleared {UPDATE_PENDING_MARKER}");
    }
    let resolved_exe = exe_path_override
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_exe().ok());
    if let Some(exe) = resolved_exe
        && let Some(parent) = exe.parent()
    {
        let fname = exe
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "swatch".to_string());
        for suffix in ["old", "new", "bak"] {
            let stale = parent.join(format!("{fname}.{suffix}"));
            if stale.exists() {
                let _ = fs::remove_file(stale);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::system::update_state_store::{staged_binary_path, write_apply_trigger};
    use crate::utils::crypto_helper::sha256_hex;
    use crate::utils::ed25519_verifier::{derive_public_key_hex, sign_ed25519_hex};
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[tokio::test]
    async fn apply_staged_rejects_downgrade_and_never_deletes_outside_staged() {
        let dir = TempDir::new().unwrap();
        let staged = staged_binary_path(dir.path());
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        let outside = dir.path().join("important_file");
        fs::write(&outside, b"keep-me").unwrap();

        // 1. Trigger pointing outside staged must fail WITHOUT deleting outside file
        let trigger_escape = ApplyTriggerFile {
            target_version: "9.9.9".to_string(),
            arch: current_arch_key().to_string(),
            staged_binary_path: outside.clone(),
            expected_sha256: "0".repeat(64),
            sig_ed25519: "0".repeat(128),
            requested_at_ms: 1000,
            deferred_count: 0,
            first_deferred_at_ms: None,
        };
        write_apply_trigger(dir.path(), &trigger_escape).unwrap();
        let cfg = ApplyStagedConfig {
            data_dir: dir.path().to_path_buf(),
            target_binary: dir.path().join("bin/swatch"),
            prev_binary: dir.path().join("bin/swatch.prev"),
            health_url: "http://127.0.0.1:1/health".to_string(),
            post_verify_timeout: Duration::from_secs(1),
            total_budget: Duration::from_secs(5),
            poll_interval: Duration::from_millis(20),
            sandbox_mode: true,
        };
        let err = apply_staged_update_with_hook(&cfg, |_, _| async { Ok(()) })
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Forbidden(_)));
        assert_eq!(fs::read(&outside).unwrap(), b"keep-me");

        // 2. Symlink inside staged must be rejected
        let link_in_staged = staged.parent().unwrap().join("swatch.link");
        symlink(&outside, &link_in_staged).unwrap();
        let mut trigger_sym = trigger_escape.clone();
        trigger_sym.staged_binary_path = link_in_staged;
        write_apply_trigger(dir.path(), &trigger_sym).unwrap();
        let err2 = apply_staged_update_with_hook(&cfg, |_, _| async { Ok(()) })
            .await
            .unwrap_err();
        assert!(matches!(err2, AppError::Forbidden(_)));
        assert_eq!(fs::read(&outside).unwrap(), b"keep-me");

        // 3. Downgrade / same-version signed binary must be rejected
        let seed = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        let pub_hex = derive_public_key_hex(seed).unwrap();
        unsafe {
            std::env::set_var("SWATCH_ALLOW_TEST_KEYS", "1");
            std::env::set_var("SWATCH_TEST_TRUSTED_PUBKEYS_HEX", pub_hex);
        }
        let payload_bytes = vec![0x7fu8; 1024 * 1024 + 8];
        fs::write(&staged, &payload_bytes).unwrap();
        let sha = sha256_hex(&payload_bytes);
        let sig = sign_ed25519_hex(
            seed,
            canonical_release_payload("0.9.0", current_arch_key(), &sha).as_bytes(),
        )
        .unwrap();
        write_apply_trigger(
            dir.path(),
            &ApplyTriggerFile {
                target_version: "0.9.0".to_string(),
                arch: current_arch_key().to_string(),
                staged_binary_path: staged.clone(),
                expected_sha256: sha,
                sig_ed25519: sig,
                requested_at_ms: 1000,
                deferred_count: 0,
                first_deferred_at_ms: None,
            },
        )
        .unwrap();
        let err3 = apply_staged_update_with_hook(&cfg, |_, _| async { Ok(()) })
            .await
            .unwrap_err();
        assert!(err3.to_string().contains("hạ cấp"));
    }

    #[test]
    fn post_update_health_url_derives_ipv4_ipv6_and_wildcard_from_runtime_listener() {
        use crate::cli::cli_runtime_listener::{RuntimeListener, write_runtime_listener_atomic};

        let dir = TempDir::new().unwrap();
        let write_host = |host: &str, port: u16| {
            write_runtime_listener_atomic(
                dir.path(),
                &RuntimeListener {
                    bind_addr: format!("{host}:{port}"),
                    host: host.to_string(),
                    port,
                    pid: std::process::id(),
                    updated_at_ms: 1000,
                },
            )
            .unwrap();
        };

        write_host("0.0.0.0", 8090);
        assert_eq!(
            resolve_post_update_health_url(dir.path(), 8080),
            "http://127.0.0.1:8090/api/v1/health"
        );

        write_host("::", 8091);
        assert_eq!(
            resolve_post_update_health_url(dir.path(), 8080),
            "http://[::1]:8091/api/v1/health"
        );

        write_host("fd00::5", 8092);
        assert_eq!(
            resolve_post_update_health_url(dir.path(), 8080),
            "http://[fd00::5]:8092/api/v1/health"
        );

        write_host("10.20.30.40", 8093);
        assert_eq!(
            resolve_post_update_health_url(dir.path(), 8080),
            "http://10.20.30.40:8093/api/v1/health"
        );
    }
}
