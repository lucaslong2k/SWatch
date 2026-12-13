use std::path::PathBuf;

use serde_json::json;

use crate::utils::dir_walker::TreeStats;

use super::cli_exit_codes::CliError;
use super::cli_json_output::render_json;
use super::uninstall_choices::UninstallChoices;
use super::uninstall_paths::UninstallPaths;
use super::uninstall_scanner::{UninstallInventory, format_human_bytes};

pub struct UninstallPlan {
    pub lines: Vec<String>,
}

fn describe(stats: TreeStats) -> String {
    format!("{} tệp, {}", stats.files, format_human_bytes(stats.bytes))
}

fn group_line(label: &str, stats: TreeStats, purge: bool) -> Option<String> {
    (stats.files > 0).then(|| {
        format!(
            "{} {label}: {}",
            if purge { "XÓA" } else { "Giữ nguyên" },
            describe(stats)
        )
    })
}

impl UninstallPlan {
    pub fn build(
        paths: &UninstallPaths,
        inventory: &UninstallInventory,
        choices: &UninstallChoices,
        undeclared: &[PathBuf],
    ) -> Self {
        let mut lines: Vec<String> = paths
            .declared_software_files()
            .into_iter()
            .filter(|p| std::fs::symlink_metadata(p).is_ok())
            .map(|p| format!("Xóa {}", p.display()))
            .collect();
        lines.extend(
            undeclared
                .iter()
                .map(|p| format!("Xóa (chưa khai báo trong bản kê) {}", p.display())),
        );
        for volume in inventory.volumes.iter().filter(|v| v.videos.files > 0) {
            lines.extend(group_line(
                &format!("video tại {}", volume.mount_path.display()),
                volume.videos,
                choices.purges_videos_of(volume),
            ));
        }
        lines.extend(group_line(
            "ảnh/snapshot/clip bằng chứng",
            inventory.media,
            choices.media,
        ));
        lines.extend(group_line(
            "cơ sở dữ liệu & sao lưu cấu hình",
            inventory.db,
            choices.db,
        ));
        lines.extend(group_line("tệp nhật ký", inventory.logs, choices.logs));
        lines.push(if choices.remove_account {
            "Xóa tài khoản và nhóm hệ thống swatch".to_string()
        } else {
            "Giữ tài khoản và nhóm hệ thống swatch".to_string()
        });
        Self { lines }
    }

    pub fn render_text(&self) -> String {
        let mut out = String::from(
            "[dry-run] Kế hoạch gỡ cài đặt SWatch — không có thay đổi nào được ghi vào hệ thống:\n",
        );
        for line in &self.lines {
            out.push_str(&format!("  - {line}\n"));
        }
        out
    }

    pub fn render_json(&self) -> Result<String, CliError> {
        Ok(render_json(&json!({
            "dry_run": true,
            "command": "uninstall",
            "performed": false,
            "plan": self.lines,
        }))?)
    }
}
