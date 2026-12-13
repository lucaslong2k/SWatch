use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::uninstall_paths::UninstallPaths;

const SWATCH_PREFIX: &str = "swatch";
const SHORT_NAME: &str = "sw";

fn undeclared_in_dir(
    dir: &Path,
    declared: &HashSet<PathBuf>,
    include_short_name: bool,
) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(SWATCH_PREFIX) || (include_short_name && name == SHORT_NAME)
        })
        .map(|entry| entry.path())
        .filter(|path| !declared.contains(path))
        .collect()
}

pub fn detect_undeclared_artifacts(paths: &UninstallPaths) -> Vec<PathBuf> {
    let manifest_paths = &paths.manifest.paths;
    let declared: HashSet<PathBuf> = paths
        .declared_software_files()
        .into_iter()
        .chain(manifest_paths.lock_files.iter().cloned())
        .collect();
    let mut dirs: Vec<(PathBuf, bool)> = Vec::new();
    let parent_of = |p: &PathBuf| p.parent().map(Path::to_path_buf);
    if let Some(dir) = parent_of(&manifest_paths.binary_path) {
        dirs.push((dir, true));
    }
    if let Some(dir) = manifest_paths.systemd_units.first().and_then(parent_of) {
        dirs.push((dir, false));
    }
    if let Some(dir) = manifest_paths
        .legacy_cleanup_paths
        .first()
        .and_then(parent_of)
    {
        dirs.push((dir, false));
    }
    dirs.extend(
        manifest_paths
            .lock_files
            .iter()
            .filter(|lock| !lock.starts_with(paths.data_dir()))
            .filter_map(parent_of)
            .map(|dir| (dir, false)),
    );
    let mut seen = HashSet::new();
    dirs.into_iter()
        .filter(|(dir, _)| seen.insert(dir.clone()))
        .flat_map(|(dir, short)| undeclared_in_dir(&dir, &declared, short))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::install_manifest::{InstallManifest, ManifestPaths};

    #[test]
    fn flags_swatch_named_files_missing_from_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("swatch"), "x").unwrap();
        fs::write(bin.join("swatch.new"), "x").unwrap();
        fs::write(bin.join("unrelated"), "x").unwrap();
        let mut manifest = InstallManifest::new("t", 8080, dir.path());
        manifest.paths = ManifestPaths {
            binary_path: bin.join("swatch"),
            prev_binary_path: bin.join("swatch.prev"),
            symlink_path: bin.join("sw"),
            ..ManifestPaths::default()
        };
        let paths = UninstallPaths::from_manifest(manifest, true, true);
        assert_eq!(
            detect_undeclared_artifacts(&paths),
            vec![bin.join("swatch.new")]
        );
    }
}
