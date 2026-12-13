use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use crate::utils::crypto_helper::sha256_file_hex;
use crate::utils::path_remover::remove_path_if_exists;

use super::install_manifest::ManifestPaths;
use super::install_undo_stack::UndoStack;

const BINARY_MODE: u32 = 0o755;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryAction {
    Installed,
    Unchanged,
}

pub struct BinaryInstaller<'a> {
    paths: &'a ManifestPaths,
}

fn same_content(left: &Path, right: &Path) -> io::Result<bool> {
    if fs::metadata(left)?.len() != fs::metadata(right)?.len() {
        return Ok(false);
    }
    Ok(sha256_file_hex(left)? == sha256_file_hex(right)?)
}

impl<'a> BinaryInstaller<'a> {
    pub fn new(paths: &'a ManifestPaths) -> Self {
        Self { paths }
    }

    pub fn install(&self, source: &Path, undo: &mut UndoStack) -> io::Result<BinaryAction> {
        let target = &self.paths.binary_path;
        if let Some(parent) = target.parent() {
            undo.ensure_dir(parent)?;
        }
        let target_exists = target.exists();
        if target_exists && same_content(source, target)? {
            return Ok(BinaryAction::Unchanged);
        }
        if target_exists {
            let (current, previous) = (target.clone(), self.paths.prev_binary_path.clone());
            fs::rename(target, &previous)?;
            undo.push(format!("khôi phục {}", current.display()), move || {
                fs::rename(&previous, &current)
            });
        } else {
            undo.track_if_absent(target);
        }
        let staging = target.with_extension("swatch-tmp");
        fs::copy(source, &staging)?;
        fs::set_permissions(&staging, fs::Permissions::from_mode(BINARY_MODE))?;
        fs::rename(&staging, target)?;
        let installed = target.clone();
        undo.push(format!("xóa {}", installed.display()), move || {
            remove_path_if_exists(&installed).map(|_| ())
        });
        Ok(BinaryAction::Installed)
    }

    pub fn link_short_name(&self, undo: &mut UndoStack) -> io::Result<bool> {
        let link = &self.paths.symlink_path;
        let target_name = PathBuf::from(
            self.paths
                .binary_path
                .file_name()
                .ok_or_else(|| io::Error::other("Đường dẫn binary không hợp lệ"))?,
        );
        if fs::read_link(link).is_ok_and(|current| current == target_name) {
            return Ok(false);
        }
        if let Some(parent) = link.parent() {
            undo.ensure_dir(parent)?;
        }
        remove_path_if_exists(link)?;
        symlink(&target_name, link)?;
        let created = link.clone();
        undo.push(format!("xóa {}", created.display()), move || {
            remove_path_if_exists(&created).map(|_| ())
        });
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths_in(root: &Path) -> ManifestPaths {
        ManifestPaths {
            binary_path: root.join("bin/swatch"),
            prev_binary_path: root.join("bin/swatch.prev"),
            symlink_path: root.join("bin/sw"),
            ..ManifestPaths::default()
        }
    }

    #[test]
    fn upgrade_rotates_previous_binary_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let installer = BinaryInstaller::new(&paths);
        let source = dir.path().join("source");
        fs::write(&source, b"v1").unwrap();
        let mut undo = UndoStack::new();
        assert_eq!(
            installer.install(&source, &mut undo).unwrap(),
            BinaryAction::Installed
        );
        assert_eq!(
            installer.install(&source, &mut undo).unwrap(),
            BinaryAction::Unchanged
        );
        assert!(installer.link_short_name(&mut undo).unwrap());
        assert!(!installer.link_short_name(&mut undo).unwrap());

        fs::write(&source, b"v2").unwrap();
        assert_eq!(
            installer.install(&source, &mut undo).unwrap(),
            BinaryAction::Installed
        );
        assert_eq!(fs::read(&paths.prev_binary_path).unwrap(), b"v1");
        assert_eq!(fs::read(&paths.binary_path).unwrap(), b"v2");
        let mode = fs::metadata(&paths.binary_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755);

        let outcomes = undo.rollback();
        assert!(outcomes.iter().all(|o| o.error.is_none()));
        assert!(!dir.path().join("bin").exists());
    }
}
