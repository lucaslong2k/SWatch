use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use super::cli_exit_codes::CliError;
use super::install_manifest::resolve_lifecycle_root;

pub const DAEMON_LOCK_FILE: &str = ".swatch.daemon.lock";
pub const LIFECYCLE_LOCK_FILE: &str = "swatch-lifecycle.lock";

#[derive(Debug)]
pub struct FileLockGuard {
    file: File,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn try_lock_exclusive(file: &File) -> bool {
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn holder_pid(path: &Path) -> String {
    let mut raw = String::new();
    if let Ok(mut f) = File::open(path) {
        let _ = f.read_to_string(&mut raw);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "không rõ".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn acquire_named_lock(path: &Path, label: &str) -> Result<FileLockGuard, CliError> {
    let mut file = open_lock_file(path).map_err(|e| {
        CliError::general(format!(
            "Không mở được khóa {label} {}: {e}",
            path.display()
        ))
    })?;
    if !try_lock_exclusive(&file) {
        return Err(CliError::lock_busy(format!(
            "Một tiến trình khác đang giữ khóa {label} (PID {}): {}",
            holder_pid(path),
            path.display()
        )));
    }
    let _ = file.set_len(0);
    let _ = file.seek(SeekFrom::Start(0));
    let _ = write!(file, "{}", std::process::id());
    let _ = file.flush();
    Ok(FileLockGuard { file })
}

pub fn daemon_lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DAEMON_LOCK_FILE)
}

pub fn lifecycle_lock_path(data_dir: &Path) -> PathBuf {
    if let Some(root) = resolve_lifecycle_root() {
        return root.join("var/lock").join(LIFECYCLE_LOCK_FILE);
    }
    if unsafe { libc::geteuid() } == 0 && Path::new("/var/lock").is_dir() {
        return Path::new("/var/lock").join(LIFECYCLE_LOCK_FILE);
    }
    data_dir.join(".swatch.lifecycle.lock")
}

pub fn acquire_daemon_lock(data_dir: &Path) -> Result<FileLockGuard, CliError> {
    acquire_named_lock(&daemon_lock_path(data_dir), "dịch vụ SWatch")
}

pub fn is_daemon_lock_held(data_dir: &Path) -> bool {
    let path = daemon_lock_path(data_dir);
    if !path.exists() {
        return false;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
        return false;
    };
    if try_lock_exclusive(&file) {
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_UN);
        }
        false
    } else {
        true
    }
}

pub fn acquire_lifecycle_lock(data_dir: &Path) -> Result<FileLockGuard, CliError> {
    acquire_named_lock(&lifecycle_lock_path(data_dir), "vòng đời cài đặt/cập nhật")
}
