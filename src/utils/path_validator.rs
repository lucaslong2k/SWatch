use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use super::api_response::AppError;

const FORBIDDEN_UNIX_SUBTREE_ROOTS: &[&str] = &[
    "bin", "boot", "dev", "etc", "lib", "lib32", "lib64", "libx32", "proc", "root", "run", "sbin",
    "sys", "usr",
];

const FORBIDDEN_UNIX_VAR_SUBTREES: &[&str] = &[
    "log", "run", "spool", "cache", "backups", "mail", "lock", "opt",
];

pub fn validate_no_traversal(raw: &str) -> Result<PathBuf, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        return Err(AppError::BadRequest("Đường dẫn không hợp lệ".into()));
    }
    let path = Path::new(trimmed);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(AppError::Forbidden(
            "Đường dẫn chứa '..' (Path Traversal)".into(),
        ));
    }
    Ok(path.components().collect())
}

pub fn normalize_clean_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other.as_os_str()),
        }
    }
    if clean.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        clean
    }
}

pub fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let mut suffix: Vec<OsString> = Vec::new();
    let mut cursor = path.to_path_buf();
    while !cursor.exists() {
        if let Some(name) = cursor.file_name() {
            suffix.push(name.to_os_string());
        } else {
            break;
        }
        if !cursor.pop() {
            break;
        }
    }
    let mut resolved = std::fs::canonicalize(&cursor).unwrap_or(cursor);
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    normalize_clean_path(&resolved)
}

pub fn canonical_comparable_key(path: &Path) -> String {
    let resolved = resolve_existing_prefix(path);
    let mut key = resolved.to_string_lossy().into_owned();
    while key.len() > 1 && key.ends_with('/') {
        key.pop();
    }
    key
}

fn check_forbidden_storage_path(abs: &Path) -> Result<(), AppError> {
    let normal_parts: Vec<String> = abs
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();

    if normal_parts.is_empty() {
        return Err(AppError::Forbidden(
            "Không được phép dùng thư mục gốc '/' làm vùng lưu trữ".into(),
        ));
    }

    let p0 = normal_parts[0].as_str();
    if FORBIDDEN_UNIX_SUBTREE_ROOTS.contains(&p0) {
        return Err(AppError::Forbidden(format!(
            "Không được phép dùng thư mục hệ thống '/{p0}' làm vùng lưu trữ"
        )));
    }

    if p0 == "var" {
        if normal_parts.len() == 1 {
            return Err(AppError::Forbidden(
                "Không được phép dùng trực tiếp '/var' làm vùng lưu trữ".into(),
            ));
        }
        let p1 = normal_parts[1].as_str();
        if FORBIDDEN_UNIX_VAR_SUBTREES.contains(&p1)
            || (normal_parts.len() == 2 && matches!(p1, "lib" | "tmp"))
        {
            return Err(AppError::Forbidden(format!(
                "Không được phép dùng thư mục hệ thống '/var/{p1}' làm vùng lưu trữ (dùng '/var/lib/swatch/...' hoặc ổ đĩa ngoài)"
            )));
        }
    }

    if p0 == "home" {
        if normal_parts.len() <= 2 {
            return Err(AppError::Forbidden(
                "Không được phép cấp quyền trực tiếp lên '/home' hoặc '/home/<user>'. Hãy chỉ định thư mục con cụ thể (VD: /home/<user>/recordings).".into(),
            ));
        }
        if normal_parts[2].starts_with('.') && normal_parts[2] != ".swatch_volume_meta" {
            return Err(AppError::Forbidden(
                "Không được phép dùng thư mục ẩn hệ thống/cấu hình trong /home/<user>/.* làm vùng lưu trữ".into(),
            ));
        }
    }

    if matches!(p0, "mnt" | "media" | "tmp" | "opt" | "srv") && normal_parts.len() == 1 {
        return Err(AppError::Forbidden(format!(
            "Vui lòng chỉ định thư mục con cụ thể bên trong '/{p0}' (VD: /{p0}/swatch-recordings)"
        )));
    }

    Ok(())
}

pub fn validate_storage_grant_path(raw: &str) -> Result<PathBuf, AppError> {
    let normalized = validate_no_traversal(raw)?;
    if !normalized.is_absolute() {
        return Err(AppError::BadRequest(
            "Đường dẫn lưu trữ phải là đường dẫn tuyệt đối (VD: /mnt/hdd1/recordings hoặc /home/<user>/recordings)".into(),
        ));
    }
    let resolved = resolve_existing_prefix(&normalized);
    check_forbidden_storage_path(&resolved)?;
    Ok(resolved)
}

pub fn validate_volume_mount_path(raw: &str) -> Result<PathBuf, AppError> {
    let normalized = validate_no_traversal(raw)?;
    let joined = if normalized.is_absolute() {
        normalized
    } else {
        std::env::current_dir()
            .map_err(|e| AppError::Internal(e.to_string()))?
            .join(normalized)
    };
    let resolved = resolve_existing_prefix(&joined);
    check_forbidden_storage_path(&resolved)?;
    Ok(resolved)
}

pub fn resolve_inside_base(base_dir: &Path, relative_path: &str) -> Result<PathBuf, AppError> {
    let rel = Path::new(relative_path);
    if relative_path.is_empty() || relative_path.contains('\0') || rel.is_absolute() {
        return Err(AppError::Forbidden(
            "Đường dẫn tương đối không hợp lệ".into(),
        ));
    }
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AppError::Forbidden(
                    "Đường dẫn chứa thành phần không hợp lệ".into(),
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(AppError::BadRequest("Đường dẫn tệp trống".into()));
    }
    Ok(base_dir.join(clean))
}
