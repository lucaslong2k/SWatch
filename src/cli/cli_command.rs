use std::path::PathBuf;

use super::cli_cam_ops::{CliCamAddArgs, CliCamEditArgs};
use super::cli_storage_ops::CliStorageAddArgs;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Enable,
    Disable,
    Status,
}

impl ServiceAction {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "start" => Some(Self::Start),
            "stop" => Some(Self::Stop),
            "restart" => Some(Self::Restart),
            "enable" => Some(Self::Enable),
            "disable" => Some(Self::Disable),
            "status" => Some(Self::Status),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Status => "status",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSource {
    Daemon,
    Install,
    Update,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionShell {
    Bash,
    Zsh,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOptions {
    pub port: Option<u16>,
    pub recordings_dir: Option<PathBuf>,
    pub no_start: bool,
    pub skip_deps: bool,
    pub channel: String,
    pub data_dir: Option<PathBuf>,
    pub verify_bootstrap: Option<(PathBuf, PathBuf)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallOptions {
    pub purge_videos: bool,
    pub purge_media: bool,
    pub purge_db: bool,
    pub purge_logs: bool,
    pub keep_db: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Help {
        topic: Option<String>,
    },
    Version,
    Start {
        host: String,
        port: Option<u16>,
        strict_port: bool,
        wait_pid: Option<u32>,
    },
    QuickSummary,
    Status,
    Info,
    Doctor {
        preflight: bool,
    },
    Service {
        action: ServiceAction,
    },
    Logs {
        lines: usize,
        follow: bool,
        since: Option<String>,
        source: LogSource,
    },
    CamLs,
    CamScan {
        target: String,
        timeout_ms: u64,
    },
    CamProbe {
        ip: String,
        username: String,
        password: String,
        onvif_port: Option<u16>,
        rtsp_port: u16,
    },
    CamAdd(CliCamAddArgs),
    CamRm {
        camera_id: i64,
    },
    CamEdit(CliCamEditArgs),
    StorageLs,
    StorageCheck,
    StorageAdd(CliStorageAddArgs),
    StorageSetDefault {
        target: String,
        apply_cameras: bool,
    },
    StorageGrant {
        path: String,
    },
    Passwd {
        username: String,
        password: Option<String>,
        from_stdin: bool,
    },
    UserLs,
    ConfigGet {
        key: Option<String>,
    },
    ConfigSet {
        key: String,
        value: String,
    },
    ConfigBackup {
        output: Option<PathBuf>,
    },
    ConfigRestore {
        file: PathBuf,
    },
    Port {
        port: u16,
    },
    UpdateStatus,
    UpdateCheck,
    UpdateApply {
        no_restart: bool,
    },
    UpdateRollback,
    UpdateApplyStaged,
    UpdateScheduleShow,
    UpdateScheduleSet {
        times: String,
        policy: Option<String>,
    },
    Install(InstallOptions),
    Uninstall(UninstallOptions),
    Repair,
    Migrate,
    Completion {
        shell: CompletionShell,
    },
    ReleaseSign {
        args: Vec<String>,
    },
}

impl CliCommand {
    pub fn is_mutating(&self) -> bool {
        match self {
            Self::Service { action } => *action != ServiceAction::Status,
            Self::CamAdd(_)
            | Self::CamRm { .. }
            | Self::CamEdit(_)
            | Self::StorageAdd(_)
            | Self::StorageSetDefault { .. }
            | Self::StorageGrant { .. }
            | Self::Passwd { .. }
            | Self::ConfigSet { .. }
            | Self::ConfigBackup { .. }
            | Self::ConfigRestore { .. }
            | Self::Port { .. }
            | Self::UpdateApply { .. }
            | Self::UpdateRollback
            | Self::UpdateApplyStaged
            | Self::UpdateScheduleSet { .. }
            | Self::Install(_)
            | Self::Uninstall(_)
            | Self::Repair
            | Self::Migrate => true,
            _ => false,
        }
    }

    pub fn plans_own_dry_run(&self) -> bool {
        matches!(self, Self::Install(_) | Self::Repair | Self::Uninstall(_))
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Help { .. } => "help",
            Self::Version => "version",
            Self::Start { .. } => "start",
            Self::QuickSummary => "",
            Self::Status => "status",
            Self::Info => "info",
            Self::Doctor { .. } => "doctor",
            Self::Service { .. } => "service",
            Self::Logs { .. } => "logs",
            Self::CamLs | Self::CamScan { .. } | Self::CamProbe { .. } => "cam",
            Self::CamAdd(_) | Self::CamRm { .. } | Self::CamEdit(_) => "cam",
            Self::StorageLs
            | Self::StorageCheck
            | Self::StorageAdd(_)
            | Self::StorageSetDefault { .. }
            | Self::StorageGrant { .. } => "storage",
            Self::Passwd { .. } => "passwd",
            Self::UserLs => "user",
            Self::ConfigGet { .. }
            | Self::ConfigSet { .. }
            | Self::ConfigBackup { .. }
            | Self::ConfigRestore { .. } => "config",
            Self::Port { .. } => "port",
            Self::UpdateStatus
            | Self::UpdateCheck
            | Self::UpdateApply { .. }
            | Self::UpdateRollback
            | Self::UpdateApplyStaged
            | Self::UpdateScheduleShow
            | Self::UpdateScheduleSet { .. } => "update",
            Self::Install(_) => "install",
            Self::Uninstall(_) => "uninstall",
            Self::Repair => "repair",
            Self::Migrate => "migrate",
            Self::Completion { .. } => "completion",
            Self::ReleaseSign { .. } => "release-sign",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliInvocation {
    pub cmd: CliCommand,
    pub data_dir: PathBuf,
    pub json: bool,
    pub verbose: bool,
    pub quiet: bool,
    pub assume_yes: bool,
    pub dry_run: bool,
}
