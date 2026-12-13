use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use http::{Method, StatusCode};
use rusqlite::params;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::app_state::AppState;
use crate::cli::install_manifest::{InstallManifest, map_system_path};
use crate::config::app_config::get_setting;
use crate::config::auto_config_backup::{AutoBackupReason, run_auto_config_backup};
use crate::events::system_event::SystemEvent;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::sha256_file_hex;
use crate::utils::ed25519_verifier::{canonical_release_payload, verify_ed25519_any_trusted};
use crate::utils::http_client::{MAX_RESPONSE_BODY_BYTES, send_http_request_raw};
use crate::utils::http_stream_download::{
    MAX_DOWNLOAD_BYTES, MIN_DOWNLOAD_BYTES, stream_http_to_file,
};
use crate::utils::time_formatter::unix_now_ms;

pub use super::update_apply_gate::{
    ActiveTaskGuard, ApplyGateVerdict, check_disk_headroom_for_update, detect_busy_reason,
    evaluate_apply_gate, has_sufficient_disk_space, is_major_upgrade,
};
pub use super::update_binary_swapper::{
    ApplyStagedConfig, ApplyStagedOutcome, RollbackOutcome, apply_staged_update_default,
    apply_staged_update_with_hook, complete_post_update_verification, map_update_permission_error,
    rollback_to_previous_default, rollback_to_previous_with_hook, run_staged_binary_self_test,
    wait_for_pid_exit,
};
pub use super::update_manifest::{
    ALLOWED_POLICIES, CURRENT_VERSION, DEFAULT_UPDATE_MANIFEST_URL, MANIFEST_SCHEMA_V2,
    PRE_UPDATE_DB_BACKUP, RELEASE_CHANNEL_STABLE, REQUIRED_ARCH_KEYS, SignedAsset,
    UPDATE_PENDING_MARKER, UpdateApplyOptions, UpdateAssetEntry, UpdateClassification,
    UpdateManifestDto, UpdateManifestV2, UpdatePolicySettings, UpdatePolicySettingsRequest,
    UpdateStatusDto, classify_version_bump, compute_sha256_hex, current_arch_key,
    current_release_asset_name, detect_runtime_environment, detect_runtime_environment_full,
    detect_runtime_environment_with, is_local_http_allowed, is_within_maintenance_window,
    normalize_update_policy, parse_semver3, parse_sha256sums_entry, read_update_policy_settings,
    release_binary_filename, resolve_manifest_url, validate_and_verify_manifest,
    validate_maintenance_window, validate_release_url,
};
pub use super::update_scheduler::{
    DEFAULT_CHECK_TIMES, DEFAULT_UPDATE_POLICY, DeferDecision, GATE_MAX_DEFER_MS,
    GATE_RETRY_INTERVAL_MS, MAX_CHECK_TIMES, MAX_JITTER_SECS, MIN_CHECK_TIMES,
    UpdateScheduleConfig, UpdateScheduler, detect_local_timezone_label, normalize_check_times_list,
    parse_check_times_input, read_last_checked_at_ms, read_schedule_config, sample_jitter_secs,
    save_schedule_config,
};
pub use super::update_state_store::{
    APPLY_TRIGGER_FILENAME, ApplyTriggerFile, PersistedUpdateStatus, STAGED_BINARY_FILENAME,
    STAGED_DIR_NAME, STAGED_PART_FILENAME, UPDATE_LOG_FILENAME, UPDATE_STATUS_FILENAME,
    UpdaterMachineState, append_update_log, apply_trigger_path, data_update_log_path,
    read_apply_trigger, read_update_status_file, remove_apply_trigger, staged_binary_path,
    staged_dir, staged_part_path, update_status_path, write_apply_trigger,
    write_update_status_file,
};

const BACKOFF_STEPS_SECS: [u64; 4] = [60, 300, 900, 3_600];
const MAX_BACKOFF_SECS: u64 = 86_400;
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);
const BINARY_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

pub fn compute_retry_backoff_secs(consecutive_failures: u32, retry_after_secs: Option<u64>) -> u64 {
    let idx = consecutive_failures
        .saturating_sub(1)
        .min((BACKOFF_STEPS_SECS.len() - 1) as u32) as usize;
    let base = BACKOFF_STEPS_SECS[idx];
    match retry_after_secs {
        Some(ra) => base.max(ra).min(MAX_BACKOFF_SECS),
        None => base,
    }
}

#[derive(Debug, Clone)]
pub struct UpdaterRuntimeState {
    pub machine_state: UpdaterMachineState,
    pub latest_version: Option<String>,
    pub update_type: Option<String>,
    pub require_confirm: bool,
    pub has_db_migration: bool,
    pub changelog_vi: String,
    pub changelog_en: String,
    pub last_checked_at: Option<i64>,
    pub updated_at_ms: i64,
    pub last_error: Option<String>,
    pub last_etag: Option<String>,
    pub cached_manifest: Option<UpdateManifestV2>,
    pub manifest_url_resolved: Option<String>,
    pub consecutive_failures: u32,
    pub next_retry_at_ms: Option<i64>,
    pub deferred_count: u32,
    pub first_deferred_at_ms: Option<i64>,
    pub staged_target_version: Option<String>,
    pub staged_sha256: Option<String>,
    pub staged_sig_ed25519: Option<String>,
    pub staged_arch: Option<String>,
}

