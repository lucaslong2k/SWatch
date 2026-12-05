use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use http::{Method, StatusCode};
use rusqlite::OptionalExtension;
use serde_json::Value;

use crate::db::sqlite_pool::SqlitePool;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::create_local_cli_jwt;
use crate::utils::http_client::{MAX_RESPONSE_BODY_BYTES, send_http_request_raw};

use super::cli_readonly_db::open_readonly_pool_optional;

const DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);
const DAEMON_REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
const DAEMON_TOKEN_TTL_SECS: i64 = 300;

struct LocalDaemonAuth {
    port: u16,
    jwt: String,
}

fn try_build_local_daemon_auth(pool: &SqlitePool) -> Option<LocalDaemonAuth> {
    let (port, jwt_secret, admin_row): (u16, String, Option<(i64, String)>) = pool
        .read(|conn| {
            let setting = |key: &str| -> Result<Option<String>, AppError> {
                Ok(conn
                    .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?)
            };
            let port = setting("server_port")?
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(8080);
            let secret = setting("jwt_secret")?.unwrap_or_default();
            let admin = conn
                .query_row(
                    "SELECT id, username FROM users WHERE role = 'admin' AND is_active = 1 ORDER BY id ASC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok((port, secret, admin))
        })
        .ok()?;

    if jwt_secret.is_empty() {
        return None;
    }
    let (admin_id, admin_username) = admin_row?;
    TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        DAEMON_CONNECT_TIMEOUT,
    )
    .ok()?;
    let jwt = create_local_cli_jwt(
        &jwt_secret,
        admin_id,
        &admin_username,
        "admin",
        DAEMON_TOKEN_TTL_SECS,
    )
    .ok()?;
    Some(LocalDaemonAuth { port, jwt })
}

pub async fn try_local_daemon_json(
    data_dir: &Path,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<Option<(StatusCode, Value)>, AppError> {
    let auth = {
        let Some(pool) = open_readonly_pool_optional(data_dir)? else {
            return Ok(None);
        };
        let Some(auth) = try_build_local_daemon_auth(&pool) else {
            return Ok(None);
        };
        auth
    };
    let url = format!("http://127.0.0.1:{}{path}", auth.port);
    let mut headers = vec![("authorization".to_string(), format!("Bearer {}", auth.jwt))];
    let payload = match body {
        Some(v) => {
            headers.push(("content-type".to_string(), "application/json".to_string()));
            serde_json::to_vec(&v).unwrap_or_default()
        }
        None => Vec::new(),
    };

    let Ok(resp) = send_http_request_raw(
        method,
        &url,
        &headers,
        payload,
        DAEMON_REQUEST_TIMEOUT,
        MAX_RESPONSE_BODY_BYTES,
    )
    .await
    else {
        return Ok(None);
    };

    if resp.status == StatusCode::UNAUTHORIZED || resp.status == StatusCode::FORBIDDEN {
        return Ok(None);
    }

    let parsed: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    Ok(Some((resp.status, parsed)))
}

pub fn daemon_message(body: &Value, fallback: &str) -> String {
    body["message"].as_str().unwrap_or(fallback).to_string()
}
