use std::path::Path;
use std::sync::Arc;

use portable_atomic::{AtomicUsize, Ordering};

use crate::app_state::AppState;
use crate::modules::storage::storage_pool::{DiskSpaceStats, query_disk_space};
use crate::utils::api_response::AppError;

use super::update_manifest::parse_semver3;
use super::update_scheduler::{DeferDecision, UpdateScheduler};

const DEFAULT_SAFETY_MIN_FREE_PERCENT: f64 = 10.0;

pub struct ActiveTaskGuard {
    counter: Arc<AtomicUsize>,
}

impl ActiveTaskGuard {
    pub fn acquire(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self { counter }
    }
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyGateVerdict {
    Allow,
    AllowBypassAfter24h {
        reason: String,
    },
    Defer {
        reason: String,
        first_deferred_at_ms: i64,
        next_retry_at_ms: i64,
    },
    MajorBlockedManualOnly,
}

pub fn has_sufficient_disk_space(
    disk: &DiskSpaceStats,
    download_size_bytes: u64,
    min_free_percent: f64,
    reserved_free_bytes: u64,
) -> Result<(), AppError> {
    let needed = download_size_bytes.saturating_mul(2);
    if disk.free_bytes < needed {
        return Err(AppError::ServiceUnavailable(format!(
            "Không đủ dung lượng đĩa cho cập nhật: trống {} B, cần tối thiểu {} B (2 × kích thước gói)",
            disk.free_bytes, needed
        )));
    }
    let remaining = disk.free_bytes.saturating_sub(needed);
    let remaining_pct = if disk.total_bytes > 0 {
        (remaining as f64 / disk.total_bytes as f64) * 100.0
    } else {
        100.0
    };
    if remaining < reserved_free_bytes || remaining_pct < min_free_percent {
        return Err(AppError::ServiceUnavailable(format!(
            "Tải bản cập nhật sẽ chạm sàn an toàn đĩa OS Disk Safety Floor (còn lại {:.1}% / {} B, ngưỡng {:.1}% / {} B)",
            remaining_pct, remaining, min_free_percent, reserved_free_bytes
        )));
    }
    Ok(())
}

pub fn check_disk_headroom_for_update(
    state: &AppState,
    download_size_bytes: u64,
) -> Result<(), AppError> {
    let (min_free_pct, reserved_bytes) = state
        .pool
        .read(|conn| {
            let row = conn.query_row(
                "SELECT COALESCE(MAX(min_free_percent), ?1), COALESCE(MAX(reserved_free_bytes), 0) FROM storage_volumes",
                [DEFAULT_SAFETY_MIN_FREE_PERCENT],
                |r| Ok((r.get::<_, f64>(0)?, r.get::<_, i64>(1)?)),
            )?;
            Ok((row.0, row.1.max(0) as u64))
        })
        .unwrap_or((DEFAULT_SAFETY_MIN_FREE_PERCENT, 0));
    let disk = query_disk_space(&state.data_dir)?;
    has_sufficient_disk_space(&disk, download_size_bytes, min_free_pct, reserved_bytes)
}

pub fn is_major_upgrade(current_version: &str, target_version: &str) -> bool {
    match (
        parse_semver3(current_version),
        parse_semver3(target_version),
    ) {
        (Some(cur), Some(target)) => target.0 > cur.0,
        _ => false,
    }
}

pub async fn detect_busy_reason(state: &AppState, now_ms: i64) -> Option<String> {
    let active_jobs = state.active_export_or_upload_tasks.load(Ordering::Relaxed);
    if active_jobs > 0 {
        return Some(format!(
            "Đang có {active_jobs} tác vụ xuất video hoặc đồng bộ S3 hoạt động"
        ));
    }
    let hubs = state.media_hubs.lock().await;
    let active_event_cams: Vec<i64> = hubs
        .iter()
        .filter_map(|(&cid, hub)| hub.is_event_recording_active(now_ms).then_some(cid))
        .collect();
    if !active_event_cams.is_empty() {
        return Some(format!(
            "Đang ghi sự kiện (events_only) trên {} camera",
            active_event_cams.len()
        ));
    }
    None
}

pub async fn evaluate_apply_gate(
    state: &AppState,
    current_version: &str,
    target_version: &str,
    now_ms: i64,
    first_deferred_at_ms: Option<i64>,
    allow_major: bool,
) -> ApplyGateVerdict {
    if !allow_major && is_major_upgrade(current_version, target_version) {
        return ApplyGateVerdict::MajorBlockedManualOnly;
    }
    let Some(busy_reason) = detect_busy_reason(state, now_ms).await else {
        return ApplyGateVerdict::Allow;
    };
    match UpdateScheduler::evaluate_deferral(now_ms, first_deferred_at_ms) {
        DeferDecision::Defer {
            first_deferred_at_ms,
            next_retry_at_ms,
        } => ApplyGateVerdict::Defer {
            reason: busy_reason,
            first_deferred_at_ms,
            next_retry_at_ms,
        },
        DeferDecision::ForceBypassAfter24h { elapsed_ms } => {
            ApplyGateVerdict::AllowBypassAfter24h {
                reason: format!(
                    "Vượt trần hoãn 24 giờ ({} phút), buộc áp dụng bản vá dù bận: {busy_reason}",
                    elapsed_ms / 60_000
                ),
            }
        }
    }
}

pub fn ensure_staged_inside_dir(
    data_dir: &Path,
    candidate: &Path,
) -> Result<std::path::PathBuf, AppError> {
    let staged_root = super::update_state_store::staged_dir(data_dir);
    let canonical_root = std::fs::canonicalize(&staged_root).map_err(|e| {
        AppError::BadRequest(format!(
            "Thư mục staged không hợp lệ {}: {e}",
            staged_root.display()
        ))
    })?;
    let sym_meta = std::fs::symlink_metadata(candidate).map_err(|e| {
        AppError::BadRequest(format!(
            "Không tìm thấy tệp cập nhật staged {}: {e}",
            candidate.display()
        ))
    })?;
    if sym_meta.file_type().is_symlink() {
        return Err(AppError::Forbidden(
            "Từ chối áp dụng: tệp cập nhật staged không được là liên kết tượng trưng (symlink)"
                .into(),
        ));
    }
    let canonical_bin = std::fs::canonicalize(candidate).map_err(|e| {
        AppError::BadRequest(format!(
            "Không tìm thấy tệp cập nhật staged {}: {e}",
            candidate.display()
        ))
    })?;
    if !canonical_bin.starts_with(&canonical_root) || !canonical_bin.is_file() {
        return Err(AppError::Forbidden(
            "Từ chối áp dụng: đường dẫn tệp cập nhật nằm ngoài thư mục staged cho phép".into(),
        ));
    }
    Ok(canonical_bin)
}
