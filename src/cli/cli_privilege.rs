use std::path::Path;

use super::cli_command::{CliCommand, CliInvocation, ServiceAction};
use super::cli_exit_codes::CliError;
use super::cli_runner::{
    DEFAULT_SYSTEM_DATA_DIR, SYSTEMD_SERVICE_PATH, is_system_managed_data_dir,
};
use super::install_manifest::resolve_lifecycle_root;

const SYSTEM_BINARY_PATH: &str = "/usr/local/bin/swatch";

fn requires_root(cmd: &CliCommand, data_dir: &Path, system_installed: bool) -> bool {
    let sandboxed = resolve_lifecycle_root().is_some();
    let system_data = || is_system_managed_data_dir(data_dir);
    match cmd {
        CliCommand::Help { .. }
        | CliCommand::Version
        | CliCommand::Start { .. }
        | CliCommand::QuickSummary
        | CliCommand::Status
        | CliCommand::Info
        | CliCommand::Doctor { .. }
        | CliCommand::Logs { .. }
        | CliCommand::CamLs
        | CliCommand::CamScan { .. }
        | CliCommand::CamProbe { .. }
        | CliCommand::StorageLs
        | CliCommand::StorageCheck
        | CliCommand::UserLs
        | CliCommand::ConfigGet { .. }
        | CliCommand::UpdateStatus
        | CliCommand::UpdateCheck
        | CliCommand::UpdateScheduleShow
        | CliCommand::Completion { .. }
        | CliCommand::ReleaseSign { .. } => false,
        CliCommand::Service { action } => *action != ServiceAction::Status && !sandboxed,
        CliCommand::Install(_) | CliCommand::Repair => !sandboxed,
        CliCommand::Uninstall(_) => {
            !sandboxed
                && (system_data() || system_installed || Path::new(SYSTEM_BINARY_PATH).exists())
        }
        CliCommand::StorageGrant { .. } => system_installed,
        CliCommand::CamAdd(_)
        | CliCommand::CamRm { .. }
        | CliCommand::CamEdit(_)
        | CliCommand::StorageAdd(_)
        | CliCommand::StorageSetDefault { .. }
        | CliCommand::Passwd { .. }
        | CliCommand::ConfigSet { .. }
        | CliCommand::ConfigBackup { .. }
        | CliCommand::ConfigRestore { .. }
        | CliCommand::Port { .. }
        | CliCommand::UpdateApply { .. }
        | CliCommand::UpdateRollback
        | CliCommand::UpdateApplyStaged
        | CliCommand::UpdateScheduleSet { .. }
        | CliCommand::Migrate => system_data() && !sandboxed,
    }
}

pub fn check_admin_root_privilege_with_euid(
    cmd: &CliCommand,
    data_dir: &Path,
    euid: u32,
    system_installed: bool,
) -> Result<(), CliError> {
    if euid == 0 || !requires_root(cmd, data_dir, system_installed) {
        return Ok(());
    }
    Err(CliError::permission_denied(format!(
        "Lệnh `{}` cần quyền root trên thư mục/dịch vụ hệ thống SWatch.\nHãy chạy lại: sudo sw {} ... (hoặc dùng --data-dir thuộc sở hữu của bạn)",
        cmd.name(),
        cmd.name()
    )))
}

pub fn ensure_linux_root_privilege(inv: &CliInvocation) -> Result<(), CliError> {
    if inv.dry_run {
        return Ok(());
    }
    let euid = unsafe { libc::geteuid() };
    let system_installed = Path::new(SYSTEMD_SERVICE_PATH).exists()
        || Path::new(DEFAULT_SYSTEM_DATA_DIR)
            .join("swatch.db")
            .exists();
    check_admin_root_privilege_with_euid(&inv.cmd, &inv.data_dir, euid, system_installed)
}
