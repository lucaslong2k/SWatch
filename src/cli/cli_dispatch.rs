use std::io::IsTerminal;

use super::cli_cam_ops::{
    run_cam_add_command, run_cam_edit_command, run_cam_ls_command, run_cam_probe_command,
    run_cam_rm_command, run_cam_scan_command,
};
use super::cli_command::{CliCommand, CliInvocation};
use super::cli_completion::generate_completion_script;
use super::cli_config_ops::{
    run_config_backup_command, run_config_get_command, run_config_restore_command,
    run_config_set_command, run_migrate_command, run_port_command,
};
use super::cli_confirm::require_confirmation;
use super::cli_doctor::run_doctor_command;
use super::cli_dry_run::dry_run_output;
use super::cli_exit_codes::CliError;
use super::cli_help::help_text;
use super::cli_install::{InstallRequest, run_install_command};
use super::cli_release_sign::run_release_sign_command;
use super::cli_repair::run_repair_command;
use super::cli_log_reader::{LogQuery, run_logs_command};
use super::cli_outcome::CliOutput;
use super::cli_storage_ops::{
    run_storage_add_command, run_storage_check_command, run_storage_grant_command,
    run_storage_ls_command, run_storage_set_default_command,
};
use super::cli_system_ops::{
    run_info_command_ext, run_quick_summary_command, run_service_command, run_status_command_ext,
    run_version_command,
};
use super::cli_uninstall::run_uninstall_command_with_options;
use super::cli_update_ops::{
    run_update_apply_or_check_command, run_update_apply_staged_command,
    run_update_rollback_command, run_update_schedule_set_command,
    run_update_schedule_show_command, run_update_status_command,
};
use super::cli_user_ops::{run_passwd_command, run_user_ls_command};

fn text<E>(result: Result<String, E>) -> Result<CliOutput, CliError>
where
    CliError: From<E>,
{
    result.map(CliOutput::ok).map_err(CliError::from)
}

pub fn quiet_suppresses_output(cmd: &CliCommand) -> bool {
    cmd.is_mutating()
        && !matches!(
            cmd,
            CliCommand::Passwd { .. } | CliCommand::ConfigBackup { .. }
        )
}