impl Default for UpdaterRuntimeState {
    fn default() -> Self {
        Self {
            machine_state: UpdaterMachineState::Idle,
            latest_version: None,
            update_type: None,
            require_confirm: false,
            has_db_migration: false,
            changelog_vi: String::new(),
            changelog_en: String::new(),
            last_checked_at: None,
            updated_at_ms: 0,
            last_error: None,
            last_etag: None,
            cached_manifest: None,
            manifest_url_resolved: None,
            consecutive_failures: 0,
            next_retry_at_ms: None,
            deferred_count: 0,
            first_deferred_at_ms: None,
            staged_target_version: None,
            staged_sha256: None,
            staged_sig_ed25519: None,
            staged_arch: None,
        }
    }
}

impl UpdaterRuntimeState {
    pub fn load_from_disk(data_dir: &Path) -> Self {
        let Some(persisted) = read_update_status_file(data_dir) else {
            return Self::default();
        };
        if persisted.status == UpdaterMachineState::StagedPendingGate {
            let staged_path = staged_binary_path(data_dir);
            if let (Some(ver), Some(arch), Some(sha), Some(sig)) = (
                persisted.target_version.clone(),
                persisted.staged_arch.clone(),
                persisted.staged_sha256.clone(),
                persisted.staged_sig_ed25519.clone(),
            ) && parse_semver3(&ver)
                .zip(parse_semver3(CURRENT_VERSION))
                .is_some_and(|(target, current)| target > current)
                && staged_path.is_file()
                && sha256_file_hex(&staged_path)
                    .ok()
                    .is_some_and(|actual| actual.eq_ignore_ascii_case(&sha))
                && verify_ed25519_any_trusted(
                    canonical_release_payload(&ver, &arch, &sha).as_bytes(),
                    &sig,
                )
            {
                return Self {
                    machine_state: UpdaterMachineState::StagedPendingGate,
                    latest_version: Some(ver.clone()),
                    update_type: persisted.update_type,
                    require_confirm: false,
                    has_db_migration: persisted.has_db_migration,
                    changelog_vi: persisted.changelog_vi,
                    changelog_en: persisted.changelog_en,
                    last_checked_at: persisted.last_checked_at_ms,
                    updated_at_ms: persisted.updated_at_ms,
                    last_error: None,
                    deferred_count: persisted.deferred_count,
                    first_deferred_at_ms: persisted.first_deferred_at_ms,
                    next_retry_at_ms: persisted.next_retry_at_ms,
                    staged_target_version: Some(ver),
                    staged_sha256: Some(sha),
                    staged_sig_ed25519: Some(sig),
                    staged_arch: Some(arch),
                    ..Self::default()
                };
            }
            return Self::default();
        }
        if matches!(
            persisted.status,
            UpdaterMachineState::Rejected
                | UpdaterMachineState::RolledBack
                | UpdaterMachineState::MajorAvailableManualOnly
        ) && persisted.current_version == CURRENT_VERSION
        {
            return Self {
                machine_state: persisted.status,
                latest_version: persisted.target_version,
                update_type: persisted.update_type,
                require_confirm: persisted.status == UpdaterMachineState::MajorAvailableManualOnly,
                has_db_migration: persisted.has_db_migration,
                changelog_vi: persisted.changelog_vi,
                changelog_en: persisted.changelog_en,
                last_checked_at: persisted.last_checked_at_ms,
                updated_at_ms: persisted.updated_at_ms,
                last_error: persisted.last_error,
                ..Self::default()
            };
        }
        Self::default()
    }
}

fn can_rollback_for_data_dir(data_dir: &Path) -> bool {
    if let Ok(Some(manifest)) = InstallManifest::load_or_none(data_dir) {
        return manifest.paths.prev_binary_path.is_file();
    }
    map_system_path("/usr/local/bin/swatch.prev").is_file()
}

fn persisted_from_runtime(rt: &UpdaterRuntimeState, now_ms: i64) -> PersistedUpdateStatus {
    PersistedUpdateStatus {
        status: rt.machine_state,
        current_version: CURRENT_VERSION.to_string(),
        target_version: rt.latest_version.clone(),
        update_type: rt.update_type.clone(),
        has_db_migration: rt.has_db_migration,
        changelog_vi: rt.changelog_vi.clone(),
        changelog_en: rt.changelog_en.clone(),
        last_checked_at_ms: rt.last_checked_at,
        updated_at_ms: now_ms,
        last_error: rt.last_error.clone(),
        deferred_count: rt.deferred_count,
        first_deferred_at_ms: rt.first_deferred_at_ms,
        next_retry_at_ms: rt.next_retry_at_ms,
        previous_version: None,
        staged_arch: rt.staged_arch.clone(),
        staged_sha256: rt.staged_sha256.clone(),
        staged_sig_ed25519: rt.staged_sig_ed25519.clone(),
    }
}

