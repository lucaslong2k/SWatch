use std::path::Path;

use crate::db::sqlite_pool::SqlitePool;
use crate::utils::api_response::AppError;

pub fn open_readonly_pool(data_dir: &Path) -> Result<SqlitePool, AppError> {
    SqlitePool::open_readonly(data_dir).map_err(|err| match err {
        AppError::NotFound(msg) => AppError::ServiceUnavailable(msg),
        other => other,
    })
}

pub fn open_readonly_pool_optional(data_dir: &Path) -> Result<Option<SqlitePool>, AppError> {
    match SqlitePool::open_readonly(data_dir) {
        Ok(pool) => Ok(Some(pool)),
        Err(AppError::NotFound(_)) => Ok(None),
        Err(other) => Err(other),
    }
}
