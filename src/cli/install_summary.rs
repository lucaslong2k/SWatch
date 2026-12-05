use serde::Serialize;

use crate::utils::cli_table::format_table;

use super::cli_exit_codes::CliError;
use super::cli_json_output::render_json;

#[derive(Debug, Clone, Serialize)]
pub struct AdminSummary {
    pub username: &'static str,
    pub created: bool,
    pub password_locked: bool,
    pub must_change_password: bool,
    #[serde(skip)]
    pub temporary_password: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallReport {
    pub version: String,
    pub port: u16,
    pub url: String,
    pub data_dir: String,
    pub recordings_dir: String,
    pub binary_path: String,
    pub systemd_units: Vec<String>,
    pub install_log: String,
    pub service_started: bool,
    pub auto_installed_packages: Vec<String>,
    pub admin: AdminSummary,
    pub notes: Vec<String>,
}

impl InstallReport {
    pub fn render_json(&self) -> Result<String, CliError> {
        Ok(render_json(self)?)
    }

    pub fn render_text(&self) -> String {
        let packages = if self.auto_installed_packages.is_empty() {
            "không có".to_string()
        } else {
            self.auto_installed_packages.join(", ")
        };
        let rows = vec![
            vec!["Phiên bản".to_string(), self.version.clone()],
            vec!["Địa chỉ".to_string(), self.url.clone()],
            vec!["Cổng".to_string(), self.port.to_string()],
            vec!["Thư mục dữ liệu".to_string(), self.data_dir.clone()],
            vec!["Thư mục ghi hình".to_string(), self.recordings_dir.clone()],
            vec!["Tệp thực thi".to_string(), self.binary_path.clone()],
            vec!["Đơn vị systemd".to_string(), self.systemd_units.join(", ")],
            vec!["Gói đã cài thêm".to_string(), packages],
            vec![
                "Dịch vụ".to_string(),
                if self.service_started {
                    "đang chạy".to_string()
                } else {
                    "chưa khởi động".to_string()
                },
            ],
            vec!["Nhật ký cài đặt".to_string(), self.install_log.clone()],
        ];
        let mut out = String::from("Cài đặt SWatch hoàn tất.\n\n");
        out.push_str(&format_table(&["MỤC", "GIÁ TRỊ"], &rows));
        out.push('\n');
        out.push_str(&self.render_admin_block());
        for note in &self.notes {
            out.push_str(&format!("Lưu ý: {note}\n"));
        }
        out
    }

    fn render_admin_block(&self) -> String {
        match (&self.admin.temporary_password, self.admin.password_locked) {
            (Some(password), _) => format!(
                "Tài khoản quản trị: {}\nMật khẩu tạm thời (chỉ hiển thị MỘT lần, hãy lưu lại; hệ thống sẽ bắt đổi ở lần đăng nhập đầu): {password}\n",
                self.admin.username
            ),
            (None, true) => format!(
                "Tài khoản quản trị '{}' đang bị khóa đăng nhập vì không có TTY.\nĐặt mật khẩu bằng: sudo swatch passwd {}\n",
                self.admin.username, self.admin.username
            ),
            (None, false) => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(admin: AdminSummary) -> InstallReport {
        InstallReport {
            version: "1.0.0".into(),
            port: 8080,
            url: "http://127.0.0.1:8080".into(),
            data_dir: "/var/lib/swatch".into(),
            recordings_dir: "/var/lib/swatch/recordings".into(),
            binary_path: "/usr/local/bin/swatch".into(),
            systemd_units: vec!["swatch.service".into()],
            install_log: "/var/log/swatch/install.log".into(),
            service_started: false,
            auto_installed_packages: vec![],
            admin,
            notes: vec![],
        }
    }

    #[test]
    fn password_is_printed_in_text_but_never_serialized() {
        let rep = report(AdminSummary {
            username: "admin",
            created: true,
            password_locked: false,
            must_change_password: true,
            temporary_password: Some("Abcd1234Efgh5678".into()),
        });
        assert!(rep.render_text().contains("Abcd1234Efgh5678"));
        assert!(!rep.render_json().unwrap().contains("Abcd1234Efgh5678"));
    }

    #[test]
    fn locked_admin_prints_passwd_hint() {
        let rep = report(AdminSummary {
            username: "admin",
            created: true,
            password_locked: true,
            must_change_password: false,
            temporary_password: None,
        });
        assert!(rep.render_text().contains("sudo swatch passwd admin"));
    }
}
