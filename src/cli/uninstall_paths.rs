use std::path::{Path, PathBuf};

use crate::utils::api_response::AppError;

use super::install_manifest::{
    InstallManifest, LEGACY_UNINSTALL_SANDBOX_ENV, resolve_lifecycle_data_dir,
    resolve_lifecycle_root,
};
use super::single_instance_guard::LIFECYCLE_LOCK_FILE;

pub const UNINSTALL_SANDBOX_ENV: &str = LEGACY_UNINSTALL_SANDBOX_ENV;

#[derive(Debug, Clone)]
pub struct UninstallPaths {
    pub manifest: InstallManifest,
    pub manifest_declared: bool,
    pub is_sandbox: bool,
}

impl UninstallPaths {
    pub fn from_env_or_system(data_dir: &Path) -> Result<Self, AppError> {
        let is_sandbox = resolve_lifecycle_root().is_some();
        let data_dir = resolve_lifecycle_data_dir(data_dir);
        Ok(match InstallManifest::load_or_none(&data_dir)? {
            Some(manifest) => Self::from_manifest(manifest, true, is_sandbox),
            None => {
                let mut legacy = InstallManifest::new(env!("CARGO_PKG_VERSION"), 8080, &data_dir);
                legacy.user_created_by_installer = true;
                legacy.group_created_by_installer = true;
                Self::from_manifest(legacy, false, is_sandbox)
            }
        })
    }

    pub fn from_manifest(
        manifest: InstallManifest,
        manifest_declared: bool,
        is_sandbox: bool,
    ) -> Self {
        Self {
            manifest,
            manifest_declared,
            is_sandbox,
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.manifest.paths.data_dir
    }

    pub fn log_dir(&self) -> &Path {
        &self.manifest.paths.log_dir
    }

    pub fn lifecycle_lock(&self) -> PathBuf {
        self.manifest
            .paths
            .lock_files
            .iter()
            .find(|p| p.file_name().and_then(|n| n.to_str()) == Some(LIFECYCLE_LOCK_FILE))
            .cloned()
            .unwrap_or_else(|| self.data_dir().join(".swatch.lifecycle.lock"))
    }

    pub fn declared_software_files(&self) -> Vec<PathBuf> {
        let paths = &self.manifest.paths;
        let mut files = vec![
            paths.binary_path.clone(),
            paths.prev_binary_path.clone(),
            paths.symlink_path.clone(),
        ];
        files.extend(paths.systemd_units.iter().cloned());
        files.extend(paths.legacy_cleanup_paths.iter().cloned());
        files
    }
}
