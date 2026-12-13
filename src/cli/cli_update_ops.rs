use std::path::Path;

use http::Method;
use serde_json::json;

use crate::cli::install_manifest::{InstallManifest, map_system_path};
use crate::config::app_config::get_setting;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::modules::system::updater_service::{
    ApplyStagedOutcome, CURRENT_VERSION, UPDATE_PENDING_MARKER, UpdateScheduler,
    apply_staged_update_default, normalize_update_policy, parse_check_times_input,
    read_last_checked_at_ms, read_schedule_config, read_update_policy_settings,
    read_update_status_file, rollback_to_previous_default, save_schedule_config,
};
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::unix_now_ms;

use super::cli_exit_codes::{CliError, EXIT_GENERAL_ERROR};
use super::cli_json_output::render_json;
use super::cli_local_daemon_client::{daemon_message, try_local_daemon_json};
use super::cli_offline_write_guard::open_offline_write_session;
use super::cli_outcome::CliOutput;
use super::cli_readonly_db::open_readonly_pool;
use super::cli_runner::{run_update_command_with_options, sync_sqlite_ownership_to_dir};

fn prev_binary_exists(data_dir: &Path) -> bool {
    if let Ok(Some(manifest)) = InstallManifest::load_or_none(data_dir) {
        return manifest.paths.prev_binary_path.is_file();
    }
    map_system_path("/usr/local/bin/swatch.prev").is_file()
}

pub fn run_update_status_command(data_dir: &Path, json_output: bool) -> Result<String, AppError> {
    let pool = open_readonly_pool(data_dir)?;
    let (policy, last_checked_ms, last_error_db) = pool.read(|conn| {
        let policy = read_update_policy_settings(conn)?;
        let last_checked = get_setting(conn, "update_last_checked_at_ms")?
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|v| *v > 0);
        let last_error = get_setting(conn, "update_last_error")?.filter(|s| !s.trim().is_empty());
        Ok((policy, last_checked, last_error))
    })?;
    let persisted = read_update_status_file(data_dir);
    let status_name = persisted
        .as_ref()
        .map_or("Idle", |p| p.status.as_str())
        .to_string();
    let pending_version = persisted.as_ref().and_then(|p| p.target_version.clone());
    let last_error = persisted
        .as_ref()
        .and_then(|p| p.last_error.clone())
        .or(last_error_db);
    let deferred_count = persisted.as_ref().map_or(0, |p| p.deferred_count);
    let first_deferred_at_ms = persisted.as_ref().and_then(|p| p.first_deferred_at_ms);
    let pending_apply = data_dir.join(UPDATE_PENDING_MARKER).exists()
        || data_dir.join("staged").join("apply-trigger.json").exists();
    let can_rollback = prev_binary_exists(data_dir);
    let scheduler = UpdateScheduler::with_jitter(0);
    let next_check_at_ms = if policy.policy == "disabled" {
        None
    } else {
        scheduler.next_check_at_ms(
            unix_now_ms(),
            last_checked_ms.unwrap_or(0),
            &policy.check_times_local,
        )
    };

    if json_output {
        return render_json(&json!({
            "current_version": CURRENT_VERSION,
            "status": status_name,
            "policy": policy.policy,
            "check_times_local": policy.check_times_local,
            "local_timezone": policy.local_timezone,
            "check_interval_hours": policy.check_interval_hours,
            "maintenance_window": policy.maintenance_window,
            "last_checked_at_ms": last_checked_ms,
            "next_check_at_ms": next_check_at_ms,
            "last_error": last_error,
            "pending_version": pending_version,
            "deferred_count": deferred_count,
            "first_deferred_at_ms": first_deferred_at_ms,
            "pending_apply": pending_apply,
            "can_rollback": can_rollback,
        }));
    }

    Ok(format!(
        "Phiên bản hiện tại : v{CURRENT_VERSION}\nTrạng thái         : {status_name}\nChính sách         : {}\nLịch địa phương    : {} ({})\nBản mới chờ áp dụng: {}\nLần kiểm tra cuối  : {}\nLỗi gần nhất       : {}\nCó thể rollback    : {}\n",
        policy.policy,
        policy.check_times_local.join(", "),
        policy.local_timezone,
        pending_version
            .as_deref()
            .map_or_else(|| "không".to_string(), |v| format!("v{v}")),
        last_checked_ms.map_or_else(
            || "chưa kiểm tra".to_string(),
            |ms| format!("{ms} (ms epoch)")
        ),
        last_error.as_deref().unwrap_or("không"),
        if can_rollback {
            "có (.prev)"
        } else {
            "không"
        }
    ))
}

pub async fn run_update_apply_or_check_command(
    data_dir: &Path,
    check_only: bool,
    no_restart: bool,
    json_output: bool,
) -> Result<String, AppError> {
    let endpoint = if check_only {
        "/api/v1/system/update/check"
    } else {
        "/api/v1/system/update/apply"
    };
    if let Some((status_code, body)) =
        try_local_daemon_json(data_dir, Method::POST, endpoint, None).await?
    {
        if !status_code.is_success() {
            return Err(AppError::BadGateway(daemon_message(
                &body,
                "Yêu cầu cập nhật tới daemon thất bại",
            )));
        }
        if json_output {
            return render_json(&body["data"]);
        }
        let d = &body["data"];
        let st = d["status"].as_str().unwrap_or("Idle");
        let latest = d["latest_version"].as_str();
        return Ok(match latest {
            Some(v) => {
                format!("Trạng thái cập nhật: {st} (hiện tại v{CURRENT_VERSION}, mới nhất v{v})\n")
            }
            None => format!("Trạng thái cập nhật: {st} (hiện tại v{CURRENT_VERSION})\n"),
        });
    }

    let message = run_update_command_with_options(data_dir, check_only, no_restart).await?;
    if json_output {
        return render_json(&json!({ "check_only": check_only, "message": message }));
    }
    Ok(format!("{message}\n"))
}

