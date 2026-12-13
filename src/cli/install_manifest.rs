use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::utils::api_response::AppError;
use crate::utils::path_validator::validate_volume_mount_path;

pub const LIFECYCLE_SANDBOX_ENV: &str = "SWATCH_LIFECYCLE_SANDBOX_DIR";
pub const LEGACY_UNINSTALL_SANDBOX_ENV: &str = "SWATCH_UNINSTALL_SANDBOX_DIR";
pub const MANIFEST_FILE_NAME: &str = "install-manifest.json";
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_SYSTEM_DATA_DIR: &str = "/var/lib/swatch";
pub const SERVICE_USER: &str = "swatch";

pub fn resolve_lifecycle_root() -> Option<PathBuf> {
    [LIFECYCLE_SANDBOX_ENV, LEGACY_UNINSTALL_SANDBOX_ENV]
        .iter()
        .filter_map(|key| std::env::var(key).ok())
        .map(|raw| raw.trim().to_string())
        .find(|raw| !raw.is_empty())
        .map(PathBuf::from)
}

pub fn map_system_path(logical: &str) -> PathBuf {
    match resolve_lifecycle_root() {
        Some(root) => root.join(logical.trim_start_matches('/')),
        None => PathBuf::from(logical),
    }
}

pub fn resolve_lifecycle_data_dir(requested: &Path) -> PathBuf {
    match resolve_lifecycle_root() {
        Some(root) if !requested.starts_with(&root) => map_system_path(DEFAULT_SYSTEM_DATA_DIR),
        _ => requested.to_path_buf(),
    }
}

