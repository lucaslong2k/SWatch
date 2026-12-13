use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::utils::path_remover::remove_path_if_exists;

type UndoAction = Box<dyn FnOnce() -> io::Result<()> + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub label: String,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct UndoStack {
    steps: Vec<(String, UndoAction)>,
}

fn first_missing_ancestor(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .take_while(|ancestor| !ancestor.as_os_str().is_empty() && !ancestor.exists())
        .last()
        .map(Path::to_path_buf)
}

fn restore_file(path: &Path, previous: &Option<(Vec<u8>, u32)>) -> io::Result<()> {
    match previous {
        Some((body, mode)) => {
            fs::write(path, body)?;
            fs::set_permissions(path, fs::Permissions::from_mode(*mode))
        }
        None => remove_path_if_exists(path).map(|_| ()),
    }
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn push(
        &mut self,
        label: impl Into<String>,
        action: impl FnOnce() -> io::Result<()> + Send + 'static,
    ) {
        self.steps.push((label.into(), Box::new(action)));
    }

    pub fn ensure_dir(&mut self, path: &Path) -> io::Result<()> {
        let Some(created_root) = first_missing_ancestor(path) else {
            return Ok(());
        };
        fs::create_dir_all(path)?;
        self.push(
            format!("xóa thư mục {}", created_root.display()),
            move || remove_path_if_exists(&created_root).map(|_| ()),
        );
        Ok(())
    }

    pub fn snapshot_file(&mut self, path: &Path) -> io::Result<()> {
        let previous = match fs::read(path) {
            Ok(body) => Some((body, fs::metadata(path)?.permissions().mode() & 0o7777)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let target = path.to_path_buf();
        self.push(
            format!("khôi phục tệp {}", target.display()),
            move || restore_file(&target, &previous),
        );
        Ok(())
    }

    pub fn write_file(&mut self, path: &Path, body: &[u8], mode: u32) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            self.ensure_dir(parent)?;
        }
        self.snapshot_file(path)?;
        let tmp = path.with_extension("swatch-tmp");
        fs::write(&tmp, body)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp, path)
    }

    pub fn track_if_absent(&mut self, path: &Path) {
        if fs::symlink_metadata(path).is_ok() {
            return;
        }
        let target = path.to_path_buf();
        self.push(format!("xóa {}", target.display()), move || {
            remove_path_if_exists(&target).map(|_| ())
        });
    }

    pub fn rollback(mut self) -> Vec<UndoOutcome> {
        let mut outcomes = Vec::with_capacity(self.steps.len());
        while let Some((label, action)) = self.steps.pop() {
            let error = action().err().map(|e| e.to_string());
            outcomes.push(UndoOutcome { label, error });
        }
        outcomes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_restores_previous_state_in_reverse_order() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("existing.txt");
        fs::write(&existing, "old").unwrap();
        let nested = dir.path().join("a/b/new.txt");

        let mut undo = UndoStack::new();
        undo.write_file(&existing, b"new", 0o600).unwrap();
        undo.write_file(&nested, b"x", 0o644).unwrap();
        assert_eq!(fs::read_to_string(&existing).unwrap(), "new");
        assert!(nested.exists());

        let outcomes = undo.rollback();
        assert!(outcomes.iter().all(|o| o.error.is_none()));
        assert_eq!(fs::read_to_string(&existing).unwrap(), "old");
        assert!(!dir.path().join("a").exists());
    }

    #[test]
    fn track_if_absent_ignores_existing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("present");
        fs::write(&present, "keep").unwrap();
        let mut undo = UndoStack::new();
        undo.track_if_absent(&present);
        assert!(undo.is_empty());
        undo.track_if_absent(&dir.path().join("absent"));
        assert_eq!(undo.len(), 1);
    }
}
