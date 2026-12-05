use std::path::{Path, PathBuf};

use crate::config::app_config::write_volume_meta;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::utils::api_response::AppError;
use crate::utils::path_validator::validate_volume_mount_path;
use crate::utils::time_formatter::unix_now_ms;

pub struct BoundRecordingsDir {
    pub new_mount: PathBuf,
    pub previous_mount: PathBuf,
}

pub async fn bind_default_recordings_dir(
    writer: &DbBatchWriter,
    db_uuid: &str,
    requested: &Path,
) -> Result<BoundRecordingsDir, AppError> {
    let new_mount = validate_volume_mount_path(&requested.to_string_lossy())?;
    let db_uuid = db_uuid.to_string();
    let mount = new_mount.clone();
    let now_ms = unix_now_ms();
    let previous: String = writer
        .exec_immediate(move |conn| {
            let (uuid, old_mount): (String, String) = conn.query_row(
                "SELECT uuid, mount_path FROM storage_volumes WHERE is_default = 1 LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            write_volume_meta(&mount, &uuid, &db_uuid, now_ms)?;
            conn.execute(
                "UPDATE storage_volumes SET mount_path = ?1 WHERE uuid = ?2",
                rusqlite::params![mount.to_string_lossy(), uuid],
            )?;
            Ok(old_mount)
        })
        .await?;
    Ok(BoundRecordingsDir {
        new_mount,
        previous_mount: PathBuf::from(previous),
    })
}
