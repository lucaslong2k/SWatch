use rusqlite::{Connection, OptionalExtension, params};

use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::sha256_hex;
use crate::utils::time_formatter::unix_now_ms;

const MIGRATION_0001_SQL: &str = include_str!("../../migrations/0001_initial_schema.sql");
const MIGRATION_0002_SQL: &str =
    include_str!("../../migrations/0002_camera_onvif_events_toggle.sql");
const MIGRATION_0003_SQL: &str = include_str!("../../migrations/0003_ga_lifecycle_and_auth.sql");

struct Migration {
    version: i64,
    name: &'static str,
    sql: &'static str,
}

const MIGRATIONS: [Migration; 3] = [
    Migration {
        version: 1,
        name: "0001_initial_schema",
        sql: MIGRATION_0001_SQL,
    },
    Migration {
        version: 2,
        name: "0002_camera_onvif_events_toggle",
        sql: MIGRATION_0002_SQL,
    },
    Migration {
        version: 3,
        name: "0003_ga_lifecycle_and_auth",
        sql: MIGRATION_0003_SQL,
    },
];

pub const LATEST_SCHEMA_VERSION: i64 = 3;

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool, AppError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(names.iter().any(|c| c == column))
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<(), AppError> {
    if !column_exists(conn, table, column)? {
        conn.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {definition};"
        ))?;
    }
    Ok(())
}

fn apply_migration(conn: &Connection, migration: &Migration) -> Result<(), AppError> {
    match migration.version {
        1 => conn.execute_batch(migration.sql)?,
        2 => {
            if !column_exists(conn, "cameras", "onvif_events_enabled")? {
                conn.execute_batch(migration.sql)?;
            }
        }
        _ => {
            conn.execute_batch(migration.sql)?;
            add_column_if_missing(
                conn,
                "users",
                "must_change_password",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
            add_column_if_missing(
                conn,
                "users",
                "password_locked",
                "INTEGER NOT NULL DEFAULT 0",
            )?;
        }
    }
    Ok(())
}

pub fn current_schema_version(conn: &Connection) -> Result<i64, AppError> {
    let table_exists: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'schema_version'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)?;
    if !table_exists {
        return Ok(0);
    }
    Ok(conn
        .query_row("SELECT MAX(version) FROM schema_version", [], |r| {
            r.get::<_, Option<i64>>(0)
        })?
        .unwrap_or(0))
}

pub fn migrate_all(conn: &Connection) -> Result<i64, AppError> {
    conn.execute_batch(MIGRATION_0003_SQL)?;
    for migration in &MIGRATIONS {
        let checksum = sha256_hex(migration.sql.as_bytes());
        let recorded: Option<String> = conn
            .query_row(
                "SELECT checksum_sha256 FROM schema_version WHERE version = ?1",
                params![migration.version],
                |r| r.get(0),
            )
            .optional()?;
        match recorded {
            Some(existing) if existing == checksum => continue,
            Some(_) => {
                return Err(AppError::Internal(format!(
                    "Mã kiểm tra migration {} không khớp lịch sử schema_version",
                    migration.name
                )));
            }
            None => {
                apply_migration(conn, migration)?;
                conn.execute(
                    "INSERT INTO schema_version(version, name, applied_at_ms, checksum_sha256) VALUES(?1, ?2, ?3, ?4)",
                    params![migration.version, migration.name, unix_now_ms(), checksum],
                )?;
            }
        }
    }
    current_schema_version(conn)
}
