use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::utils::time_formatter::{format_iso8601_utc, unix_now_secs};

use super::cli_exit_codes::CliError;

pub const SYSTEM_DEPS_FILE: &str = "SYSTEM_DEPS.md";
const HEADER: &str = "# Phụ thuộc hệ thống đã cài thêm\n\n";

pub fn locate_system_deps_file(data_dir: &Path, sandboxed: bool) -> PathBuf {
    if !sandboxed
        && let Ok(cwd) = std::env::current_dir()
        && cwd.join("Cargo.toml").is_file()
    {
        return cwd.join(SYSTEM_DEPS_FILE);
    }
    data_dir.join(SYSTEM_DEPS_FILE)
}

pub fn append_system_dep(
    file: &Path,
    package: &str,
    command: &str,
    purpose: &str,
) -> Result<(), CliError> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let is_new = !file.exists();
    let mut handle = OpenOptions::new().create(true).append(true).open(file)?;
    if is_new {
        handle.write_all(HEADER.as_bytes())?;
    }
    writeln!(
        handle,
        "- {} | {} | toàn hệ thống | `{}` | {}",
        format_iso8601_utc(unix_now_secs()),
        package,
        command,
        purpose
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_after_header_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SYSTEM_DEPS_FILE);
        append_system_dep(&file, "tzdata", "apt-get install tzdata", "múi giờ").unwrap();
        append_system_dep(
            &file,
            "ca-certificates",
            "apt-get install ca-certificates",
            "TLS",
        )
        .unwrap();
        let content = fs::read_to_string(&file).unwrap();
        assert!(content.starts_with("# Phụ thuộc"));
        assert_eq!(content.lines().filter(|l| l.starts_with("- ")).count(), 2);
    }
}
