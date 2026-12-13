use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::utils::path_remover::remove_path_if_exists;

use super::cli_exit_codes::CliError;
use super::cli_json_output::render_json;
use super::install_binary_installer::BinaryInstaller;
use super::install_manifest::{
    InstallManifest, resolve_lifecycle_data_dir, resolve_lifecycle_root,
};
use super::install_service_unit_writer::{APPLY_PATH_UNIT_NAME, SERVICE_UNIT_NAME, ServiceUnitSet};
use super::install_system_account::SystemAccount;
use super::install_undo_stack::UndoStack;
use super::lifecycle_systemctl::SystemctlControl;
use super::single_instance_guard::acquire_lifecycle_lock;
use crate::utils::cli_table::format_table;

const UNIT_FILE_MODE: u32 = 0o644;

#[derive(Debug, Clone, Serialize)]
pub struct RepairItem {
    pub item: String,
    pub status: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepairReport {
    pub dry_run: bool,
    pub items: Vec<RepairItem>,
    pub systemd_reloaded: bool,
}

struct RepairRun<'a> {
    manifest: &'a InstallManifest,
    dry_run: bool,
    undo: UndoStack,
    items: Vec<RepairItem>,
}

impl<'a> RepairRun<'a> {
    fn record(&mut self, item: impl Into<String>, needed: bool) {
        let status = match (needed, self.dry_run) {
            (false, _) => "ok",
            (true, true) => "would_repair",
            (true, false) => "repaired",
        };
        self.items.push(RepairItem {
            item: item.into(),
            status,
        });
    }

    fn repair_units(&mut self) -> Result<bool, CliError> {
        let units = ServiceUnitSet::new(&self.manifest.paths.data_dir, self.manifest.server_port);
        let mut any = false;
        for (name, content) in units.units() {
            let target = self
                .manifest
                .paths
                .systemd_units
                .iter()
                .find(|p| p.file_name().and_then(|n| n.to_str()) == Some(name))
                .ok_or_else(|| CliError::general(format!("Bản kê không khai báo đơn vị {name}")))?
                .clone();
            let needed = fs::read_to_string(&target).map_or(true, |current| current != content);
            if needed && !self.dry_run {
                self.undo
                    .write_file(&target, content.as_bytes(), UNIT_FILE_MODE)?;
            }
            any |= needed;
            self.record(format!("đơn vị {name}"), needed);
        }
        Ok(any)
    }

    fn repair_symlink(&mut self) -> Result<(), CliError> {
        let paths = &self.manifest.paths;
        let target_name = paths.binary_path.file_name().map(Path::new);
        let needed = fs::read_link(&paths.symlink_path)
            .ok()
            .as_deref()
            .map(Path::new)
            != target_name;
        if needed && !self.dry_run {
            BinaryInstaller::new(paths).link_short_name(&mut self.undo)?;
        }
        self.record(format!("liên kết {}", paths.symlink_path.display()), needed);
        Ok(())
    }

    fn repair_directories(&mut self) -> Result<(), CliError> {
        let paths = &self.manifest.paths;
        let dirs = [
            paths.data_dir.clone(),
            paths.staged_update_dir.clone(),
            paths.config_backups_dir.clone(),
            paths.log_dir.clone(),
        ];
        for dir in dirs {
            let needed = !dir.is_dir();
            if needed && !self.dry_run {
                self.undo.ensure_dir(&dir)?;
            }
            self.record(format!("thư mục {}", dir.display()), needed);
        }
        Ok(())
    }

    fn repair_legacy(&mut self) -> Result<(), CliError> {
        for path in self.manifest.paths.legacy_cleanup_paths.clone() {
            if !path.exists() {
                continue;
            }
            if !self.dry_run {
                self.undo.snapshot_file(&path)?;
                remove_path_if_exists(&path)?;
            }
            self.record(format!("gỡ cấu hình đặc quyền cũ {}", path.display()), true);
        }
        Ok(())
    }

    fn repair_binary(&mut self) {
        let binary = &self.manifest.paths.binary_path;
        if !binary.exists() {
            self.items.push(RepairItem {
                item: format!(
                    "tệp thực thi {} (thiếu — chạy `sudo swatch install`)",
                    binary.display()
                ),
                status: "missing",
            });
        }
    }

    fn sync_ownership(&mut self) {
        let account = SystemAccount::detect();
        let mut dirs = vec![
            self.manifest.paths.data_dir.clone(),
            self.manifest.paths.log_dir.clone(),
        ];
        for volume in &self.manifest.storage_volumes {
            if !dirs.contains(&volume.mount_path) {
                dirs.push(volume.mount_path.clone());
            }
        }
        for dir in dirs {
            let synced = self.dry_run || !dir.exists() || account.chown_tree(&dir);
            self.items.push(RepairItem {
                item: format!("quyền sở hữu {}", dir.display()),
                status: match (self.dry_run, synced) {
                    (true, _) => "would_sync",
                    (false, true) => "synced",
                    (false, false) => "failed",
                },
            });
        }
    }
}

fn render_text(report: &RepairReport) -> String {
    let rows: Vec<Vec<String>> = report
        .items
        .iter()
        .map(|i| vec![i.item.clone(), i.status.to_string()])
        .collect();
    let mut out = if report.dry_run {
        String::from(
            "[dry-run] Kế hoạch sửa chữa SWatch — không có thay đổi nào được ghi vào hệ thống:\n",
        )
    } else {
        String::from("Kết quả sửa chữa SWatch:\n")
    };
    out.push_str(&format_table(&["MỤC", "TRẠNG THÁI"], &rows));
    if report.systemd_reloaded {
        out.push_str("Đã nạp lại systemd (daemon-reload).\n");
    }
    out
}

pub fn run_repair_command(
    data_dir: &Path,
    dry_run: bool,
    json_output: bool,
) -> Result<String, CliError> {
    let data_dir = resolve_lifecycle_data_dir(data_dir);
    let manifest = InstallManifest::load_or_none(&data_dir)?.ok_or_else(|| {
        CliError::general(format!(
            "Không tìm thấy bản kê cài đặt tại {}. Hãy chạy `sudo swatch install` trước.",
            data_dir.display()
        ))
    })?;
    let _lock = if dry_run {
        None
    } else {
        Some(acquire_lifecycle_lock(&data_dir)?)
    };
    let mut run = RepairRun {
        manifest: &manifest,
        dry_run,
        undo: UndoStack::new(),
        items: Vec::new(),
    };
    let outcome = run
        .repair_directories()
        .and_then(|()| run.repair_units())
        .and_then(|units_changed| {
            run.repair_symlink()?;
            run.repair_legacy()?;
            Ok(units_changed)
        });
    let units_changed = match outcome {
        Ok(changed) => changed,
        Err(err) => {
            run.undo.rollback();
            return Err(err);
        }
    };
    run.repair_binary();
    run.sync_ownership();
    let systemctl = SystemctlControl::new(resolve_lifecycle_root().is_some());
    let systemd_reloaded = !dry_run
        && units_changed
        && systemctl.daemon_reload()
        && systemctl.enable(&[SERVICE_UNIT_NAME, APPLY_PATH_UNIT_NAME]);
    let report = RepairReport {
        dry_run,
        items: run.items,
        systemd_reloaded,
    };
    if json_output {
        return Ok(render_json(&report)?);
    }
    Ok(render_text(&report))
}
