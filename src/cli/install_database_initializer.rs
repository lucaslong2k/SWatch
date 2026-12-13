use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::admin_init_mode::AdminInitMode;
use crate::config::app_config::{bootstrap_system_with_mode, persist_server_port, persist_setting};
use crate::db::db_batch_writer::DbBatchWriter;
use crate::db::sqlite_pool::SqlitePool;
use crate::utils::path_remover::remove_path_if_exists;

use super::cli_exit_codes::CliError;
use super::install_recordings_dir::bind_default_recordings_dir;

pub struct DatabaseInitRequest<'a> {
    pub data_dir: &'a Path,
    pub port: u16,
    pub channel: &'a str,
    pub recordings_dir: Option<&'a Path>,
    pub admin_mode: AdminInitMode,
}

#[derive(Debug, Clone)]
pub struct DatabaseInitOutcome {
    pub admin_created: bool,
    pub admin_password: Option<String>,
    pub admin_locked: bool,
    pub default_volume_path: PathBuf,
    pub recordings_dir_ignored: bool,
}

pub async fn initialize_database(
    req: &DatabaseInitRequest<'_>,
) -> Result<DatabaseInitOutcome, CliError> {
    let pool = Arc::new(SqlitePool::open(req.data_dir)?);
    let writer = DbBatchWriter::start(pool.open_writer_conn()?);
    let outcome = initialize_with_writer(&pool, &writer, req).await;
    writer.shutdown().await;
    let _ = pool.checkpoint_truncate();
    outcome
}

async fn initialize_with_writer(
    pool: &SqlitePool,
    writer: &DbBatchWriter,
    req: &DatabaseInitRequest<'_>,
) -> Result<DatabaseInitOutcome, CliError> {
    let boot =
        bootstrap_system_with_mode(pool, writer, req.data_dir, req.port, req.admin_mode).await?;
    persist_server_port(writer, req.port).await?;
    persist_setting(writer, "update_channel", req.channel.to_string(), "string").await?;

    let mut default_volume_path = boot.default_volume_path.clone();
    let mut recordings_dir_ignored = false;
    if let Some(requested) = req.recordings_dir {
        if boot.admin_created {
            let bound = bind_default_recordings_dir(writer, &boot.db_uuid, requested).await?;
            let stale = bound
                .previous_mount
                .join(crate::config::app_config::VOLUME_META_FILENAME);
            remove_path_if_exists(&stale)?;
            let _ = std::fs::remove_dir(&bound.previous_mount);
            default_volume_path = bound.new_mount;
        } else {
            recordings_dir_ignored = true;
        }
    }
    Ok(DatabaseInitOutcome {
        admin_created: boot.admin_created,
        admin_password: boot.initial_admin_password,
        admin_locked: boot.admin_created && req.admin_mode.password_locked(),
        default_volume_path,
        recordings_dir_ignored,
    })
}
