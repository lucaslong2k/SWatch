use std::fs;
use std::path::{Path, PathBuf};

use crate::config::app_config::VOLUME_META_FILENAME;

use super::uninstall_paths::UninstallPaths;

pub const MEDIA_DIR_NAMES: [&str; 6] = [
    "exports",
    "thumbnails",
    "snapshots",
    "clips",
    "evidence",
    "tmp",
];
pub const BACKUP_MIRROR_DIR: &str = ".swatch_backups";
const SOFTWARE_FILE_NAMES: [&str; 2] = [".swatch.daemon.lock", ".swatch.lifecycle.lock"];
const SOFTWARE_DIR_NAMES: [&str; 1] = ["staged"];
const DB_FILE_NAMES: [&str; 7] = [
    "swatch.db",
    "swatch.db-wal",
    "swatch.db-shm",
    "runtime-health.json",
    "install-manifest.json",
    "install-manifest.json.tmp",
    "SYSTEM_DEPS.md",
];
const DB_DIR_NAMES: [&str; 2] = ["backups", BACKUP_MIRROR_DIR];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataGroup {
    Software,
    Media,
    Db,
    Logs,
}

#[derive(Debug, Clone, Default)]
pub struct DataGroups {
    pub software: Vec<PathBuf>,
    pub media: Vec<PathBuf>,
    pub db: Vec<PathBuf>,
    pub logs: Vec<PathBuf>,
}

impl DataGroups {
    fn push(&mut self, group: DataGroup, path: PathBuf) {
        match group {
            DataGroup::Software => self.software.push(path),
            DataGroup::Media => self.media.push(path),
            DataGroup::Db => self.db.push(path),
            DataGroup::Logs => self.logs.push(path),
        }
    }
}

fn classify_data_dir_entry(name: &str, is_dir: bool) -> Option<DataGroup> {
    if is_dir {
        return if SOFTWARE_DIR_NAMES.contains(&name) {
            Some(DataGroup::Software)
        } else if MEDIA_DIR_NAMES.contains(&name) {
            Some(DataGroup::Media)
        } else if DB_DIR_NAMES.contains(&name) {
            Some(DataGroup::Db)
        } else {
            None
        };
    }
    if SOFTWARE_FILE_NAMES.contains(&name) {
        Some(DataGroup::Software)
    } else if DB_FILE_NAMES.contains(&name)
        || name.starts_with("swatch-config-backup-")
        || name.starts_with(".update_")
        || name.ends_with(".bak")
    {
        Some(DataGroup::Db)
    } else if name.starts_with("swatch.log") || name.starts_with("update.log") {
        Some(DataGroup::Logs)
    } else {
        None
    }
}

fn scan_data_dir(data_dir: &Path, groups: &mut DataGroups) {
    let Ok(entries) = fs::read_dir(data_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(group) = classify_data_dir_entry(&name, file_type.is_dir()) {
            groups.push(group, entry.path());
        }
    }
}

pub fn collect_data_groups(paths: &UninstallPaths, volumes: &[PathBuf]) -> DataGroups {
    let mut groups = DataGroups::default();
    scan_data_dir(paths.data_dir(), &mut groups);
    for volume in volumes {
        let mirror = volume.join(BACKUP_MIRROR_DIR);
        if fs::symlink_metadata(&mirror).is_ok() && !groups.db.contains(&mirror) {
            groups.db.push(mirror);
        }
    }
    if paths.log_dir().exists() {
        groups.logs.push(paths.log_dir().to_path_buf());
    }
    for log in &paths.manifest.install_logs {
        if log.exists() && !log.starts_with(paths.log_dir()) {
            groups.logs.push(log.clone());
        }
    }
    groups
}

pub fn volume_meta_path(volume: &Path) -> PathBuf {
    volume.join(VOLUME_META_FILENAME)
}
