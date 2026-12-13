use std::path::Path;

use serde_json::json;

use super::cli_command::InstallOptions;
use super::cli_exit_codes::CliError;
use super::cli_json_output::render_json;
use super::install_manifest::ManifestPaths;

pub struct InstallPlan {
    pub lines: Vec<String>,
}

fn display(path: &Path) -> String {
    path.display().to_string()
}

impl InstallPlan {
    pub fn build(
        options: &InstallOptions,
        port: u16,
        data_dir: &Path,
        paths: &ManifestPaths,
    ) -> Self {
        let mut lines = vec![
            format!(
                "Giữ khóa vòng đời và ghi nhật ký cài đặt vào {}",
                display(&paths.log_dir)
            ),
            format!("Chọn cổng web: {port}"),
        ];
        if !options.skip_deps {
            lines.push("Cài gói tối thiểu còn thiếu (ca-certificates, tzdata) qua apt/dnf/yum/zypper/pacman".to_string());
        }
        lines.push("Tạo nhóm/tài khoản hệ thống swatch nếu chưa có".to_string());
        lines.extend(
            paths
                .legacy_cleanup_paths
                .iter()
                .map(|p| format!("Gỡ cấu hình đặc quyền cũ nếu tồn tại: {}", display(p))),
        );
        lines.push(format!(
            "Tạo thư mục dữ liệu {}, {}, {}",
            display(data_dir),
            display(&paths.staged_update_dir),
            display(&paths.config_backups_dir)
        ));
        lines.push(format!(
            "Cài tệp thực thi {} (giữ bản cũ ở {}) và liên kết {}",
            display(&paths.binary_path),
            display(&paths.prev_binary_path),
            display(&paths.symlink_path)
        ));
        lines.push(format!(
            "Khởi tạo cơ sở dữ liệu tại {} và tài khoản admin (mật khẩu ngẫu nhiên nếu có TTY, khóa nếu không có TTY)",
            display(data_dir)
        ));
        if let Some(dir) = &options.recordings_dir {
            lines.push(format!("Đặt thư mục ghi hình mặc định: {}", display(dir)));
        }
        lines.extend(
            paths
                .systemd_units
                .iter()
                .map(|p| format!("Ghi đơn vị systemd {}", display(p))),
        );
        lines.push("Ghi bản kê install-manifest.json".to_string());
        lines.push(if options.no_start {
            "Nạp lại systemd và kích hoạt dịch vụ (không khởi động do --no-start)".to_string()
        } else {
            "Nạp lại systemd, kích hoạt và khởi động swatch.service + swatch-apply.path".to_string()
        });
        Self { lines }
    }

    pub fn render_text(&self) -> String {
        let mut out = String::from(
            "[dry-run] Kế hoạch cài đặt SWatch — không có thay đổi nào được ghi vào hệ thống:\n",
        );
        for (idx, line) in self.lines.iter().enumerate() {
            out.push_str(&format!("  {}. {line}\n", idx + 1));
        }
        out
    }

    pub fn render_json(&self) -> Result<String, CliError> {
        Ok(render_json(&json!({
            "dry_run": true,
            "command": "install",
            "performed": false,
            "plan": self.lines,
        }))?)
    }
}
