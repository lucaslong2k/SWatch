use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app_state::AppState;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::generate_api_key;
use crate::utils::time_formatter::unix_now_ms;

#[derive(Debug, Serialize)]
pub struct ApiKeyDto {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub key_prefix: String,
    pub role: String,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Serialize)]
pub struct CreatedApiKeyDto {
    pub key: ApiKeyDto,
    pub raw_token: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateApiKeyRequest {
    pub name: String,
    pub role: Option<String>,
    pub expires_at: Option<i64>,
}

pub fn list_api_keys(state: &AppState) -> Result<Vec<ApiKeyDto>, AppError> {
    state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, user_id, name, key_prefix, role, expires_at, last_used_at, created_at \
             FROM api_keys ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ApiKeyDto {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    name: r.get(2)?,
                    key_prefix: r.get(3)?,
                    role: r.get(4)?,
                    expires_at: r.get(5)?,
                    last_used_at: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

pub async fn create_api_key(
    state: &AppState,
    actor: &AuthUser,
    req: CreateApiKeyRequest,
) -> Result<CreatedApiKeyDto, AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::BadRequest(
            "Tên API Key không được để trống".into(),
        ));
    }
    let role = req.role.unwrap_or_else(|| "api_client".to_string());
    if !matches!(
        role.as_str(),
        "admin" | "operator" | "viewer" | "api_client"
    ) {
        return Err(AppError::BadRequest("Vai trò API Key không hợp lệ".into()));
    }

    let (raw_token, key_prefix, key_hash) = generate_api_key();
    let now_ms = unix_now_ms();
    let expires_at = req.expires_at;
    let owner_id = actor.user_id;
    let name_c = name.clone();
    let prefix_c = key_prefix.clone();
    let role_c = role.clone();

    let id = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO api_keys(user_id, name, key_prefix, key_hash, role, expires_at, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![owner_id, name_c, prefix_c, key_hash, role_c, expires_at, now_ms],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        actor.username.clone(),
        "user",
        "api_key_created",
        Some(id.to_string()),
        actor.client_ip.clone(),
        json!({ "name": name, "role": role }),
    );

    Ok(CreatedApiKeyDto {
        key: ApiKeyDto {
            id,
            user_id: owner_id,
            name,
            key_prefix,
            role,
            expires_at,
            last_used_at: None,
            created_at: now_ms,
        },
        raw_token,
    })
}

pub async fn delete_api_key(
    state: &AppState,
    actor: &AuthUser,
    key_id: i64,
) -> Result<(), AppError> {
    state
        .writer
        .exec_immediate(move |conn| {
            let deleted = conn.execute("DELETE FROM api_keys WHERE id = ?1", params![key_id])?;
            if deleted == 0 {
                return Err(AppError::NotFound("Không tìm thấy API Key".into()));
            }
            Ok(())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        actor.username.clone(),
        "user",
        "api_key_revoked",
        Some(key_id.to_string()),
        actor.client_ip.clone(),
        json!({}),
    );
    Ok(())
}
