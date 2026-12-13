use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_WALK_DEPTH: usize = 6;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeStats {
    pub files: usize,
    pub bytes: u64,
}

impl TreeStats {
    pub fn merge(&mut self, other: TreeStats) {
        self.files += other.files;
        self.bytes = self.bytes.saturating_add(other.bytes);
    }

    pub fn of_path(path: &Path) -> Self {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return Self::default();
        };
        if meta.is_dir() {
            return walk_regular_files(path, DEFAULT_WALK_DEPTH)
                .into_iter()
                .fold(Self::default(), |mut acc, (_, len)| {
                    acc.merge(Self {
                        files: 1,
                        bytes: len,
                    });
                    acc
                });
        }
        if meta.is_file() {
            return Self {
                files: 1,
                bytes: meta.len(),
            };
        }
        Self::default()
    }
}

pub fn walk_regular_files(root: &Path, max_depth: usize) -> Vec<(PathBuf, u64)> {
    let mut files = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > max_depth {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                stack.push((path, depth + 1));
            } else if file_type.is_file() {
                let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                files.push((path, len));
            }
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_count_nested_files_and_skip_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        fs::write(dir.path().join("a/b/x.bin"), [0u8; 10]).unwrap();
        fs::write(dir.path().join("y.bin"), [0u8; 5]).unwrap();
        std::os::unix::fs::symlink(dir.path().join("y.bin"), dir.path().join("link")).unwrap();
        let stats = TreeStats::of_path(dir.path());
        assert_eq!(
            stats,
            TreeStats {
                files: 2,
                bytes: 15
            }
        );
        assert_eq!(
            TreeStats::of_path(&dir.path().join("missing")),
            TreeStats::default()
        );
    }
}