pub async fn dispatch(inv: &CliInvocation) -> Result<CliOutput, CliError> {
    if let Some(plan) = dry_run_output(inv) {
        return Ok(CliOutput::ok(plan));
    }
    let data_dir = inv.data_dir.as_path();
    let json = inv.json;
    let tty = std::io::stdin().is_terminal();
    let confirm = |question: &str| require_confirmation(inv.assume_yes, tty, question);

    match &inv.cmd {
        CliCommand::Help { topic } => Ok(CliOutput::ok(help_text(topic.as_deref()))),
        CliCommand::Version => text(run_version_command(json)),
        CliCommand::Start { .. } => Err(CliError::general(
            "Lệnh start chạy dịch vụ nền và không đi qua bộ điều phối lệnh",
        )),
        CliCommand::QuickSummary => text(run_quick_summary_command(data_dir, json)),
        CliCommand::Status => text(run_status_command_ext(data_dir, json)),
        CliCommand::Info => text(run_info_command_ext(data_dir, json)),
        CliCommand::Doctor { preflight } => {
            run_doctor_command(data_dir, *preflight, json).map_err(CliError::from)
        }
        CliCommand::Service { action } => text(run_service_command(data_dir, *action, json)),
        CliCommand::Logs {
            lines,
            follow,
            since,
            source,
        } => text(run_logs_command(&LogQuery {
            data_dir,
            lines: *lines,
            follow: *follow,
            since: since.as_deref(),
            source: *source,
            json,
        })),
        CliCommand::CamLs => text(run_cam_ls_command(data_dir, json).await),
        CliCommand::CamScan { target, timeout_ms } => {
            text(run_cam_scan_command(target, *timeout_ms, json).await)
        }
        CliCommand::CamProbe {
            ip,
            username,
            password,
            onvif_port,
            rtsp_port,
        } => {
            text(run_cam_probe_command(ip, username, password, *onvif_port, *rtsp_port, json).await)
        }
        CliCommand::CamAdd(args) => text(run_cam_add_command(data_dir, args.clone(), json).await),
        CliCommand::CamRm { camera_id } => {
            confirm(&format!("Xác nhận xóa camera #{camera_id}?"))?;
            text(run_cam_rm_command(data_dir, *camera_id, json).await)
        }
        CliCommand::CamEdit(args) => text(run_cam_edit_command(data_dir, args.clone(), json).await),
        CliCommand::StorageLs => text(run_storage_ls_command(data_dir, json)),
        CliCommand::StorageCheck => {
            run_storage_check_command(data_dir, json).map_err(CliError::from)
        }
        CliCommand::StorageAdd(args) => {
            text(run_storage_add_command(data_dir, args.clone(), json).await)
        }
        CliCommand::StorageSetDefault {
            target,
            apply_cameras,
        } => text(run_storage_set_default_command(data_dir, target, *apply_cameras, json).await),
        CliCommand::StorageGrant { path } => text(run_storage_grant_command(path, json)),
        CliCommand::Passwd {
            username,
            password,
            from_stdin,
        } => {
            text(run_passwd_command(data_dir, username, password.clone(), *from_stdin, json).await)
        }
        CliCommand::UserLs => text(run_user_ls_command(data_dir, json)),
        CliCommand::ConfigGet { key } => {
            text(run_config_get_command(data_dir, key.as_deref(), json))
        }
        CliCommand::ConfigSet { key, value } => {
            text(run_config_set_command(data_dir, key, value, json).await)
        }
        CliCommand::ConfigBackup { output } => {
            text(run_config_backup_command(data_dir, output.clone(), json).await)
        }
        CliCommand::ConfigRestore { file } => {
            confirm("Khôi phục sẽ ghi đè toàn bộ cấu hình hiện tại. Tiếp tục?")?;
            text(run_config_restore_command(data_dir, file, json).await)
        }
        CliCommand::Port { port } => text(run_port_command(data_dir, *port, json).await),
        CliCommand::UpdateStatus => text(run_update_status_command(data_dir, json)),
        CliCommand::UpdateCheck => {
            text(run_update_apply_or_check_command(data_dir, true, false, json).await)
        }
        CliCommand::UpdateApply { no_restart } => {
            confirm("Xác nhận tải và cài đặt bản cập nhật mới nhất?")?;
            text(run_update_apply_or_check_command(data_dir, false, *no_restart, json).await)
        }
        CliCommand::UpdateRollback => {
            confirm("Xác nhận hoàn tác SWatch về phiên bản trước đó (.prev)?")?;
            text(run_update_rollback_command(data_dir, json).await)
        }
        CliCommand::UpdateApplyStaged => run_update_apply_staged_command(data_dir, json).await,
        CliCommand::UpdateScheduleShow => text(run_update_schedule_show_command(data_dir, json)),
        CliCommand::UpdateScheduleSet { times, policy } => text(
            run_update_schedule_set_command(data_dir, times, policy.as_deref(), json).await,
        ),
        CliCommand::ReleaseSign { args } => text(run_release_sign_command(args, json)),
        CliCommand::Repair => text(run_repair_command(data_dir, inv.dry_run, json)),
        CliCommand::Install(opts) => {
            run_install_command(InstallRequest::from_invocation(inv, opts)?).await
        }
        CliCommand::Uninstall(opts) => text(run_uninstall_command_with_options(
            data_dir,
            opts,
            inv.assume_yes,
            tty,
            json,
            inv.dry_run,
        )),
        CliCommand::Migrate => text(run_migrate_command(data_dir, json)),
        CliCommand::Completion { shell } => Ok(CliOutput::ok(generate_completion_script(*shell))),
    }
}
