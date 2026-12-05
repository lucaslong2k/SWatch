use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::utils::time_formatter::{format_iso8601_utc, unix_now_secs, utc_components};

use super::cli_exit_codes::CliError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepLevel {
    Pass,
    Warn,
    Fail,
}

impl StepLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

pub struct InstallLogger {
    file: File,
    path: PathBuf,
    echo: bool,
}

pub fn install_log_file_name(unix_secs: i64) -> String {
    let (y, mo, d, hh, mm, ss, _) = utc_components(unix_secs);
    format!("install-{y:04}{mo:02}{d:02}-{hh:02}{mm:02}{ss:02}.log")
}

impl InstallLogger {
    pub fn open(log_dir: &Path, echo: bool) -> Result<Self, CliError> {
        fs::create_dir_all(log_dir)?;
        let path = log_dir.join(install_log_file_name(unix_now_secs()));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o640)
            .open(&path)?;
        Ok(Self { file, path, echo })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn record(&mut self, step_id: &str, level: StepLevel, message: &str) {
        let line = format!(
            "[{}] [{}] [{}] {}",
            format_iso8601_utc(unix_now_secs()),
            step_id,
            level.label(),
            message
        );
        let _ = writeln!(self.file, "{line}");
        if self.echo {
            eprintln!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_follows_install_timestamp_pattern() {
        assert_eq!(install_log_file_name(0), "install-19700101-000000.log");
    }

    #[test]
    fn record_appends_structured_line() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = InstallLogger::open(dir.path(), false).unwrap();
        logger.record("binary", StepLevel::Pass, "đã cài");
        let content = fs::read_to_string(logger.path()).unwrap();
        assert!(content.contains("[binary] [PASS] đã cài"));
    }
}