fn publish_update_event(state: &AppState, rt: &UpdaterRuntimeState, has_newer_notify: bool) {
    state.event_bus.publish(SystemEvent::UpdateStatusChanged {
        state: rt
            .machine_state
            .legacy_state_str(has_newer_notify)
            .to_string(),
        current_version: CURRENT_VERSION.to_string(),
        latest_version: rt.latest_version.clone(),
        update_type: rt.update_type.clone(),
        require_confirm: rt.require_confirm,
        has_db_migration: rt.has_db_migration,
        changelog_vi: rt.changelog_vi.clone(),
        changelog_en: rt.changelog_en.clone(),
    });
}

fn parse_retry_after_header(headers: &http::HeaderMap) -> Option<u64> {
    headers
        .get(http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

pub fn get_update_status(state: &AppState) -> Result<UpdateStatusDto, AppError> {
    let settings = state.pool.read(read_update_policy_settings)?;
    let persisted_checked: Option<i64> = state
        .pool
        .read(|conn| get_setting(conn, "update_last_checked_at_ms"))?
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v > 0);
    let persisted_err: Option<String> = state
        .pool
        .read(|conn| get_setting(conn, "update_last_error"))?
        .filter(|s| !s.trim().is_empty());
    let disk_status = read_update_status_file(&state.data_dir);

    let rt = state
        .updater_state
        .read()
        .unwrap_or_else(|e| e.into_inner());
    let use_disk = disk_status
        .as_ref()
        .is_some_and(|disk| disk.updated_at_ms > rt.updated_at_ms);

    let (
        machine_state,
        latest_version,
        update_type,
        has_db_migration,
        changelog_vi,
        changelog_en,
        last_error,
        deferred_count,
        first_deferred_at_ms,
        next_retry_at_ms,
    ) = if use_disk {
        let disk = disk_status.as_ref().unwrap();
        (
            disk.status,
            disk.target_version
                .clone()
                .or_else(|| rt.latest_version.clone()),
            disk.update_type.clone().or_else(|| rt.update_type.clone()),
            disk.has_db_migration,
            if disk.changelog_vi.is_empty() {
                rt.changelog_vi.clone()
            } else {
                disk.changelog_vi.clone()
            },
            if disk.changelog_en.is_empty() {
                rt.changelog_en.clone()
            } else {
                disk.changelog_en.clone()
            },
            disk.last_error
                .clone()
                .or_else(|| rt.last_error.clone())
                .or(persisted_err),
            disk.deferred_count,
            disk.first_deferred_at_ms,
            disk.next_retry_at_ms.or(rt.next_retry_at_ms),
        )
    } else {
        (
            rt.machine_state,
            rt.latest_version.clone(),
            rt.update_type.clone(),
            rt.has_db_migration,
            rt.changelog_vi.clone(),
            rt.changelog_en.clone(),
            rt.last_error.clone().or(persisted_err),
            rt.deferred_count,
            rt.first_deferred_at_ms,
            rt.next_retry_at_ms,
        )
    };

    let env = detect_runtime_environment();
    let has_newer = latest_version.as_deref().is_some_and(|v| {
        classify_version_bump(CURRENT_VERSION, v, false, has_db_migration).is_ok_and(|c| c.is_newer)
    });
    let legacy_state = if env == "docker" && has_newer {
        "docker_manual".to_string()
    } else {
        machine_state
            .legacy_state_str(has_newer && (settings.policy == "notify_only" || rt.require_confirm))
            .to_string()
    };

    let last_checked_at = rt.last_checked_at.or(persisted_checked);
    let scheduler = UpdateScheduler::with_jitter(0);
    let next_check = next_retry_at_ms.or_else(|| {
        if settings.policy == "disabled" {
            None
        } else {
            scheduler.next_check_at_ms(
                unix_now_ms(),
                last_checked_at.unwrap_or(0),
                &settings.check_times_local,
            )
        }
    });

    Ok(UpdateStatusDto {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: latest_version.clone(),
        state: legacy_state,
        status: machine_state.as_str().to_string(),
        update_type,
        require_confirm: rt.require_confirm
            || machine_state == UpdaterMachineState::MajorAvailableManualOnly,
        has_db_migration,
        changelog_vi,
        changelog_en,
        environment: env.to_string(),
        policy: settings.policy,
        check_times_local: settings.check_times_local,
        local_timezone: settings.local_timezone,
        check_interval_hours: settings.check_interval_hours,
        maintenance_window: settings.maintenance_window,
        last_checked_at,
        next_check_at_ms: next_check,
        last_error,
        pending_version: if has_newer { latest_version } else { None },
        deferred_count,
        first_deferred_at_ms,
        can_rollback: can_rollback_for_data_dir(&state.data_dir),
    })
}

pub async fn update_policy_settings(
    state: &AppState,
    req: UpdatePolicySettingsRequest,
) -> Result<UpdateStatusDto, AppError> {
    let current = state.pool.read(read_update_policy_settings)?;
    let policy = match req.policy {
        Some(p) => normalize_update_policy(&p)?,
        None => current.policy,
    };
    let check_times = match req.check_times {
        Some(list) => normalize_check_times_list(&list)?,
        None => current.check_times_local,
    };
    let check_interval_hours = req
        .check_interval_hours
        .map(|h| h.clamp(1, 168))
        .unwrap_or(current.check_interval_hours);
    let maintenance_window = match req.maintenance_window {
        Some(w) => validate_maintenance_window(&w)?,
        None => current.maintenance_window,
    };
    let now_ms = unix_now_ms();
    state
        .writer
        .exec_immediate(move |conn| {
            save_schedule_config(conn, &policy, &check_times, now_ms)?;
            let upsert = |k: &str, v: String, vt: &str| -> Result<(), AppError> {
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![k, v, vt, now_ms],
                )?;
                Ok(())
            };
            upsert(
                "update_check_interval_hours",
                check_interval_hours.to_string(),
                "int",
            )?;
            upsert("update_maintenance_window", maintenance_window, "string")?;
            Ok(())
        })
        .await?;

    get_update_status(state)
}

