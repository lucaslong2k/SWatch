use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::utils::path_remover::{prune_empty_ancestors, remove_path_if_exists};

use super::cli_command::UninstallOptions;
use super::cli_exit_codes::CliError;
use super::cli_json_output::render_json;
use super::install_manifest::resolve_lifecycle_root;
use super::install_system_account::SystemAccount;
use super::lifecycle_systemctl::SystemctlControl;
use super::single_instance_guard::acquire_named_lock;
use super::uninstall_artifact_detector::detect_undeclared_artifacts;
use super::uninstall_choices::{PurgeSelection, UninstallChoices};
use super::uninstall_daemon_stopper::stop_swatch_services;
use super::uninstall_data_remover::{
    prune_empty_dirs_bottom_up, remove_group_paths, remove_swatch_videos_safely, remove_volume_meta,
};
use super::uninstall_plan::UninstallPlan;
use super::uninstall_prompter::{StdinPrompter, UninstallPrompter};
use super::uninstall_scanner::{UninstallInventory, format_human_bytes};

pub use super::uninstall_choices::PurgeSelection as UninstallPurgeSelection;
pub use super::uninstall_paths::{UNINSTALL_SANDBOX_ENV, UninstallPaths};
pub use super::uninstall_scanner::{UninstallVideoSummary, inspect_uninstall_videos};

const MASTER_QUESTION: &str =
    "Xác nhận gỡ phần mềm SWatch (dịch vụ, tệp thực thi, liên kết sw, đơn vị systemd, khóa)?";

#[derive(Debug, Clone, Serialize)]
pub struct UninstallOutcome {
    pub uninstalled: bool,
    pub sandbox: bool,
    pub removed_paths: Vec<String>,
    pub undeclared_removed: Vec<String>,
    pub skipped_volumes: Vec<String>,
    pub removed_accounts: Vec<String>,
    pub kept_groups: Vec<String>,
    pub preserved_db: bool,
    pub preserved_data_dir: Option<String>,
    pub video_files_found: usize,
    pub video_bytes_found: u64,
    pub videos_deleted: bool,
    pub media_deleted: bool,
    pub db_deleted: bool,
    pub logs_deleted: bool,
    pub preserved_video_dirs: Vec<String>,
}

fn account_created(paths: &UninstallPaths) -> bool {
    paths.manifest.user_created_by_installer || paths.manifest.group_created_by_installer
}

fn resolve_choices(
    paths: &UninstallPaths,
    inventory: &UninstallInventory,
    selection: PurgeSelection,
    assume_yes: bool,
    stdin_is_tty: bool,
    prompter: &mut dyn UninstallPrompter,
) -> Result<UninstallChoices, CliError> {
    let account_created = account_created(paths);
    if assume_yes {
        return Ok(UninstallChoices::from_flags(
            inventory,
            selection,
            account_created,
        ));
    }
    if !stdin_is_tty {
        return Err(CliError::needs_confirm(format!(
            "{MASTER_QUESTION} — cần xác nhận nhưng không có TTY. Thêm cờ --yes để gỡ phần mềm hệ thống (video, ảnh, cơ sở dữ liệu và nhật ký được giữ nguyên trừ khi truyền --purge-videos, --purge-media, --purge-db, --purge-logs hoặc --purge-all)."
        )));
    }
    if !prompter.confirm(MASTER_QUESTION) {
        return Err(CliError::needs_confirm("Đã hủy gỡ cài đặt."));
    }
    Ok(UninstallChoices::from_prompts(
        inventory,
        selection,
        account_created,
        prompter,
    ))
}

fn remove_software(
    paths: &UninstallPaths,
    inventory: &UninstallInventory,
    undeclared: &[PathBuf],
    removed: &mut Vec<String>,
) -> Result<(), CliError> {
    let lifecycle_lock = paths.lifecycle_lock();
    let mut targets = paths.declared_software_files();
    targets.extend(undeclared.iter().cloned());
    targets.extend(
        paths
            .manifest
            .paths
            .lock_files
            .iter()
            .filter(|p| **p != lifecycle_lock)
            .cloned(),
    );
    targets.extend(inventory.groups.software.iter().cloned());
    for target in targets {
        if remove_path_if_exists(&target)? {
            removed.push(target.display().to_string());
            prune_sandbox_ancestors(paths, &target);
        }
    }
    Ok(())
}

fn prune_sandbox_ancestors(paths: &UninstallPaths, removed_path: &Path) {
    if let Some(root) = paths.is_sandbox.then(resolve_lifecycle_root).flatten() {
        prune_empty_ancestors(removed_path, &root);
    }
}