pub fn unmap_system_path(path: &Path) -> String {
    let logical = match resolve_lifecycle_root()
        .and_then(|root| path.strip_prefix(root).ok().map(Path::to_path_buf))
    {
        Some(relative) => Path::new("/").join(relative),
        None => path.to_path_buf(),
    };
    logical.to_string_lossy().into_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ManifestPaths {
    pub binary_path: PathBuf,
    pub prev_binary_path: PathBuf,
    pub symlink_path: PathBuf,
    pub systemd_units: Vec<PathBuf>,
    pub legacy_cleanup_paths: Vec<PathBuf>,
    pub data_dir: PathBuf,
    pub staged_update_dir: PathBuf,
    pub config_backups_dir: PathBuf,
    pub log_dir: PathBuf,
    pub lock_files: Vec<PathBuf>,
}

impl ManifestPaths {
    pub fn system_defaults(data_dir: &Path) -> Self {
        let bin_dir = map_system_path("/usr/local/bin");
        let units_dir = map_system_path("/etc/systemd/system");
        Self {
            binary_path: bin_dir.join("swatch"),
            prev_binary_path: bin_dir.join("swatch.prev"),
            symlink_path: bin_dir.join("sw"),
            systemd_units: [
                "swatch.service",
                "swatch-apply.path",
                "swatch-apply.service",
            ]
            .iter()
            .map(|name| units_dir.join(name))
            .collect(),
            legacy_cleanup_paths: vec![map_system_path("/etc/sudoers.d/swatch-storage")],
            data_dir: data_dir.to_path_buf(),
            staged_update_dir: data_dir.join("staged"),
            config_backups_dir: data_dir.join("backups"),
            log_dir: map_system_path("/var/log/swatch"),
            lock_files: vec![
                data_dir.join(".swatch.daemon.lock"),
                map_system_path("/var/lock/swatch-lifecycle.lock"),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManifestStorageVolume {
    pub mount_path: PathBuf,
    pub is_default: bool,
    pub backup_mirror_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoInstalledPackage {
    pub manager: String,
    pub package: String,
    pub installed_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallManifest {
    pub schema_version: u32,
    pub installed_version: String,
    pub installed_at_ms: i64,
    pub updated_at_ms: i64,
    pub server_port: u16,
    pub service_user: String,
    pub service_group: String,
    pub user_created_by_installer: bool,
    pub group_created_by_installer: bool,
    pub paths: ManifestPaths,
    pub storage_volumes: Vec<ManifestStorageVolume>,
    pub auto_installed_packages: Vec<AutoInstalledPackage>,
    pub install_logs: Vec<PathBuf>,
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn manifest_path_for(data_dir: &Path) -> PathBuf {
    data_dir.join(MANIFEST_FILE_NAME)
}

impl InstallManifest {
    pub fn new(version: &str, port: u16, data_dir: &Path) -> Self {
        let now = now_ms();
        Self {
            schema_version: MANIFEST_SCHEMA_VERSION,
            installed_version: version.to_string(),
            installed_at_ms: now,
            updated_at_ms: now,
            server_port: port,
            service_user: SERVICE_USER.to_string(),
            service_group: SERVICE_USER.to_string(),
            user_created_by_installer: false,
            group_created_by_installer: false,
            paths: ManifestPaths::system_defaults(data_dir),
            storage_volumes: Vec::new(),
            auto_installed_packages: Vec::new(),
            install_logs: Vec::new(),
        }
    }

    pub fn load_or_none(data_dir: &Path) -> Result<Option<Self>, AppError> {
        let path = manifest_path_for(data_dir);
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(AppError::Internal(format!(
                    "Không đọc được {}: {e}",
                    path.display()
                )));
            }
        };
        let parsed: Self = serde_json::from_str(&raw).map_err(|e| {
            AppError::Internal(format!("Bản kê cài đặt {} hỏng: {e}", path.display()))
        })?;
        Ok(Some(parsed))
    }

    pub fn save_atomic(&mut self) -> Result<(), AppError> {
        self.updated_at_ms = now_ms();
        let final_path = manifest_path_for(&self.paths.data_dir);
        let tmp_path = final_path.with_extension("json.tmp");
        if let Some(parent) = final_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                AppError::Internal(format!("Không tạo được {}: {e}", parent.display()))
            })?;
        }
        let body = serde_json::to_vec_pretty(self)
            .map_err(|e| AppError::Internal(format!("Không tuần tự hóa bản kê: {e}")))?;
        write_synced(&tmp_path, &body)
            .and_then(|_| fs::rename(&tmp_path, &final_path))
            .map_err(|e| AppError::Internal(format!("Không ghi được bản kê cài đặt: {e}")))
    }

    pub fn sync_port(data_dir: &Path, port: u16) -> Result<(), AppError> {
        if let Some(mut manifest) = Self::load_or_none(data_dir)? {
            manifest.server_port = port;
            manifest.save_atomic()?;
        }
        Ok(())
    }

    pub fn sync_volume(
        data_dir: &Path,
        mount_path: &Path,
        is_default: bool,
    ) -> Result<(), AppError> {
        if let Some(mut manifest) = Self::load_or_none(data_dir)? {
            manifest.register_storage_volume(mount_path, is_default)?;
            manifest.save_atomic()?;
        }
        Ok(())
    }

    pub fn unsync_volume(data_dir: &Path, mount_path: &Path) -> Result<(), AppError> {
        if let Some(mut manifest) = Self::load_or_none(data_dir)? {
            manifest.unregister_storage_volume(mount_path);
            manifest.save_atomic()?;
        }
        Ok(())
    }

    pub fn register_storage_volume(
        &mut self,
        mount_path: &Path,
        is_default: bool,
    ) -> Result<(), AppError> {
        let canonical = validate_volume_mount_path(&mount_path.to_string_lossy())?;
        if is_default {
            self.storage_volumes
                .iter_mut()
                .for_each(|v| v.is_default = false);
        }
        match self
            .storage_volumes
            .iter_mut()
            .find(|v| v.mount_path == canonical)
        {
            Some(existing) => existing.is_default = is_default || existing.is_default,
            None => self.storage_volumes.push(ManifestStorageVolume {
                backup_mirror_dir: Some(canonical.join(".swatch_backups")),
                mount_path: canonical,
                is_default,
            }),
        }
        Ok(())
    }

    pub fn unregister_storage_volume(&mut self, mount_path: &Path) {
        let canonical = validate_volume_mount_path(&mount_path.to_string_lossy())
            .unwrap_or_else(|_| mount_path.to_path_buf());
        self.storage_volumes
            .retain(|v| v.mount_path != canonical && v.mount_path != mount_path);
    }

    pub fn record_package(&mut self, manager: &str, package: &str) {
        if self
            .auto_installed_packages
            .iter()
            .any(|p| p.manager == manager && p.package == package)
        {
            return;
        }
        self.auto_installed_packages.push(AutoInstalledPackage {
            manager: manager.to_string(),
            package: package.to_string(),
            installed_at_ms: now_ms(),
        });
    }
}

fn write_synced(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let mut file: File = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o640)
        .open(path)?;
    file.write_all(body)?;
    file.sync_all()?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o640))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_roundtrip_is_atomic_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = InstallManifest::new("1.0.0", 8080, dir.path());
        manifest.save_atomic().unwrap();
        let loaded = InstallManifest::load_or_none(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.server_port, 8080);
        assert_eq!(loaded.schema_version, MANIFEST_SCHEMA_VERSION);
        let mode = fs::metadata(manifest_path_for(dir.path()))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o640);
        assert!(!dir.path().join("install-manifest.json.tmp").exists());
    }

    #[test]
    fn load_or_none_returns_none_for_missing_manifest() {
        let dir = tempfile::tempdir().unwrap();
        assert!(InstallManifest::load_or_none(dir.path()).unwrap().is_none());
    }

    #[test]
    fn register_volume_rejects_system_roots() {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = InstallManifest::new("1.0.0", 8080, dir.path());
        assert!(
            manifest
                .register_storage_volume(Path::new("/etc"), false)
                .is_err()
        );
        assert!(
            manifest
                .register_storage_volume(Path::new("/"), false)
                .is_err()
        );
    }
}