async fn persist_check_telemetry(
    state: &AppState,
    now_ms: i64,
    last_error: &str,
    etag: Option<&str>,
) {
    let err_s = last_error.to_string();
    let etag_opt = etag.map(ToOwned::to_owned);
    let _ = state
        .writer
        .exec_immediate(move |conn| {
            let upsert = |k: &str, v: &str, vt: &str| -> Result<(), AppError> {
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![k, v, vt, now_ms],
                )?;
                Ok(())
            };
            upsert("update_last_checked_at_ms", &now_ms.to_string(), "int")?;
            upsert("update_last_error", &err_s, "string")?;
            if let Some(et) = etag_opt {
                upsert("update_last_etag", &et, "string")?;
            }
            Ok(())
        })
        .await;
}

async fn transition_error(
    state: &AppState,
    machine_state: UpdaterMachineState,
    msg: &str,
    now_ms: i64,
    transient: bool,
    retry_after_secs: Option<u64>,
) {
    let persisted = {
        let mut rt = state
            .updater_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        rt.machine_state = machine_state;
        rt.last_checked_at = Some(now_ms);
        rt.updated_at_ms = now_ms;
        rt.last_error = Some(msg.to_string());
        if transient {
            rt.consecutive_failures = rt.consecutive_failures.saturating_add(1);
            let wait_secs = compute_retry_backoff_secs(rt.consecutive_failures, retry_after_secs);
            rt.next_retry_at_ms = Some(now_ms.saturating_add((wait_secs as i64) * 1_000));
        } else {
            rt.next_retry_at_ms = None;
        }
        publish_update_event(state, &rt, false);
        persisted_from_runtime(&rt, now_ms)
    };
    let level = if machine_state == UpdaterMachineState::Rejected {
        "SECURITY"
    } else {
        "ERROR"
    };
    append_update_log(&state.data_dir, level, msg);
    let _ = write_update_status_file(&state.data_dir, &persisted);
    persist_check_telemetry(state, now_ms, msg, None).await;
}

async fn fetch_and_verify_manifest(
    state: &AppState,
    url: &str,
    manual_force: bool,
    now_ms: i64,
) -> Result<Option<UpdateManifestV2>, AppError> {
    let allow_local_http = is_local_http_allowed();
    if let Err(err) = validate_release_url(url, allow_local_http) {
        let msg = err.to_string();
        transition_error(
            state,
            UpdaterMachineState::Rejected,
            &msg,
            now_ms,
            false,
            None,
        )
        .await;
        return Err(err);
    }

    let persisted_etag = state
        .pool
        .read(|c| get_setting(c, "update_last_etag"))
        .ok()
        .flatten();
    let cached_etag = {
        let mut rt = state
            .updater_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        rt.machine_state = UpdaterMachineState::Checking;
        rt.updated_at_ms = now_ms;
        rt.last_error = None;
        rt.manifest_url_resolved = Some(url.to_string());
        let snapshot = persisted_from_runtime(&rt, now_ms);
        let _ = write_update_status_file(&state.data_dir, &snapshot);
        rt.last_etag
            .clone()
            .or(persisted_etag)
            .filter(|s| !s.trim().is_empty())
    };

    let mut req_headers = Vec::new();
    if let Some(ref etag) = cached_etag
        && !manual_force
    {
        req_headers.push(("if-none-match".to_string(), etag.clone()));
    }

    let resp = send_http_request_raw(
        Method::GET,
        url,
        &req_headers,
        Vec::new(),
        MANIFEST_TIMEOUT,
        MAX_RESPONSE_BODY_BYTES,
    )
    .await;

    let raw = match resp {
        Ok(r) => r,
        Err(e) => {
            let msg = format!("Lỗi kết nối máy chủ phát hành: {e}");
            transition_error(state, UpdaterMachineState::Failed, &msg, now_ms, true, None).await;
            return Ok(None);
        }
    };

    if raw.status == StatusCode::NOT_MODIFIED {
        let cached = {
            let mut rt = state
                .updater_state
                .write()
                .unwrap_or_else(|e| e.into_inner());
            rt.last_checked_at = Some(now_ms);
            rt.updated_at_ms = now_ms;
            rt.last_error = None;
            rt.consecutive_failures = 0;
            rt.next_retry_at_ms = None;
            if rt.cached_manifest.is_none() {
                rt.machine_state = UpdaterMachineState::Idle;
            }
            let snapshot = persisted_from_runtime(&rt, now_ms);
            let _ = write_update_status_file(&state.data_dir, &snapshot);
            rt.cached_manifest.clone()
        };
        persist_check_telemetry(state, now_ms, "", None).await;
        return Ok(cached);
    }

    if raw.status == StatusCode::TOO_MANY_REQUESTS || raw.status.is_server_error() {
        let retry_after = parse_retry_after_header(&raw.headers);
        let msg = format!("Máy chủ manifest trả HTTP {}", raw.status);
        transition_error(
            state,
            UpdaterMachineState::Failed,
            &msg,
            now_ms,
            true,
            retry_after,
        )
        .await;
        return Ok(None);
    }

    if !raw.status.is_success() {
        let msg = format!("Máy chủ manifest trả HTTP {}", raw.status);
        transition_error(
            state,
            UpdaterMachineState::Failed,
            &msg,
            now_ms,
            false,
            None,
        )
        .await;
        return Ok(None);
    }

    let new_etag = raw
        .headers
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    let manifest: UpdateManifestV2 = match serde_json::from_slice(&raw.body) {
        Ok(m) => m,
        Err(e) => {
            let msg = format!("Từ chối bản cập nhật: manifest v2 JSON không hợp lệ: {e}");
            transition_error(
                state,
                UpdaterMachineState::Rejected,
                &msg,
                now_ms,
                false,
                None,
            )
            .await;
            return Err(AppError::BadGateway(msg));
        }
    };

    if let Err(err) = validate_and_verify_manifest(&manifest, allow_local_http) {
        let msg = err.to_string();
        transition_error(
            state,
            UpdaterMachineState::Rejected,
            &msg,
            now_ms,
            false,
            None,
        )
        .await;
        return Err(err);
    }

    {
        let mut rt = state
            .updater_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref et) = new_etag {
            rt.last_etag = Some(et.clone());
        }
        rt.consecutive_failures = 0;
        rt.next_retry_at_ms = None;
        rt.cached_manifest = Some(manifest.clone());
        rt.manifest_url_resolved = Some(url.to_string());
    }
    persist_check_telemetry(state, now_ms, "", new_etag.as_deref()).await;
    Ok(Some(manifest))
}