fn remove_data(
    paths: &UninstallPaths,
    inventory: &UninstallInventory,
    choices: &UninstallChoices,
    outcome: &mut UninstallOutcome,
) -> Result<(), CliError> {
    let data_dir = paths.data_dir();
    if choices.media {
        remove_group_paths(&inventory.groups.media, &mut outcome.removed_paths)?;
    }
    for volume in &inventory.volumes {
        if !volume.present {
            if choices.purges_videos_of(volume) {
                outcome
                    .skipped_volumes
                    .push(volume.mount_path.display().to_string());
            }
            continue;
        }
        if choices.purges_videos_of(volume) {
            remove_swatch_videos_safely(
                &volume.mount_path,
                data_dir,
                &inventory.summary,
                &mut outcome.removed_paths,
            )?;
        } else if choices.db {
            remove_volume_meta(&volume.mount_path, &mut outcome.removed_paths)?;
        }
        if volume.videos.files > 0 && !choices.purges_videos_of(volume) {
            outcome
                .preserved_video_dirs
                .push(volume.mount_path.display().to_string());
        }
    }
    if choices.db {
        remove_group_paths(&inventory.groups.db, &mut outcome.removed_paths)?;
    }
    if choices.logs {
        remove_group_paths(&inventory.groups.logs, &mut outcome.removed_paths)?;
    }
    for volume in inventory
        .volumes
        .iter()
        .filter(|v| v.present && choices.purges_videos_of(v))
    {
        outcome
            .removed_paths
            .extend(prune_empty_dirs_bottom_up(&volume.mount_path, true));
    }
    outcome
        .removed_paths
        .extend(prune_empty_dirs_bottom_up(data_dir, true));
    prune_sandbox_ancestors(paths, data_dir);
    if !paths.log_dir().exists() {
        prune_sandbox_ancestors(paths, paths.log_dir());
    }
    Ok(())
}

fn kept_groups(
    inventory: &UninstallInventory,
    choices: &UninstallChoices,
    account_created: bool,
) -> Vec<String> {
    let mut kept = Vec::new();
    if inventory
        .volumes
        .iter()
        .any(|v| v.present && v.videos.files > 0 && !choices.purges_videos_of(v))
    {
        kept.push("video".to_string());
    }
    if inventory.media.files > 0 && !choices.media {
        kept.push("media".to_string());
    }
    if inventory.db.files > 0 && !choices.db {
        kept.push("db".to_string());
    }
    if inventory.logs.files > 0 && !choices.logs {
        kept.push("logs".to_string());
    }
    if account_created && !choices.remove_account {
        kept.push("user".to_string());
    }
    kept
}

fn execute_uninstall(
    paths: &UninstallPaths,
    inventory: &UninstallInventory,
    choices: &UninstallChoices,
    undeclared: &[PathBuf],
) -> Result<UninstallOutcome, CliError> {
    let systemctl = SystemctlControl::new(paths.is_sandbox);
    stop_swatch_services(&systemctl, paths.is_sandbox, paths.data_dir());

    let mut outcome = UninstallOutcome {
        uninstalled: true,
        sandbox: paths.is_sandbox,
        removed_paths: Vec::new(),
        undeclared_removed: undeclared.iter().map(|p| p.display().to_string()).collect(),
        skipped_volumes: Vec::new(),
        removed_accounts: Vec::new(),
        kept_groups: kept_groups(inventory, choices, account_created(paths)),
        preserved_db: !choices.db,
        preserved_data_dir: None,
        video_files_found: inventory.summary.video_count,
        video_bytes_found: inventory.summary.video_bytes,
        videos_deleted: inventory
            .volumes
            .iter()
            .any(|v| v.videos.files > 0 && choices.purges_videos_of(v)),
        media_deleted: choices.media && inventory.media.files > 0,
        db_deleted: choices.db && inventory.db.files > 0,
        logs_deleted: choices.logs && inventory.logs.files > 0,
        preserved_video_dirs: Vec::new(),
    };
    remove_software(paths, inventory, undeclared, &mut outcome.removed_paths)?;
    systemctl.daemon_reload();
    systemctl.reset_failed("swatch.service");
    remove_data(paths, inventory, choices, &mut outcome)?;
    if choices.remove_account {
        outcome.removed_accounts = SystemAccount::new(paths.is_sandbox).remove(
            paths.manifest.user_created_by_installer,
            paths.manifest.group_created_by_installer,
        );
    }
    Ok(outcome)
}

