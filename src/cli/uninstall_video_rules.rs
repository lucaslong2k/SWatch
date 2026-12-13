use std::path::{Component, Path};

pub fn is_video_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4") || ext.eq_ignore_ascii_case("m4s"))
}

pub fn is_safe_cleanup_root(path: &Path) -> bool {
    let lower = path.to_string_lossy().trim_end_matches('/').to_string();
    let normal_count = path
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if normal_count < 2 {
        return false;
    }
    !matches!(
        lower.as_str(),
        "" | "/"
            | "/bin"
            | "/boot"
            | "/dev"
            | "/etc"
            | "/home"
            | "/lib"
            | "/lib64"
            | "/media"
            | "/mnt"
            | "/opt"
            | "/proc"
            | "/root"
            | "/run"
            | "/sbin"
            | "/srv"
            | "/sys"
            | "/tmp"
            | "/usr"
            | "/var"
            | "/var/lib"
            | "/var/log"
    )
}

fn looks_like_date_dir(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(|c| c.is_ascii_digit())
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[8..10].iter().all(|c| c.is_ascii_digit())
}

fn looks_like_uuid_dir(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 36
        && b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(idx, c)| matches!(idx, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

fn is_swatch_subdir_name(name: &str, camera_uuids: &[String]) -> bool {
    name.starts_with("cam_")
        || looks_like_date_dir(name)
        || looks_like_uuid_dir(name)
        || camera_uuids.iter().any(|u| u == name)
}

pub fn is_swatch_video_rel_path(rel: &Path, camera_uuids: &[String]) -> bool {
    if !is_video_extension(rel) {
        return false;
    }
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => os.to_str(),
            _ => None,
        })
        .collect();
    match parts.len() {
        0 => false,
        1 => true,
        _ => is_swatch_subdir_name(parts[0], camera_uuids),
    }
}

pub fn is_safe_relative_path(rel: &Path) -> bool {
    let mut has_normal = false;
    for c in rel.components() {
        match c {
            Component::Normal(_) => has_normal = true,
            _ => return false,
        }
    }
    has_normal
}