pub async fn check_for_updates_with_options(
    state: &AppState,
    opts: UpdateApplyOptions,
    manual_force: bool,
) -> Result<UpdateStatusDto, AppError> {
    let policy_cfg = state.pool.read(read_update_policy_settings)?;
    if policy_cfg.policy == "disabled" && !manual_force {
        return get_update_status(state);
    }

    let now_ms = opts.now_ms_override.unwrap_or_else(unix_now_ms);
    let url = resolve_manifest_url(opts.manifest_url_override.as_deref());
    let Some(manifest) = fetch_and_verify_manifest(state, &url, manual_force, now_ms).await? else {
        return get_update_status(state);
    };

    process_verified_manifest(
        state,
        manifest,
        &url,
        &policy_cfg,
        now_ms,
        opts,
        manual_force,
    )
    .await
}

async fn process_verified_manifest(
    state: &AppState,
    manifest: UpdateManifestV2,
    manifest_url: &str,
    policy_cfg: &UpdatePolicySettings,
    now_ms: i64,
    opts: UpdateApplyOptions,
    manual_force: bool,
) -> Result<UpdateStatusDto, AppError> {
    let cls = classify_version_bump(
        CURRENT_VERSION,
        &manifest.version,
        false,
        manifest.has_db_migration,
    )?;
    if !cls.is_newer {
        let persisted = {
            let mut rt = state
                .updater_state
                .write()
                .unwrap_or_else(|e| e.into_inner());
            rt.machine_state = UpdaterMachineState::Idle;
            rt.latest_version = Some(manifest.version);
            rt.update_type = None;
            rt.require_confirm = false;
            rt.has_db_migration = false;
            rt.changelog_vi = manifest.changelog_vi;
            rt.changelog_en = manifest.changelog_en;
            rt.last_checked_at = Some(now_ms);
            rt.updated_at_ms = now_ms;
            rt.last_error = None;
            persisted_from_runtime(&rt, now_ms)
        };
        let _ = write_update_status_file(&state.data_dir, &persisted);
        return get_update_status(state);
    }

    let is_major = cls.update_type == "major";
    let env = detect_runtime_environment();
    let should_auto_stage =
        env != "docker" && policy_cfg.policy == "auto_apply" && !is_major && !manual_force;

    let next_machine = if is_major {
        UpdaterMachineState::MajorAvailableManualOnly
    } else {
        UpdaterMachineState::Idle
    };

    let persisted = {
        let mut rt = state
            .updater_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        rt.machine_state = next_machine;
        rt.latest_version = Some(manifest.version.clone());
        rt.update_type = Some(cls.update_type.clone());
        rt.require_confirm = is_major || policy_cfg.policy == "notify_only";
        rt.has_db_migration = manifest.has_db_migration;
        rt.changelog_vi = manifest.changelog_vi.clone();
        rt.changelog_en = manifest.changelog_en.clone();
        rt.last_checked_at = Some(now_ms);
        rt.updated_at_ms = now_ms;
        rt.last_error = None;
        rt.cached_manifest = Some(manifest.clone());
        rt.manifest_url_resolved = Some(manifest_url.to_string());
        publish_update_event(state, &rt, true);
        persisted_from_runtime(&rt, now_ms)
    };
    let _ = write_update_status_file(&state.data_dir, &persisted);
    if is_major {
        append_update_log(
            &state.data_dir,
            "INFO",
            &format!(
                "Phát hiện bản nâng cấp MAJOR v{} — chỉ thông báo, không tự động áp dụng",
                manifest.version
            ),
        );
    }

    if should_auto_stage {
        let _guard = state.update_apply_lock.lock().await;
        return stage_and_trigger_inner(state, manifest, opts, false).await;
    }

    get_update_status(state)
}