pub fn run_uninstall_with_prompter(
    paths: &UninstallPaths,
    selection: PurgeSelection,
    assume_yes: bool,
    stdin_is_tty: bool,
    prompter: &mut dyn UninstallPrompter,
) -> Result<UninstallOutcome, CliError> {
    let inventory = UninstallInventory::collect(paths);
    let choices = resolve_choices(
        paths,
        &inventory,
        selection,
        assume_yes,
        stdin_is_tty,
        prompter,
    )?;
    let undeclared = detect_undeclared_artifacts(paths);
    let lifecycle_lock = paths.lifecycle_lock();
    let guard = acquire_named_lock(&lifecycle_lock, "vòng đời cài đặt/cập nhật")?;
    let result = execute_uninstall(paths, &inventory, &choices, &undeclared);
    drop(guard);
    let mut outcome = result?;
    if remove_path_if_exists(&lifecycle_lock)? {
        outcome
            .removed_paths
            .push(lifecycle_lock.display().to_string());
        prune_sandbox_ancestors(paths, &lifecycle_lock);
        outcome
            .removed_paths
            .extend(prune_empty_dirs_bottom_up(paths.data_dir(), true));
        prune_sandbox_ancestors(paths, paths.data_dir());
    }
    outcome.preserved_data_dir = paths
        .data_dir()
        .exists()
        .then(|| paths.data_dir().display().to_string());
    Ok(outcome)
}

pub fn run_uninstall_with_options(
    paths: &UninstallPaths,
    selection: PurgeSelection,
    assume_yes: bool,
    stdin_is_tty: bool,
) -> Result<UninstallOutcome, CliError> {
    run_uninstall_with_prompter(
        paths,
        selection,
        assume_yes,
        stdin_is_tty,
        &mut StdinPrompter,
    )
}

pub fn run_uninstall_with_paths(
    paths: &UninstallPaths,
    purge: bool,
    assume_yes: bool,
    stdin_is_tty: bool,
) -> Result<UninstallOutcome, CliError> {
    let selection = if purge {
        PurgeSelection::all()
    } else {
        PurgeSelection::default()
    };
    run_uninstall_with_options(paths, selection, assume_yes, stdin_is_tty)
}

fn render_outcome_text(outcome: &UninstallOutcome) -> String {
    let mut out = String::from("Đã hoàn tất gỡ phần mềm SWatch.\n");
    if outcome.removed_paths.is_empty() {
        out.push_str("  (Không có thành phần nào cần xóa)\n");
    }
    for path in &outcome.removed_paths {
        out.push_str(&format!("  - Đã xóa: {path}\n"));
    }
    for path in &outcome.undeclared_removed {
        out.push_str(&format!(
            "  ! Đã dọn thành phần chưa khai báo trong bản kê: {path}\n"
        ));
    }
    for path in &outcome.skipped_volumes {
        out.push_str(&format!(
            "  ! Bỏ qua ổ lưu trữ vắng mặt (không chạm hệ thống tệp gốc): {path}\n"
        ));
    }
    for account in &outcome.removed_accounts {
        out.push_str(&format!("  - Đã xóa tài khoản/nhóm: {account}\n"));
    }
    if outcome.videos_deleted {
        out.push_str(&format!(
            "  - Đã xóa {} tệp video ({}).\n",
            outcome.video_files_found,
            format_human_bytes(outcome.video_bytes_found)
        ));
    }
    if !outcome.kept_groups.is_empty() {
        out.push_str(&format!(
            "Đã giữ nguyên: {}\n",
            outcome.kept_groups.join(", ")
        ));
    }
    for dir in &outcome.preserved_video_dirs {
        out.push_str(&format!("      • video còn lại tại {dir}\n"));
    }
    if let Some(dir) = &outcome.preserved_data_dir {
        out.push_str(&format!(
            "Dữ liệu còn lại tại {dir}. Xóa hẳn: sw uninstall --yes --purge-all (sau khi đã chạy `sw config backup` nếu cần).\n"
        ));
    }
    out
}

pub fn run_uninstall_command_with_options(
    data_dir: &Path,
    options: &UninstallOptions,
    assume_yes: bool,
    stdin_is_tty: bool,
    json_output: bool,
    dry_run: bool,
) -> Result<String, CliError> {
    let paths = UninstallPaths::from_env_or_system(data_dir)?;
    let selection = PurgeSelection::from_options(options);
    if dry_run {
        let inventory = UninstallInventory::collect(&paths);
        let choices = UninstallChoices::from_flags(&inventory, selection, account_created(&paths));
        let plan = UninstallPlan::build(
            &paths,
            &inventory,
            &choices,
            &detect_undeclared_artifacts(&paths),
        );
        return if json_output {
            plan.render_json()
        } else {
            Ok(plan.render_text())
        };
    }
    let outcome = run_uninstall_with_options(&paths, selection, assume_yes, stdin_is_tty)?;
    if json_output {
        return Ok(render_json(&outcome)?);
    }
    Ok(render_outcome_text(&outcome))
}
