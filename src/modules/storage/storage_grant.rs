use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::app_config::write_volume_meta;
use crate::modules::storage::storage_pool::query_disk_space;
use crate::utils::api_response::AppError;
use crate::utils::path_validator::{
    canonical_comparable_key, normalize_clean_path, validate_no_traversal,
    validate_storage_grant_path,
};

const WRITE_PROBE_FILE: &str = ".swatch_write_probe";

#[derive(Debug, Clone, Serialize)]
pub struct StorageGrantOutcome {
    pub path: String,
    pub created: bool,
    pub chown_applied: bool,
    pub home_traverse_applied: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageBrowseEntryDto {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub writable: bool,
    pub selectable: bool,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageBrowseResponseDto {
    pub current_path: Option<String>,
    pub parent_path: Option<String>,
    pub suggested_roots: Vec<StorageBrowseEntryDto>,
    pub directories: Vec<StorageBrowseEntryDto>,
}

pub fn test_dir_writable(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let probe = dir.join(WRITE_PROBE_FILE);
    fs::write(&probe, b"ok")?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

pub fn execute_storage_grant(raw_path: &str) -> Result<StorageGrantOutcome, AppError> {
    let abs_path = validate_storage_grant_path(raw_path)?;
    let existed = abs_path.exists();
    fs::create_dir_all(&abs_path).map_err(|e| map_permission_error(&abs_path, e))?;

    #[allow(unused_mut)]
    let mut chown_applied = false;
    #[allow(unused_mut)]
    let mut home_traverse_applied = false;

    #[cfg(target_os = "linux")]
    {
        if unsafe { libc::geteuid() } == 0 && linux_user_exists("swatch") {
            let path_str = abs_path.to_string_lossy().to_string();
            if crate::utils::command_runner::run_command_status_sync(
                "chown",
                &["-R", "swatch:swatch", &path_str],
                std::time::Duration::from_secs(15),
            ) {
                chown_applied = true;
            }
            home_traverse_applied = grant_home_traverse_if_needed(&abs_path);
        }
    }

    test_dir_writable(&abs_path).map_err(|e| map_permission_error(&abs_path, e))?;

    Ok(StorageGrantOutcome {
        path: abs_path.to_string_lossy().to_string(),
        created: !existed,
        chown_applied,
        home_traverse_applied,
    })
}

#[cfg(target_os = "linux")]
fn linux_user_exists(name: &str) -> bool {
    let Ok(c_name) = std::ffi::CString::new(name) else {
        return false;
    };
    let pwd = unsafe { libc::getpwnam(c_name.as_ptr()) };
    !pwd.is_null()
}

#[cfg(target_os = "linux")]
fn grant_home_traverse_if_needed(target: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Component;

    let parts: Vec<String> = target
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    if parts.len() < 3 || parts[0] != "home" {
        return false;
    }

    let mut applied_any = false;
    let mut cur = PathBuf::from("/home").join(&parts[1]);
    for (offset, part) in parts[1..(parts.len() - 1)].iter().enumerate() {
        if offset > 0 {
            cur.push(part);
        }
        let cur_str = cur.to_string_lossy().to_string();
        let acl_ok = crate::utils::command_runner::run_command_status_sync(
            "setfacl",
            &["-m", "u:swatch:x", &cur_str],
            std::time::Duration::from_secs(5),
        );
        if acl_ok {
            applied_any = true;
            continue;
        }
        if let Ok(meta) = fs::metadata(&cur) {
            let mode = meta.permissions().mode();
            if mode & 0o001 == 0 {
                let mut perms = meta.permissions();
                perms.set_mode(mode | 0o001);
                if fs::set_permissions(&cur, perms).is_ok() {
                    applied_any = true;
                }
            } else {
                applied_any = true;
            }
        }
    }
    applied_any
}

pub fn build_storage_grant_command(path: &Path) -> String {
    let escaped = path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("sudo swatch storage grant \"{escaped}\"")
}

fn map_permission_error(path: &Path, err: io::Error) -> AppError {
    if err.kind() == io::ErrorKind::PermissionDenied {
        let p = path.to_string_lossy();
        AppError::StoragePermissionRequired {
            message: format!("Thư mục '{p}' chưa cấp quyền ghi cho dịch vụ SWatch."),
            grant_command: build_storage_grant_command(path),
        }
    } else {
        AppError::Internal(format!("Lỗi truy cập thư mục '{}': {err}", path.display()))
    }
}

pub fn ensure_volume_writable(
    abs_path: &Path,
    vol_uuid: &str,
    db_uuid: &str,
    now_ms: i64,
) -> Result<(), AppError> {
    if let Err(err) = test_dir_writable(abs_path) {
        return Err(map_permission_error(abs_path, err));
    }
    write_volume_meta(abs_path, vol_uuid, db_uuid, now_ms)
}

fn entry_from_path(name: String, path: &Path, kind: &str) -> StorageBrowseEntryDto {
    let clean = normalize_clean_path(path);
    let path_str = clean.to_string_lossy().to_string();
    let selectable = validate_storage_grant_path(&path_str).is_ok();
    let writable = if clean.exists() {
        let probe = clean.join(".swatch_browse_probe");
        let ok = fs::write(&probe, b"1").is_ok();
        if ok {
            let _ = fs::remove_file(&probe);
        }
        ok
    } else {
        clean
            .parent()
            .is_some_and(|p| p.exists() && !fs::metadata(p).map(|m| m.permissions().readonly()).unwrap_or(true))
    };
    let (total_bytes, free_bytes) = query_disk_space(&clean)
        .map(|d| (d.total_bytes, d.free_bytes))
        .unwrap_or((0, 0));

    StorageBrowseEntryDto {
        name,
        path: path_str,
        kind: kind.to_string(),
        writable,
        selectable,
        total_bytes,
        free_bytes,
    }
}

fn is_forbidden_browse_path(path_text: &str) -> bool {
    let trimmed = path_text.trim();
    let norm = if trimmed.len() > 1 {
        trimmed.trim_end_matches('/')
    } else {
        trimmed
    };
    ["/etc", "/root", "/proc", "/sys", "/dev", "/boot"]
        .iter()
        .any(|root| norm == *root || norm.starts_with(&format!("{root}/")))
}

pub fn browse_storage_locations(
    data_dir: &Path,
    raw_path: Option<&str>,
) -> Result<StorageBrowseResponseDto, AppError> {
    let mut suggested_roots = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_suggested = |name: String, p: PathBuf, kind: &str| {
        let clean = normalize_clean_path(&p);
        let key = canonical_comparable_key(&clean);
        if seen.insert(key) {
            suggested_roots.push(entry_from_path(name, &clean, kind));
        }
    };

    let default_rec = data_dir.join("recordings");
    push_suggested("Default Recordings".to_string(), default_rec, "default");

    {
        if Path::new("/var/lib/swatch/recordings").exists() {
            push_suggested(
                "SWatch System (/var/lib/swatch/recordings)".to_string(),
                PathBuf::from("/var/lib/swatch/recordings"),
                "default",
            );
        }

        let disks = sysinfo::Disks::new_with_refreshed_list();
        for disk in disks.list() {
            let mp = disk.mount_point();
            let mp_str = mp.to_string_lossy();
            if mp_str == "/"
                || mp_str.starts_with("/boot")
                || mp_str.starts_with("/proc")
                || mp_str.starts_with("/sys")
                || mp_str.starts_with("/dev")
                || mp_str.starts_with("/run")
                || mp_str.starts_with("/snap")
                || mp_str.starts_with("/var/lib/docker")
            {
                continue;
            }
            let label = disk.name().to_string_lossy();
            let title = if label.is_empty() {
                mp_str.to_string()
            } else {
                format!("{mp_str} ({label})")
            };
            push_suggested(title, mp.to_path_buf(), "mount");
        }

        for base in ["/mnt", "/media", "/data"] {
            let bp = Path::new(base);
            if bp.is_dir() {
                push_suggested(base.to_string(), bp.to_path_buf(), "root");
                if let Ok(entries) = fs::read_dir(bp) {
                    for ent in entries.flatten().take(12) {
                        let ep = ent.path();
                        if ep.is_dir() {
                            let fname = ent.file_name().to_string_lossy().to_string();
                            push_suggested(format!("{base}/{fname}"), ep, "mount");
                        }
                    }
                }
            }
        }
        if let Ok(entries) = fs::read_dir("/home") {
            for ent in entries.flatten().take(8) {
                let ep = ent.path();
                if ep.is_dir() {
                    let uname = ent.file_name().to_string_lossy().to_string();
                    if !uname.starts_with('.') {
                        push_suggested(
                            format!("Home ({uname}/recordings)"),
                            ep.join("recordings"),
                            "home_suggested",
                        );
                    }
                }
            }
        }
    }

    let mut current_path = None;
    let mut parent_path = None;
    let mut directories = Vec::new();

    if let Some(raw) = raw_path.map(str::trim).filter(|s| !s.is_empty()) {
        if is_forbidden_browse_path(raw) {
            return Err(AppError::Forbidden(
                "Không được phép duyệt thư mục hệ thống nhạy cảm".into(),
            ));
        }
        let valid = validate_no_traversal(raw)?;
        let abs = normalize_clean_path(&valid);
        let abs_str = abs.to_string_lossy().to_string();

        if is_forbidden_browse_path(&abs_str) {
            return Err(AppError::Forbidden(
                "Không được phép duyệt thư mục hệ thống nhạy cảm".into(),
            ));
        }

        current_path = Some(abs_str);
        parent_path = abs.parent().map(|p| p.to_string_lossy().to_string());

        if abs.is_dir() {
            let mut subdirs: Vec<(String, PathBuf)> = fs::read_dir(&abs)
                .map_err(|e| map_permission_error(&abs, e))?
                .flatten()
                .filter_map(|ent| {
                    let p = ent.path();
                    if !p.is_dir() {
                        return None;
                    }
                    let name = ent.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') {
                        return None;
                    }
                    Some((name, p))
                })
                .collect();
            subdirs.sort_by_key(|a| a.0.to_lowercase());
            for (name, p) in subdirs.into_iter().take(150) {
                directories.push(entry_from_path(name, &p, "dir"));
            }
        }
    }

    Ok(StorageBrowseResponseDto {
        current_path,
        parent_path,
        suggested_roots,
        directories,
    })
}