pub async fn check_for_updates(
    state: &AppState,
    manual_force: bool,
) -> Result<UpdateStatusDto, AppError> {
    check_for_updates_with_options(state, UpdateApplyOptions::default(), manual_force).await
}

pub async fn apply_pending_update_with_options(
    state: &AppState,
    opts: UpdateApplyOptions,
) -> Result<UpdateStatusDto, AppError> {
    let _guard = state.update_apply_lock.lock().await;

    let env = detect_runtime_environment();
    if env == "docker" {
        return Err(AppError::BadRequest(
            "Môi trường Docker không tự ghi đè binary. Vui lòng cập nhật bằng: docker compose pull && docker compose up -d"
                .into(),
        ));
    }

    let now_ms = opts.now_ms_override.unwrap_or_else(unix_now_ms);
    let cached_manifest = {
        let rt = state
            .updater_state
            .read()
            .unwrap_or_else(|e| e.into_inner());
        rt.cached_manifest.clone()
    };

    let manifest = match cached_manifest {
        Some(m) if opts.manifest_url_override.is_none() => m,
        _ => {
            let resolved = resolve_manifest_url(opts.manifest_url_override.as_deref());
            fetch_and_verify_manifest(state, &resolved, true, now_ms)
                .await?
                .ok_or_else(|| {
                    AppError::NotFound("Không có thông tin bản cập nhật khả dụng".into())
                })?
        }
    };

    stage_and_trigger_inner(state, manifest, opts, true).await
}

pub async fn apply_pending_update(state: &AppState) -> Result<UpdateStatusDto, AppError> {
    apply_pending_update_with_options(
        state,
        UpdateApplyOptions {
            manifest_url_override: None,
            target_bin_override: None,
            restart_process: true,
            respect_apply_gate: false,
            now_ms_override: None,
        },
    )
    .await
}

