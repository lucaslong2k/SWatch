use std::path::Path;

use serde::Serialize;

use crate::config::app_config::read_volume_meta;
use crate::utils::api_response::AppError;

#[derive(Debug, Clone, Serialize)]
pub struct DiskSpaceStats {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub free_percent: f64,
}

#[derive(Debug, Clone)]
pub struct VolumeCheckStatus {
    pub mount_accessible: bool,
    pub meta_valid: bool,
    pub disk: DiskSpaceStats,
    pub safety_floor_reached: bool,
}

pub fn query_disk_space(path: &Path) -> Result<DiskSpaceStats, AppError> {
    let probe_path = if path.exists() {
        path.to_path_buf()
    } else if let Some(parent) = path.parent() {
        parent.to_path_buf()
    } else {
        Path::new("/").to_path_buf()
    };
    query_disk_space_unix(&probe_path)
}

fn query_disk_space_unix(probe_path: &Path) -> Result<DiskSpaceStats, AppError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(probe_path.as_os_str().as_bytes())
        .map_err(|_| AppError::BadRequest("Đường dẫn ổ đĩa không hợp lệ".into()))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(AppError::Internal(format!(
            "Không đọc được dung lượng phân vùng {:?}: {}",
            probe_path,
            std::io::Error::last_os_error()
        )));
    }

    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    let total_bytes = (stat.f_blocks as u64).saturating_mul(frsize);
    let free_bytes = (stat.f_bavail as u64).saturating_mul(frsize);
    Ok(finalize_disk_stats(total_bytes, free_bytes))
}

fn finalize_disk_stats(total_bytes: u64, free_bytes: u64) -> DiskSpaceStats {
    let used_bytes = total_bytes.saturating_sub(free_bytes);
    let free_percent = if total_bytes > 0 {
        (free_bytes as f64 / total_bytes as f64) * 100.0
    } else {
        0.0
    };
    DiskSpaceStats {
        total_bytes,
        free_bytes,
        used_bytes,
        free_percent,
    }
}

pub fn probe_mount_dev_id(mount_path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(mount_path).ok().map(|m| m.dev())
    }
    #[cfg(not(unix))]
    {
        mount_path.exists().then_some(0)
    }
}

pub fn check_volume_health(
    mount_path: &Path,
    expected_volume_uuid: &str,
    expected_db_uuid: &str,
    min_free_percent: f64,
    reserved_free_bytes: u64,
) -> Result<VolumeCheckStatus, AppError> {
    if !mount_path.exists() {
        return Ok(VolumeCheckStatus {
            mount_accessible: false,
            meta_valid: false,
            disk: DiskSpaceStats {
                total_bytes: 0,
                free_bytes: 0,
                used_bytes: 0,
                free_percent: 0.0,
            },
            safety_floor_reached: false,
        });
    }

    let meta_valid = read_volume_meta(mount_path)
        .map(|m| m.volume_uuid == expected_volume_uuid && m.db_uuid == expected_db_uuid)
        .unwrap_or(false);

    match query_disk_space(mount_path) {
        Ok(disk) => {
            let safety_floor_reached =
                disk.free_percent < min_free_percent || disk.free_bytes < reserved_free_bytes;

            Ok(VolumeCheckStatus {
                mount_accessible: true,
                meta_valid,
                disk,
                safety_floor_reached,
            })
        }
        Err(_) => Ok(VolumeCheckStatus {
            mount_accessible: false,
            meta_valid: false,
            disk: DiskSpaceStats {
                total_bytes: 0,
                free_bytes: 0,
                used_bytes: 0,
                free_percent: 0.0,
            },
            safety_floor_reached: false,
        }),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::{check_volume_health, probe_mount_dev_id};
    use crate::config::app_config::write_volume_meta;

    #[test]
    fn volume_health_detects_missing_mount_and_valid_meta() {
        let dir = TempDir::new().unwrap();
        assert!(probe_mount_dev_id(dir.path()).is_some());
        assert!(probe_mount_dev_id(&dir.path().join("nonexistent")).is_none());

        let missing =
            check_volume_health(&dir.path().join("nonexistent"), "vol-1", "db-1", 10.0, 0).unwrap();
        assert!(!missing.mount_accessible);
        assert!(!missing.meta_valid);

        write_volume_meta(dir.path(), "vol-1", "db-1", 1).unwrap();

        let healthy = check_volume_health(dir.path(), "vol-1", "db-1", 0.0, 0).unwrap();
        assert!(healthy.mount_accessible);
        assert!(healthy.meta_valid);
        assert!(!healthy.safety_floor_reached);

        let floor_hit = check_volume_health(dir.path(), "vol-1", "db-1", 100.0, 0).unwrap();
        assert!(floor_hit.safety_floor_reached);
    }
}