pub async fn run_update_apply_staged_command(
    data_dir: &Path,
    json_output: bool,
) -> Result<CliOutput, CliError> {
    let outcome = apply_staged_update_default(data_dir).await?;
    match outcome {
        ApplyStagedOutcome::NoTrigger => {
            let text = if json_output {
                render_json(&json!({ "status": "NoTrigger" }))?
            } else {
                "Không có gói cập nhật staged nào chờ áp dụng.\n".to_string()
            };
            Ok(CliOutput::ok(text))
        }
        ApplyStagedOutcome::Succeeded {
            target_version,
            elapsed_ms,
        } => {
            let text = if json_output {
                render_json(&json!({
                    "status": "Succeeded",
                    "target_version": target_version,
                    "elapsed_ms": elapsed_ms,
                }))?
            } else {
                format!(
                    "Đã áp dụng và xác minh thành công SWatch v{target_version} ({elapsed_ms} ms).\n"
                )
            };
            Ok(CliOutput::ok(text))
        }
        ApplyStagedOutcome::RolledBack {
            target_version,
            reason,
            recovered,
            elapsed_ms,
        } => {
            if json_output {
                let text = render_json(&json!({
                    "status": "RolledBack",
                    "target_version": target_version,
                    "reason": reason,
                    "recovered": recovered,
                    "elapsed_ms": elapsed_ms,
                }))?;
                return Ok(CliOutput {
                    stdout: text,
                    exit_code: EXIT_GENERAL_ERROR,
                });
            }
            Err(CliError::general(format!(
                "{reason} (recovered={recovered}, elapsed={elapsed_ms} ms)"
            )))
        }
    }
}

pub async fn run_update_rollback_command(
    data_dir: &Path,
    json_output: bool,
) -> Result<String, AppError> {
    let outcome = rollback_to_previous_default(data_dir).await?;
    if json_output {
        return render_json(&outcome);
    }
    Ok(format!(
        "Đã hoàn tác SWatch về phiên bản v{} (healthy={}, {} ms).\n",
        outcome.restored_version, outcome.healthy, outcome.elapsed_ms
    ))
}

pub fn run_update_schedule_show_command(
    data_dir: &Path,
    json_output: bool,
) -> Result<String, AppError> {
    let pool = open_readonly_pool(data_dir)?;
    let (cfg, last_checked_ms) =
        pool.read(|conn| Ok((read_schedule_config(conn)?, read_last_checked_at_ms(conn)?)))?;
    let scheduler = UpdateScheduler::with_jitter(0);
    let next_check_at_ms = if cfg.policy == "disabled" {
        None
    } else {
        scheduler.next_check_at_ms(unix_now_ms(), last_checked_ms, &cfg.check_times)
    };
    if json_output {
        return render_json(&json!({
            "policy": cfg.policy,
            "check_times_local": cfg.check_times,
            "local_timezone": cfg.local_timezone,
            "last_checked_at_ms": (last_checked_ms > 0).then_some(last_checked_ms),
            "next_check_at_ms": next_check_at_ms,
        }));
    }
    Ok(format!(
        "Chính sách cập nhật : {}\nMốc kiểm tra (giờ máy chủ): {}\nMúi giờ máy chủ     : {}\n",
        cfg.policy,
        cfg.check_times.join(", "),
        cfg.local_timezone
    ))
}

pub async fn run_update_schedule_set_command(
    data_dir: &Path,
    times_raw: &str,
    policy_opt: Option<&str>,
    json_output: bool,
) -> Result<String, AppError> {
    let times = parse_check_times_input(times_raw)?;
    let norm_policy = policy_opt.map(normalize_update_policy).transpose()?;

    if let Some((status_code, body)) = try_local_daemon_json(
        data_dir,
        Method::PUT,
        "/api/v1/system/update/settings",
        Some(json!({
            "policy": norm_policy,
            "check_times": times,
        })),
    )
    .await?
    {
        if !status_code.is_success() {
            return Err(AppError::BadRequest(daemon_message(
                &body,
                "Không cập nhật được lịch cập nhật qua daemon",
            )));
        }
        let d = &body["data"];
        if json_output {
            return render_json(d);
        }
        return Ok(format!(
            "Đã cập nhật lịch cập nhật: {} | chính sách: {} ({})\n",
            times.join(", "),
            d["policy"].as_str().unwrap_or("auto_apply"),
            d["local_timezone"].as_str().unwrap_or("")
        ));
    }

    let session = open_offline_write_session(data_dir)?;
    let existing = session.pool.read(read_schedule_config)?;
    let final_policy = norm_policy.unwrap_or(existing.policy);
    let writer = DbBatchWriter::start(session.pool.open_writer_conn()?);
    let now_ms = unix_now_ms();
    let policy_c = final_policy.clone();
    let times_c = times.clone();
    let saved = writer
        .exec_immediate(move |conn| {
            let cfg = save_schedule_config(conn, &policy_c, &times_c, now_ms)?;
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            Ok(cfg)
        })
        .await;
    writer.shutdown().await;
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    let cfg = saved?;

    if json_output {
        return render_json(&json!({
            "policy": cfg.policy,
            "check_times_local": cfg.check_times,
            "local_timezone": cfg.local_timezone,
        }));
    }
    Ok(format!(
        "Đã cập nhật lịch cập nhật: {} | chính sách: {} ({})\n",
        cfg.check_times.join(", "),
        cfg.policy,
        cfg.local_timezone
    ))
}
