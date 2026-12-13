use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::config::app_config::write_volume_meta;
use crate::modules::storage::block_device_inspector::{
    BlockDeviceSnapshot, NEAR_FULL_DEFAULT_THRESHOLD_PCT, UnmountedBlockDeviceDto,
    find_mounted_info_for_path, inspect_block_devices, is_path_on_os_disk, is_path_writable_fast,
    path_dev_id, shell_single_quote,
};
use crate::modules::storage::storage_pool::query_disk_space;
use crate::utils::api_response::{
    AppError, ERR_STORAGE_DEVICE_DISCONNECTED, ERR_STORAGE_FOLDER_NAME_INVALID,
};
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
    pub free_percent: f64,
    pub on_os_disk: bool,
    pub near_full: bool,
    pub is_external: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filesystem_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dev_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_key: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_params: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageBrowseResponseDto {
    pub current_path: Option<String>,
    pub parent_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_entry: Option<StorageBrowseEntryDto>,
    pub suggested_roots: Vec<StorageBrowseEntryDto>,
    pub unmounted_devices: Vec<UnmountedBlockDeviceDto>,
    pub directories: Vec<StorageBrowseEntryDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateStorageDirOutcome {
    pub created: bool,
    pub entry: StorageBrowseEntryDto,
}

pub fn test_dir_writable(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    test_existing_dir_writable(dir)
}

pub fn test_existing_dir_writable(dir: &Path) -> io::Result<()> {
    use std::io::Write;
    let unique = format!(
        "{WRITE_PROBE_FILE}.{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

        let c_dir = CString::new(dir.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid path nul byte"))?;
        let raw_dir_fd = unsafe {
            libc::open(
                c_dir.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            )
        };
        if raw_dir_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let dir_fd = unsafe { OwnedFd::from_raw_fd(raw_dir_fd) };
        let c_probe = CString::new(unique.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid probe nul byte"))?;
        let raw_file_fd = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                c_probe.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
                0o600,
            )
        };
        if raw_file_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut file = unsafe { fs::File::from_raw_fd(raw_file_fd) };
        let write_res = file.write_all(b"ok");
        drop(file);
        unsafe {
            libc::unlinkat(dir_fd.as_raw_fd(), c_probe.as_ptr(), 0);
        }
        write_res
    }
    #[cfg(not(unix))]
    {
        let probe = dir.join(unique);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)?;
        let write_res = file.write_all(b"ok");
        drop(file);
        let _ = fs::remove_file(&probe);
        write_res
    }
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
    format!(
        "sudo swatch storage grant {}",
        shell_single_quote(&path.to_string_lossy())
    )
}

