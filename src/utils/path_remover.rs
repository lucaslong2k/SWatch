use std::fs;
use std::io;
use std::path::Path;

pub fn remove_path_if_exists(path: &Path) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if metadata.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(true)
}

pub fn prune_empty_ancestors(start: &Path, stop_at: &Path) -> Vec<String> {
    let mut removed = Vec::new();
    let mut current = start.parent();
    while let Some(dir) = current {
        if dir == stop_at || !dir.starts_with(stop_at) || fs::remove_dir(dir).is_err() {
            break;
        }
        removed.push(dir.display().to_string());
        current = dir.parent();
    }
    removed
}
