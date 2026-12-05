use rusqlite::params;
use serde_json::Value;

use crate::db::db_batch_writer::DbBatchWriter;
use crate::utils::time_formatter::unix_now_ms;

/// Records an immutable audit entry into `audit_logs` via `DbBatchWriter`.
#[allow(clippy::too_many_arguments)]
pub fn log_audit_event(
    writer: &DbBatchWriter,
    user_id: Option<i64>,
    username: impl Into<String>,
    category: impl Into<String>,
    action: impl Into<String>,
    target_id: Option<String>,
    client_ip: impl Into<String>,
    details: Value,
) {
    let username = username.into();
    let category = category.into();
    let action = action.into();
    let client_ip = client_ip.into();
    let details_json = details.to_string();
    let created_at = unix_now_ms();

    writer.enqueue_batch(move |conn| {
        conn.execute(
            "INSERT INTO audit_logs(user_id, username, category, action, target_id, client_ip, details_json, created_at) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![user_id, username, category, action, target_id, client_ip, details_json, created_at],
        )?;
        Ok(())
    });
}