fn map_permission_error(path: &Path, err: io::Error) -> AppError {
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR))
        && fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
    {
        return AppError::Forbidden(
            "Không được phép dùng liên kết tượng trưng (symlink) làm thư mục lưu trữ".into(),
        );
    }
    if err.kind() == io::ErrorKind::PermissionDenied {
        let p = path.to_string_lossy().into_owned();
        AppError::StoragePermissionRequired {
            message: format!("Thư mục '{p}' chưa cấp quyền ghi cho dịch vụ SWatch."),
            grant_command: build_storage_grant_command(path),
            path: p,
        }
    } else if err.kind() == io::ErrorKind::NotFound {
        let p = path.to_string_lossy().into_owned();
        AppError::coded_params(
            StatusCode::CONFLICT,
            ERR_STORAGE_DEVICE_DISCONNECTED,
            json!({ "path": p }),
            format!("Ổ lưu trữ hoặc thư mục '{p}' không còn tồn tại"),
        )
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

fn entry_from_path(
    name: String,
    path: &Path,
    kind: &str,
    label_key: Option<&'static str>,
    label_params: Option<Map<String, Value>>,
    snap: &BlockDeviceSnapshot,
) -> StorageBrowseEntryDto {
    let clean = normalize_clean_path(path);
    let path_str = clean.to_string_lossy().to_string();
    let selectable = validate_storage_grant_path(&path_str).is_ok();
    let writable = if clean.exists() {
        is_path_writable_fast(&clean)
    } else {
        clean
            .parent()
            .is_some_and(|p| p.exists() && is_path_writable_fast(p))
    };
    let (total_bytes, free_bytes, free_percent) = query_disk_space(&clean)
        .map(|d| (d.total_bytes, d.free_bytes, d.free_percent))
        .unwrap_or((0, 0, 0.0));

    let on_os_disk = is_path_on_os_disk(&clean);
    let near_full = total_bytes > 0 && free_percent < NEAR_FULL_DEFAULT_THRESHOLD_PCT;
    let dev_id = path_dev_id(&clean);
    let mounted = find_mounted_info_for_path(snap, &clean);
    let is_external = !on_os_disk && mounted.is_some_and(|m| m.is_external);
    let filesystem_type = mounted.and_then(|m| m.filesystem_type.clone());
    let device_label = mounted.and_then(|m| m.label.clone());
    let device_path = mounted
        .map(|m| m.device_path.clone())
        .filter(|d| !d.is_empty());
    let grant_command = if selectable && !writable {
        Some(build_storage_grant_command(&clean))
    } else {
        None
    };

    StorageBrowseEntryDto {
        name,
        path: path_str,
        kind: kind.to_string(),
        writable,
        selectable,
        total_bytes,
        free_bytes,
        free_percent,
        on_os_disk,
        near_full,
        is_external,
        filesystem_type,
        device_label,
        device_path,
        dev_id,
        grant_command,
        label_key,
        label_params,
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

pub fn validate_new_folder_name(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 120
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(AppError::coded(
            StatusCode::BAD_REQUEST,
            ERR_STORAGE_FOLDER_NAME_INVALID,
            "Tên thư mục không hợp lệ",
        ));
    }
    Ok(trimmed.to_string())
}

pub fn create_storage_subfolder(
    parent_raw: &str,
    folder_raw: &str,
    expected_dev_id: Option<u64>,
) -> Result<CreateStorageDirOutcome, AppError> {
    let folder_name = validate_new_folder_name(folder_raw)?;
    let parent_valid = validate_no_traversal(parent_raw)?;
    if !parent_valid.is_absolute() {
        return Err(AppError::BadRequest(
            "Đường dẫn thư mục cha phải là đường dẫn tuyệt đối".into(),
        ));
    }
    let parent_norm_str = parent_valid.to_string_lossy().to_string();
    if is_forbidden_browse_path(&parent_norm_str) {
        return Err(AppError::Forbidden(
            "Không được phép tạo thư mục trong đường dẫn hệ thống nhạy cảm".into(),
        ));
    }
    if !parent_valid.is_dir() {
        return Err(AppError::coded_params(
            StatusCode::CONFLICT,
            ERR_STORAGE_DEVICE_DISCONNECTED,
            json!({ "path": parent_norm_str }),
            format!("Ổ lưu trữ hoặc thư mục '{parent_norm_str}' không còn tồn tại"),
        ));
    }

    let parent_clean = normalize_clean_path(&parent_valid);
    let parent_clean_str = parent_clean.to_string_lossy().to_string();
    if is_forbidden_browse_path(&parent_clean_str) {
        return Err(AppError::Forbidden(
            "Không được phép tạo thư mục trong đường dẫn hệ thống nhạy cảm".into(),
        ));
    }

    if let Some(exp_dev) = expected_dev_id
        && path_dev_id(&parent_clean) != Some(exp_dev)
    {
        return Err(AppError::coded_params(
            StatusCode::CONFLICT,
            ERR_STORAGE_DEVICE_DISCONNECTED,
            json!({ "path": parent_clean_str }),
            format!("Ổ lưu trữ tại '{parent_clean_str}' đã thay đổi hoặc bị rút ra"),
        ));
    }

    let target = parent_clean.join(&folder_name);
    if let Ok(meta) = fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        return Err(AppError::Forbidden(
            "Không được phép dùng liên kết tượng trưng (symlink) làm thư mục lưu trữ".into(),
        ));
    }
    let validated_target = validate_storage_grant_path(&target.to_string_lossy())?;

    let created = if matches!(fs::symlink_metadata(&validated_target), Ok(m) if m.is_dir()) {
        test_existing_dir_writable(&validated_target)
            .map_err(|e| map_permission_error(&validated_target, e))?;
        false
    } else {
        fs::create_dir(&validated_target)
            .map_err(|e| map_permission_error(&validated_target, e))?;
        if let Some(exp_dev) = expected_dev_id
            && path_dev_id(&validated_target) != Some(exp_dev)
        {
            let _ = fs::remove_dir(&validated_target);
            return Err(AppError::coded_params(
                StatusCode::CONFLICT,
                ERR_STORAGE_DEVICE_DISCONNECTED,
                json!({ "path": parent_clean_str }),
                format!("Ổ lưu trữ tại '{parent_clean_str}' đã thay đổi hoặc bị rút ra"),
            ));
        }
        if let Err(err) = test_existing_dir_writable(&validated_target) {
            let _ = fs::remove_dir(&validated_target);
            return Err(map_permission_error(&validated_target, err));
        }
        true
    };

    let snap = inspect_block_devices();
    let entry = entry_from_path(folder_name, &validated_target, "dir", None, None, &snap);
    Ok(CreateStorageDirOutcome { created, entry })
}

pub fn browse_storage_locations(
    data_dir: &Path,
    raw_path: Option<&str>,
) -> Result<StorageBrowseResponseDto, AppError> {
    let snap = inspect_block_devices();
    let mut suggested_roots = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_suggested =
        |name: String,
         p: PathBuf,
         kind: &str,
         label_key: Option<&'static str>,
         label_params: Option<Map<String, Value>>| {
            let clean = normalize_clean_path(&p);
            let key = canonical_comparable_key(&clean);
            if seen.insert(key) {
                suggested_roots.push(entry_from_path(
                    name,
                    &clean,
                    kind,
                    label_key,
                    label_params,
                    &snap,
                ));
            }
        };

    // Prioritize mounted non-OS external/data drives first so admins spot them immediately
    for m in &snap.mounted {
        if m.mount_point == "/"
            || m.mount_point.starts_with("/boot")
            || m.mount_point.starts_with("/proc")
            || m.mount_point.starts_with("/sys")
            || m.mount_point.starts_with("/dev")
            || m.mount_point.starts_with("/run")
            || m.mount_point.starts_with("/snap")
            || m.mount_point.starts_with("/var/lib/docker")
        {
            continue;
        }
        let title = match (&m.label, m.device_path.is_empty()) {
            (Some(lbl), _) => format!("{lbl} ({})", m.mount_point),
            (None, false) => format!("{} ({})", m.mount_point, m.device_path),
            (None, true) => m.mount_point.clone(),
        };
        push_suggested(title, PathBuf::from(&m.mount_point), "mount", None, None);
    }

    let default_rec = data_dir.join("recordings");
    push_suggested(
        "Default Recordings".to_string(),
        default_rec,
        "default",
        Some("storageSuggestedDefault"),
        None,
    );

    if Path::new("/var/lib/swatch/recordings").exists() {
        let mut params = Map::new();
        params.insert(
            "path".to_string(),
            Value::String("/var/lib/swatch/recordings".to_string()),
        );
        push_suggested(
            "SWatch System (/var/lib/swatch/recordings)".to_string(),
            PathBuf::from("/var/lib/swatch/recordings"),
            "default",
            Some("storageSuggestedSystem"),
            Some(params),
        );
    }

    for base in ["/mnt", "/media", "/data"] {
        let bp = Path::new(base);
        if bp.is_dir() {
            push_suggested(base.to_string(), bp.to_path_buf(), "root", None, None);
            if let Ok(entries) = fs::read_dir(bp) {
                for ent in entries.flatten().take(12) {
                    let ep = ent.path();
                    if ep.is_dir() {
                        let fname = ent.file_name().to_string_lossy().to_string();
                        push_suggested(format!("{base}/{fname}"), ep, "mount", None, None);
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
                    let mut params = Map::new();
                    params.insert("user".to_string(), Value::String(uname.clone()));
                    push_suggested(
                        format!("Home ({uname}/recordings)"),
                        ep.join("recordings"),
                        "home_suggested",
                        Some("storageSuggestedHome"),
                        Some(params),
                    );
                }
            }
        }
    }

    let mut current_path = None;
    let mut parent_path = None;
    let mut current_entry = None;
    let mut directories = Vec::new();

    if let Some(raw) = raw_path.map(str::trim).filter(|s| !s.is_empty()) {
        if is_forbidden_browse_path(raw) {
            return Err(AppError::Forbidden(
                "Không được phép duyệt thư mục hệ thống nhạy cảm".into(),
            ));
        }
        let valid = validate_no_traversal(raw)?;
        if !valid.is_absolute() {
            return Err(AppError::BadRequest(
                "Đường dẫn duyệt lưu trữ phải là đường dẫn tuyệt đối".into(),
            ));
        }
        let abs = normalize_clean_path(&valid);
        let abs_str = abs.to_string_lossy().to_string();

        if is_forbidden_browse_path(&abs_str) {
            return Err(AppError::Forbidden(
                "Không được phép duyệt thư mục hệ thống nhạy cảm".into(),
            ));
        }

        if !abs.exists() {
            return Err(AppError::coded_params(
                StatusCode::CONFLICT,
                ERR_STORAGE_DEVICE_DISCONNECTED,
                json!({ "path": abs_str }),
                format!("Ổ lưu trữ hoặc thư mục '{abs_str}' không còn tồn tại"),
            ));
        }

        current_path = Some(abs_str.clone());
        parent_path = abs.parent().map(|p| p.to_string_lossy().to_string());
        let cur_name = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| abs_str.clone());
        current_entry = Some(entry_from_path(cur_name, &abs, "dir", None, None, &snap));

        if abs.is_dir() {
            let mut subdirs: Vec<(String, PathBuf)> = fs::read_dir(&abs)
                .map_err(|e| map_permission_error(&abs, e))?
                .flatten()
                .filter_map(|ent| {
                    let ft = ent.file_type().ok()?;
                    if !ft.is_dir() || ft.is_symlink() {
                        return None;
                    }
                    let p = ent.path();
                    let name = ent.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') {
                        return None;
                    }
                    Some((name, p))
                })
                .collect();
            subdirs.sort_by_key(|a| a.0.to_lowercase());
            for (name, p) in subdirs.into_iter().take(150) {
                directories.push(entry_from_path(name, &p, "dir", None, None, &snap));
            }
        }
    }

    Ok(StorageBrowseResponseDto {
        current_path,
        parent_path,
        current_entry,
        suggested_roots,
        unmounted_devices: snap.unmounted_external,
        directories,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn mkdir_rejects_symlink_target_and_browse_rejects_relative_paths() {
        let dir = TempDir::new().unwrap();
        let parent = dir.path().join("storage_parent");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&parent).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, parent.join("linked")).unwrap();

        let err = create_storage_subfolder(&parent.to_string_lossy(), "linked", None).unwrap_err();
        assert!(matches!(err, AppError::Forbidden(_)));

        let browse_err = browse_storage_locations(dir.path(), Some("relative/path")).unwrap_err();
        assert!(matches!(browse_err, AppError::BadRequest(_)));

        // Direct test_existing_dir_writable must also reject a symlink via O_NOFOLLOW/O_DIRECTORY.
        let link_path = parent.join("linked");
        let link_err = test_existing_dir_writable(&link_path).unwrap_err();
        assert!(matches!(
            link_err.raw_os_error(),
            Some(libc::ELOOP | libc::ENOTDIR)
        ));
        assert!(matches!(
            map_permission_error(&link_path, link_err),
            AppError::Forbidden(_)
        ));
    }
}
