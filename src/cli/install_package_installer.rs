use std::path::Path;
use std::time::Duration;

use crate::utils::command_runner::run_command_status_sync;
use crate::utils::executable_finder::find_in_path;

use super::cli_exit_codes::CliError;
use super::install_manifest::resolve_lifecycle_root;

pub const REQUIRED_PACKAGES: [&str; 2] = ["ca-certificates", "tzdata"];
pub const SIMULATED_MISSING_ENV: &str = "SWATCH_LIFECYCLE_SIM_MISSING_PACKAGES";
const PACKAGE_COMMAND_TIMEOUT: Duration = Duration::from_secs(300);
const CA_BUNDLE_PATHS: [&str; 3] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
];
const ZONEINFO_DIR: &str = "/usr/share/zoneinfo";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Apt,
    Dnf,
    Yum,
    Zypper,
    Pacman,
}

impl PackageManager {
    const ALL: [Self; 5] = [Self::Apt, Self::Dnf, Self::Yum, Self::Zypper, Self::Pacman];

    pub fn name(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Dnf => "dnf",
            Self::Yum => "yum",
            Self::Zypper => "zypper",
            Self::Pacman => "pacman",
        }
    }

    fn binary(self) -> &'static str {
        match self {
            Self::Apt => "apt-get",
            other => other.name(),
        }
    }

    pub fn detect() -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|manager| find_in_path(manager.binary()).is_some())
    }

    fn package_name(self, package: &'static str) -> &'static str {
        match (self, package) {
            (Self::Zypper, "tzdata") => "timezone",
            _ => package,
        }
    }

    fn install_args(self, package: &'static str) -> Vec<&'static str> {
        let name = self.package_name(package);
        match self {
            Self::Apt => vec!["install", "-y", "-qq", name],
            Self::Dnf | Self::Yum => vec!["install", "-y", "-q", name],
            Self::Zypper => vec!["--non-interactive", "install", name],
            Self::Pacman => vec!["-S", "--noconfirm", "--needed", name],
        }
    }

    pub fn command_line(self, package: &'static str) -> String {
        format!("{} {}", self.binary(), self.install_args(package).join(" "))
    }
}

pub struct PackageInstaller {
    sandboxed: bool,
}

fn package_present(package: &str) -> bool {
    match package {
        "ca-certificates" => CA_BUNDLE_PATHS.iter().any(|p| Path::new(p).is_file()),
        "tzdata" => Path::new(ZONEINFO_DIR).is_dir(),
        _ => true,
    }
}

fn simulated_missing() -> Vec<String> {
    std::env::var(SIMULATED_MISSING_ENV)
        .unwrap_or_default()
        .split(',')
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

impl PackageInstaller {
    pub fn detect() -> Self {
        Self {
            sandboxed: resolve_lifecycle_root().is_some(),
        }
    }

    pub fn missing(&self) -> Vec<&'static str> {
        let simulated = simulated_missing();
        REQUIRED_PACKAGES
            .into_iter()
            .filter(|package| {
                if self.sandboxed {
                    simulated.iter().any(|name| name == package)
                } else {
                    !package_present(package)
                }
            })
            .collect()
    }

    pub fn install(&self, package: &'static str) -> Result<(PackageManager, String), CliError> {
        if self.sandboxed {
            let manager = PackageManager::Apt;
            return Ok((manager, manager.command_line(package)));
        }
        let manager = PackageManager::detect().ok_or_else(|| {
            CliError::general(format!(
                "Thiếu gói {package} nhưng không tìm thấy apt/dnf/yum/zypper/pacman. Hãy cài thủ công rồi chạy lại, hoặc dùng --skip-deps."
            ))
        })?;
        if manager == PackageManager::Apt {
            run_command_status_sync("apt-get", &["update", "-qq"], PACKAGE_COMMAND_TIMEOUT);
        }
        if !run_command_status_sync(
            manager.binary(),
            &manager.install_args(package),
            PACKAGE_COMMAND_TIMEOUT,
        ) {
            return Err(CliError::general(format!(
                "Cài gói {package} thất bại: {}",
                manager.command_line(package)
            )));
        }
        Ok((manager, manager.command_line(package)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines_are_manager_specific() {
        assert_eq!(
            PackageManager::Apt.command_line("tzdata"),
            "apt-get install -y -qq tzdata"
        );
        assert_eq!(
            PackageManager::Zypper.command_line("tzdata"),
            "zypper --non-interactive install timezone"
        );
        assert_eq!(
            PackageManager::Pacman.command_line("ca-certificates"),
            "pacman -S --noconfirm --needed ca-certificates"
        );
    }
}
