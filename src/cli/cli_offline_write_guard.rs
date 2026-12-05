use std::path::Path;
use std::sync::Arc;

use crate::db::sqlite_pool::SqlitePool;
use crate::utils::api_response::AppError;

use super::cli_exit_codes::{CliError, EXIT_LOCK_BUSY};
use super::single_instance_guard::{FileLockGuard, acquire_lifecycle_lock, is_daemon_lock_held};

pub struct OfflineWriteSession {
    pub pool: Arc<SqlitePool>,
    _guard: FileLockGuard,
}

fn cli_to_app_error(err: CliError) -> AppError {
    if err.code == EXIT_LOCK_BUSY {
        AppError::LockBusy(err.message)
    } else {
        AppError::Internal(err.message)
    }
}

pub fn acquire_lifecycle_guard(data_dir: &Path) -> Result<FileLockGuard, AppError> {
    acquire_lifecycle_lock(data_dir).map_err(cli_to_app_error)
}

pub fn acquire_offline_write_guard(data_dir: &Path) -> Result<FileLockGuard, AppError> {
    let guard = acquire_lifecycle_guard(data_dir)?;
    if is_daemon_lock_held(data_dir) {
        return Err(AppError::LockBusy(
            "Dịch vụ SWatch đang chạy và giữ khóa cơ sở dữ liệu; hãy dừng dịch vụ trước (sudo sw service stop) hoặc dùng API cục bộ."
                .to_string(),
        ));
    }
    Ok(guard)
}

pub fn open_offline_write_session(data_dir: &Path) -> Result<OfflineWriteSession, AppError> {
    let guard = acquire_offline_write_guard(data_dir)?;
    let pool = Arc::new(SqlitePool::open(data_dir)?);
    Ok(OfflineWriteSession {
        pool,
        _guard: guard,
    })
}