async fn stage_and_trigger_inner(
    state: &AppState,
    manifest: UpdateManifestV2,
    opts: UpdateApplyOptions,
    manual_apply: bool,
) -> Result<UpdateStatusDto, AppError> {
    let now_ms = opts.now_ms_override.unwrap_or_else(unix_now_ms);
    let cls = classify_version_bump(
        CURRENT_VERSION,
        &manifest.version,
        false,
        manifest.has_db_migration,
    )?;
    if !cls.is_newer {
        return Err(AppError::BadRequest(
            "Hệ thống đang chạy phiên bản mới nhất".into(),
        ));
    }

    if !manual_apply && is_major_upgrade(CURRENT_VERSION, &manifest.version) {
        let persisted = {
            let mut rt = state
                .updater_state
                .write()
                .unwrap_or_else(|e| e.into_inner());
            rt.machine_state = UpdaterMachineState::MajorAvailableManualOnly;
            rt.latest_version = Some(manifest.version.clone());
            rt.update_type = Some("major".to_string());
            rt.require_confirm = true;
            rt.updated_at_ms = now_ms;
            publish_update_event(state, &rt, true);
            persisted_from_runtime(&rt, now_ms)
        };
        let _ = write_update_status_file(&state.data_dir, &persisted);
        return get_update_status(state);
    }

    let allow_local_http = is_local_http_allowed();
    if let Err(err) = validate_and_verify_manifest(&manifest, allow_local_http) {
        let msg = err.to_string();
        transition_error(
            state,
            UpdaterMachineState::Rejected,
            &msg,
            now_ms,
            false,
            None,
        )
        .await;
        return Err(err);
    }

    let arch_key = current_arch_key();
    let asset = manifest.assets.get(arch_key).ok_or_else(|| {
        AppError::NotFound(format!(
            "Manifest không chứa tệp phát hành cho kiến trúc '{arch_key}'"
        ))
    })?;
    let expected_sha = asset.sha256.trim().to_ascii_lowercase();

    if let Err(err) = check_disk_headroom_for_update(state, asset.size_bytes) {
        let msg = err.to_string();
        transition_error(state, UpdaterMachineState::Failed, &msg, now_ms, true, None).await;
        return Err(err);
    }

    let part_path = staged_part_path(&state.data_dir);
    let ready_path = staged_binary_path(&state.data_dir);
    let _ = fs::remove_file(&part_path);

    {
        let mut rt = state
            .updater_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        rt.machine_state = UpdaterMachineState::Downloading;
        rt.latest_version = Some(manifest.version.clone());
        rt.update_type = Some(cls.update_type.clone());
        rt.has_db_migration = manifest.has_db_migration;
        rt.changelog_vi = manifest.changelog_vi.clone();
        rt.changelog_en = manifest.changelog_en.clone();
        rt.updated_at_ms = now_ms;
        rt.last_error = None;
        publish_update_event(state, &rt, false);
        let _ = write_update_status_file(&state.data_dir, &persisted_from_runtime(&rt, now_ms));
    }
    append_update_log(
        &state.data_dir,
        "INFO",
        &format!(
            "Bắt đầu tải luồng bản cập nhật v{} ({arch_key}, {} B)",
            manifest.version, asset.size_bytes
        ),
    );

    let download = match stream_http_to_file(
        &asset.url,
        &part_path,
        MIN_DOWNLOAD_BYTES,
        MAX_DOWNLOAD_BYTES,
        BINARY_DOWNLOAD_TIMEOUT,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            let target_state = if err.transient {
                UpdaterMachineState::Failed
            } else {
                UpdaterMachineState::Rejected
            };
            transition_error(
                state,
                target_state,
                &err.message,
                now_ms,
                err.transient,
                err.retry_after_secs,
            )
            .await;
            return Err(AppError::BadGateway(err.message));
        }
    };

    {
        let mut rt = state
            .updater_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        rt.machine_state = UpdaterMachineState::Verifying;
        rt.updated_at_ms = now_ms;
        let _ = write_update_status_file(&state.data_dir, &persisted_from_runtime(&rt, now_ms));
    }

    if download.bytes_written != asset.size_bytes {
        let _ = fs::remove_file(&part_path);
        let msg = format!(
            "Từ chối bản cập nhật: kích thước tải về ({} B) không khớp manifest ({} B)",
            download.bytes_written, asset.size_bytes
        );
        transition_error(
            state,
            UpdaterMachineState::Rejected,
            &msg,
            now_ms,
            false,
            None,
        )
        .await;
        return Err(AppError::BadGateway(msg));
    }
    if !download.sha256_hex.eq_ignore_ascii_case(&expected_sha) {
        let _ = fs::remove_file(&part_path);
        let msg = format!(
            "Từ chối bản cập nhật: mã băm SHA-256 không khớp ({} != {expected_sha})",
            download.sha256_hex
        );
        transition_error(
            state,
            UpdaterMachineState::Rejected,
            &msg,
            now_ms,
            false,
            None,
        )
        .await;
        return Err(AppError::BadGateway(msg));
    }
    let release_msg = canonical_release_payload(&manifest.version, arch_key, &download.sha256_hex);
    if !verify_ed25519_any_trusted(release_msg.as_bytes(), &asset.sig_ed25519) {
        let _ = fs::remove_file(&part_path);
        let msg = "Từ chối bản cập nhật: chữ ký ed25519 không khớp khóa công khai tin cậy";
        transition_error(
            state,
            UpdaterMachineState::Rejected,
            msg,
            now_ms,
            false,
            None,
        )
        .await;
        return Err(AppError::BadGateway(msg.into()));
    }

    fs::rename(&part_path, &ready_path)?;
    fs::set_permissions(&ready_path, fs::Permissions::from_mode(0o755))?;

    {
        let mut rt = state
            .updater_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        rt.machine_state = UpdaterMachineState::SelfTesting;
        rt.updated_at_ms = now_ms;
        let _ = write_update_status_file(&state.data_dir, &persisted_from_runtime(&rt, now_ms));
    }

    if let Err(err) = run_staged_binary_self_test(&ready_path).await {
        let _ = fs::remove_file(&ready_path);
        let msg = format!("Tự kiểm tra tệp thực thi mới thất bại: {err}");
        transition_error(
            state,
            UpdaterMachineState::Failed,
            &msg,
            now_ms,
            false,
            None,
        )
        .await;
        return Err(err);
    }

    {
        let mut rt = state
            .updater_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        rt.staged_target_version = Some(manifest.version.clone());
        rt.staged_sha256 = Some(download.sha256_hex.clone());
        rt.staged_sig_ed25519 = Some(asset.sig_ed25519.clone());
        rt.staged_arch = Some(arch_key.to_string());
    }

    finalize_staged_with_gate(
        state,
        &manifest.version,
        arch_key,
        &download.sha256_hex,
        &asset.sig_ed25519,
        now_ms,
        opts.respect_apply_gate,
        manual_apply,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn finalize_staged_with_gate(
    state: &AppState,
    target_version: &str,
    arch_key: &str,
    sha256_hex: &str,
    sig_ed25519: &str,
    now_ms: i64,
    respect_apply_gate: bool,
    allow_major: bool,
) -> Result<UpdateStatusDto, AppError> {
    let (prev_deferred_count, prev_first_deferred) = {
        let rt = state
            .updater_state
            .read()
            .unwrap_or_else(|e| e.into_inner());
        (rt.deferred_count, rt.first_deferred_at_ms)
    };

    if respect_apply_gate {
        match evaluate_apply_gate(
            state,
            CURRENT_VERSION,
            target_version,
            now_ms,
            prev_first_deferred,
            allow_major,
        )
        .await
        {
            ApplyGateVerdict::MajorBlockedManualOnly => {
                let _ = fs::remove_file(staged_binary_path(&state.data_dir));
                let persisted = {
                    let mut rt = state
                        .updater_state
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    rt.machine_state = UpdaterMachineState::MajorAvailableManualOnly;
                    rt.require_confirm = true;
                    rt.updated_at_ms = now_ms;
                    publish_update_event(state, &rt, true);
                    persisted_from_runtime(&rt, now_ms)
                };
                let _ = write_update_status_file(&state.data_dir, &persisted);
                return get_update_status(state);
            }
            ApplyGateVerdict::Defer {
                reason,
                first_deferred_at_ms,
                next_retry_at_ms,
            } => {
                let persisted = {
                    let mut rt = state
                        .updater_state
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    rt.machine_state = UpdaterMachineState::StagedPendingGate;
                    rt.deferred_count = prev_deferred_count.saturating_add(1);
                    rt.first_deferred_at_ms = Some(first_deferred_at_ms);
                    rt.next_retry_at_ms = Some(next_retry_at_ms);
                    rt.updated_at_ms = now_ms;
                    rt.last_error = None;
                    publish_update_event(state, &rt, false);
                    persisted_from_runtime(&rt, now_ms)
                };
                let _ = write_update_status_file(&state.data_dir, &persisted);
                append_update_log(
                    &state.data_dir,
                    "INFO",
                    &format!(
                        "Tạm hoãn áp dụng v{target_version} qua Apply Gate (lần {}): {reason}. Hẹn kiểm tra lại sau 15 phút.",
                        persisted.deferred_count
                    ),
                );
                return get_update_status(state);
            }
            ApplyGateVerdict::AllowBypassAfter24h { reason } => {
                append_update_log(&state.data_dir, "WARN", &reason);
            }
            ApplyGateVerdict::Allow => {}
        }
    }

    if let Err(err) = run_auto_config_backup(state, AutoBackupReason::PreUpdate).await {
        append_update_log(
            &state.data_dir,
            "WARN",
            &format!("Sao lưu cấu hình trước cập nhật gặp cảnh báo: {err}"),
        );
    }

    let db_bak_path = state.data_dir.join(PRE_UPDATE_DB_BACKUP);
    let _ = fs::remove_file(&db_bak_path);
    let bak_path_str = db_bak_path.to_string_lossy().into_owned();
    let _ = state.pool.read(move |conn| {
        conn.execute("VACUUM INTO ?1", params![bak_path_str])?;
        Ok(())
    });

    let trigger = ApplyTriggerFile {
        target_version: target_version.to_string(),
        arch: arch_key.to_string(),
        staged_binary_path: staged_binary_path(&state.data_dir),
        expected_sha256: sha256_hex.to_string(),
        sig_ed25519: sig_ed25519.to_string(),
        requested_at_ms: now_ms,
        deferred_count: prev_deferred_count,
        first_deferred_at_ms: prev_first_deferred,
    };
    write_apply_trigger(&state.data_dir, &trigger)?;

    let persisted = {
        let mut rt = state
            .updater_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        rt.machine_state = UpdaterMachineState::TriggeredRootApply;
        rt.updated_at_ms = now_ms;
        rt.next_retry_at_ms = None;
        rt.last_error = None;
        publish_update_event(state, &rt, false);
        persisted_from_runtime(&rt, now_ms)
    };
    let _ = write_update_status_file(&state.data_dir, &persisted);
    append_update_log(
        &state.data_dir,
        "INFO",
        &format!(
            "Đã ghi nguyên tử apply-trigger.json cho v{target_version}; chuyển giao swatch-apply.service (root)"
        ),
    );
    get_update_status(state)
}

pub async fn retry_staged_apply_gate(
    state: &AppState,
    now_ms: i64,
) -> Result<UpdateStatusDto, AppError> {
    let _guard = state.update_apply_lock.lock().await;
    let staged_info = {
        let rt = state
            .updater_state
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if rt.machine_state != UpdaterMachineState::StagedPendingGate {
            return get_update_status(state);
        }
        (
            rt.staged_target_version.clone(),
            rt.staged_arch.clone(),
            rt.staged_sha256.clone(),
            rt.staged_sig_ed25519.clone(),
        )
    };
    let (Some(ver), Some(arch), Some(sha), Some(sig)) = staged_info else {
        return get_update_status(state);
    };
    if !staged_binary_path(&state.data_dir).is_file() {
        return get_update_status(state);
    }
    finalize_staged_with_gate(state, &ver, &arch, &sha, &sig, now_ms, true, false).await
}

pub fn spawn_auto_updater_loop(state: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(20)) => {}
            _ = state.shutdown_notify.notified() => return,
        }
        let mut scheduler = UpdateScheduler::default();
        let mut ticker = tokio::time::interval(Duration::from_secs(30));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = state.shutdown_notify.notified() => break,
            }
            let now_ms = unix_now_ms();

            let cfg = state.pool.read(read_schedule_config).unwrap_or_default();
            if cfg.policy == "disabled" {
                continue;
            }

            let (machine_state, next_retry_at_ms) = {
                let rt = state
                    .updater_state
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                (rt.machine_state, rt.next_retry_at_ms)
            };

            if machine_state == UpdaterMachineState::StagedPendingGate {
                if next_retry_at_ms.is_none_or(|t| now_ms >= t) {
                    let _ = retry_staged_apply_gate(&state, now_ms).await;
                }
                continue;
            }

            if let Some(retry_at) = next_retry_at_ms
                && now_ms < retry_at
            {
                continue;
            }

            let last_checked_ms = state.pool.read(read_last_checked_at_ms).unwrap_or(0);
            if scheduler.is_check_due(now_ms, last_checked_ms, &cfg.check_times) {
                let _ = check_for_updates(&state, false).await;
                scheduler.reroll_jitter();
            }
        }
    })
}
