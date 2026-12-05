use std::io::{self, BufRead};
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;

use crate::utils::api_response::AppError;
use crate::utils::cli_table::format_table;

use super::cli_json_output::{render_json, render_json_list};
use super::cli_readonly_db::open_readonly_pool;
use super::cli_runner::run_reset_password_command;

#[derive(Debug, Clone, Serialize)]
pub struct CliUserRow {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub is_active: bool,
    pub must_change_password: bool,
    pub password_locked: bool,
}

fn users_has_column(conn: &Connection, column: &str) -> Result<bool, AppError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('users') WHERE name = ?1",
        [column],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

pub fn query_user_rows(data_dir: &Path) -> Result<Vec<CliUserRow>, AppError> {
    let pool = open_readonly_pool(data_dir)?;
    pool.read(|conn| {
        let must_change = if users_has_column(conn, "must_change_password")? {
            "must_change_password"
        } else {
            "0"
        };
        let locked = if users_has_column(conn, "password_locked")? {
            "password_locked"
        } else {
            "0"
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT id, username, role, is_active, {must_change}, {locked} FROM users ORDER BY id ASC"
        ))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CliUserRow {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    role: r.get(2)?,
                    is_active: r.get::<_, i64>(3)? == 1,
                    must_change_password: r.get::<_, i64>(4)? != 0,
                    password_locked: r.get::<_, i64>(5)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

pub fn run_user_ls_command(data_dir: &Path, json_output: bool) -> Result<String, AppError> {
    let rows = query_user_rows(data_dir)?;
    if json_output {
        return render_json_list("users", &rows);
    }
    if rows.is_empty() {
        return Ok(
            "Chưa có tài khoản nào (hãy chạy `swatch start` để tạo admin mặc định).\n".to_string(),
        );
    }
    let table_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|u| {
            vec![
                u.id.to_string(),
                u.username.clone(),
                u.role.clone(),
                u.is_active.to_string(),
                u.must_change_password.to_string(),
                u.password_locked.to_string(),
            ]
        })
        .collect();
    Ok(format_table(
        &["ID", "USER", "ROLE", "ACTIVE", "MUST_CHANGE", "LOCKED"],
        &table_rows,
    ))
}

fn read_password_from_stdin() -> Result<String, AppError> {
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| AppError::BadRequest(format!("Không đọc được mật khẩu từ stdin: {e}")))?;
    let password = line.trim_end_matches(['\r', '\n']).to_string();
    if password.is_empty() {
        return Err(AppError::BadRequest(
            "Mật khẩu đọc từ stdin đang trống".to_string(),
        ));
    }
    Ok(password)
}

pub async fn run_passwd_command(
    data_dir: &Path,
    username: &str,
    password: Option<String>,
    from_stdin: bool,
    json_output: bool,
) -> Result<String, AppError> {
    let supplied = if from_stdin {
        Some(read_password_from_stdin()?)
    } else {
        password
    };
    let generated = supplied.is_none();
    let final_password = run_reset_password_command(data_dir, username, supplied).await?;
    if json_output {
        let mut payload = json!({
            "username": username,
            "password_generated": generated,
            "must_change_password_cleared": true,
            "password_locked_cleared": true,
        });
        if generated {
            payload["password"] = json!(final_password);
        }
        return render_json(&payload);
    }
    Ok(if generated {
        format!("Đã đặt lại mật khẩu cho '{username}'. Mật khẩu mới: {final_password}\n")
    } else {
        format!("Đã đặt lại mật khẩu cho '{username}' và mở khóa đăng nhập.\n")
    })
}
