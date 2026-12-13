use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::utils::dir_walker::{DEFAULT_WALK_DEPTH, walk_regular_files};
use crate::utils::path_remover::remove_path_if_exists;
use crate::utils::path_validator::canonical_comparable_key;

use super::uninstall_data_groups::volume_meta_path;
use super::uninstall_scanner::UninstallVideoSummary;
use super::uninstall_video_rules::{
    is_safe_cleanup_root, is_safe_relative_path, is_swatch_video_rel_path, is_video_extension,
};

pub fn prune_empty_dirs_bottom_up(root: &Path, remove_root_if_empty: bool) -> Vec<String> {
    let mut removed = Vec::new();
    if !root.is_dir() || !is_safe_cleanup_root(root) {
        return removed;
    }
    let mut subdirs = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > DEFAULT_WALK_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            let path = entry.path();
            subdirs.push((depth + 1, path.clone()));
            stack.push((path, depth + 1));
        }
    }
    subdirs.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    for (_, dir) in subdirs {
        if fs::remove_dir(&dir).is_ok() {
            removed.push(dir.display().to_string());
        }
    }
    if remove_root_if_empty && fs::remove_dir(root).is_ok() {
        removed.push(root.display().to_string());
    }
    removed
}

pub fn remove_volume_meta(volume: &Path, removed: &mut Vec<String>) -> std::io::Result<()> {
    let meta = volume_meta_path(volume);
    if remove_path_if_exists(&meta)? {
        removed.push(meta.display().to_string());
    }
    Ok(())
}

pub fn remove_swatch_videos_safely(
    vol_dir: &Path,
    data_dir: &Path,
    summary: &UninstallVideoSummary,
    removed: &mut Vec<String>,
) -> std::io::Result<()> {
    if !vol_dir.is_dir() || !is_safe_cleanup_root(vol_dir) {
        return Ok(());
    }
    let vol_key = canonical_comparable_key(vol_dir);
    let data_key = canonical_comparable_key(data_dir);
    let inside_data = vol_key == data_key || vol_key.starts_with(&format!("{data_key}/"));

    let mut handled: HashSet<PathBuf> = HashSet::new();
    for (mount, rel) in &summary.db_segment_rel_paths {
        let rel = Path::new(rel);
        if canonical_comparable_key(mount) != vol_key || !is_safe_relative_path(rel) {
            continue;
        }
        let full = vol_dir.join(rel);
        if fs::symlink_metadata(&full).is_ok_and(|m| m.is_file()) && fs::remove_file(&full).is_ok()
        {
            removed.push(full.display().to_string());
            handled.insert(full);
        }
    }

    for (path, _) in walk_regular_files(vol_dir, DEFAULT_WALK_DEPTH) {
        if handled.contains(&path) {
            continue;
        }
        let is_vid = path.strip_prefix(vol_dir).ok().is_some_and(|rel| {
            is_video_extension(&path)
                && (inside_data || is_swatch_video_rel_path(rel, &summary.camera_uuids))
        });
        if is_vid && fs::remove_file(&path).is_ok() {
            removed.push(path.display().to_string());
        }
    }
    remove_volume_meta(vol_dir, removed)?;
    removed.extend(prune_empty_dirs_bottom_up(vol_dir, true));
    Ok(())
}

pub fn remove_group_paths(paths: &[PathBuf], removed: &mut Vec<String>) -> std::io::Result<()> {
    for path in paths {
        if remove_path_if_exists(path)? {
            removed.push(path.display().to_string());
        }
    }
    Ok(())
}
