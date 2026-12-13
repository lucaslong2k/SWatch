use std::collections::HashMap;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{random_hex, sha256_bytes};
use crate::utils::time_formatter::unix_now_ms;

pub const STREAM_TICKET_TTL_MS: i64 = 30_000;
pub const STREAM_TICKET_TTL_SECS: i64 = 30;
pub const MAX_PENDING_STREAM_TICKETS: usize = 4_096;

#[derive(Debug, Clone, Deserialize, Default)]
pub struct CreateStreamTicketRequest {
    pub scope_path_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StreamTicketResponseDto {
    pub ticket: String,
    pub expires_in_secs: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct StreamTicketEntry {
    pub user_id: i64,
    pub username: String,
    pub role: String,
    pub api_key_id: Option<i64>,
    pub scope_path_prefix: Option<String>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

pub struct StreamTicketService {
    entries: RwLock<HashMap<[u8; 32], StreamTicketEntry>>,
    max_entries: usize,
}

impl Default for StreamTicketService {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamTicketService {
    pub fn new() -> Self {
        Self::with_max_entries(MAX_PENDING_STREAM_TICKETS)
    }

    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            max_entries: max_entries.max(1),
        }
    }

    pub fn issue_ticket(
        &self,
        user_id: i64,
        username: &str,
        role: &str,
        api_key_id: Option<i64>,
        scope_path_prefix: Option<String>,
    ) -> Result<(String, i64), AppError> {
        self.issue_ticket_at(
            user_id,
            username,
            role,
            api_key_id,
            scope_path_prefix,
            unix_now_ms(),
        )
    }

    pub fn issue_ticket_at(
        &self,
        user_id: i64,
        username: &str,
        role: &str,
        api_key_id: Option<i64>,
        scope_path_prefix: Option<String>,
        now_ms: i64,
    ) -> Result<(String, i64), AppError> {
        if user_id <= 0 {
            return Err(AppError::Unauthorized(
                "Định danh người dùng không hợp lệ".into(),
            ));
        }
        if !matches!(role, "admin" | "operator" | "viewer" | "api_client") {
            return Err(AppError::Forbidden(
                "Vai trò người dùng không hợp lệ".into(),
            ));
        }
        let normalized_scope = normalize_scope_prefix(scope_path_prefix)?;

        let mut map = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.retain(|_, entry| now_ms <= entry.expires_at_ms);

        if map.len() >= self.max_entries {
            return Err(AppError::TooManyRequests(
                "Đã đạt giới hạn vé truy cập luồng đang chờ".into(),
            ));
        }

        let raw_token = random_hex(32);
        let hash = sha256_bytes(raw_token.as_bytes());
        let expires_at_ms = now_ms.saturating_add(STREAM_TICKET_TTL_MS);
        map.insert(
            hash,
            StreamTicketEntry {
                user_id,
                username: username.to_string(),
                role: role.to_string(),
                api_key_id,
                scope_path_prefix: normalized_scope,
                created_at_ms: now_ms,
                expires_at_ms,
            },
        );
        Ok((raw_token, expires_at_ms))
    }

    pub fn consume_ticket(&self, raw: &str, request_path: &str) -> Option<StreamTicketEntry> {
        self.consume_ticket_at(raw, request_path, unix_now_ms())
    }

    pub fn consume_ticket_at(
        &self,
        raw: &str,
        request_path: &str,
        now_ms: i64,
    ) -> Option<StreamTicketEntry> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let hash = sha256_bytes(trimmed.as_bytes());
        let entry = {
            let mut map = self
                .entries
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.remove(&hash)?
        };
        if now_ms > entry.expires_at_ms {
            return None;
        }
        if let Some(ref prefix) = entry.scope_path_prefix
            && !scope_matches(prefix, request_path)
        {
            return None;
        }
        Some(entry)
    }

    pub fn prune_expired(&self) -> usize {
        self.prune_expired_at(unix_now_ms())
    }

    pub fn prune_expired_at(&self, now_ms: i64) -> usize {
        let mut map = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = map.len();
        map.retain(|_, entry| now_ms <= entry.expires_at_ms);
        before.saturating_sub(map.len())
    }

    pub fn pending_count(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

fn normalize_scope_prefix(scope: Option<String>) -> Result<Option<String>, AppError> {
    let Some(raw) = scope else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.starts_with('/')
        || trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\r')
        || trimmed.contains('\n')
    {
        return Err(AppError::BadRequest(
            "scope_path_prefix phải bắt đầu bằng '/' và không chứa ký tự không hợp lệ".into(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn scope_matches(prefix: &str, request_path: &str) -> bool {
    if prefix.ends_with('/') {
        request_path.starts_with(prefix)
    } else {
        request_path == prefix || request_path.starts_with(&format!("{prefix}/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_client_can_issue_and_consume_scoped_ticket() {
        let svc = StreamTicketService::new();
        let (ticket, _) = svc
            .issue_ticket_at(
                7,
                "mobile_user",
                "api_client",
                Some(3),
                Some("/api/v1/streams/12".to_string()),
                1_000,
            )
            .unwrap();
        assert!(
            svc.consume_ticket_at(&ticket, "/api/v1/streams/99/mse", 2_000)
                .is_none()
        );
        let (ticket2, _) = svc
            .issue_ticket_at(
                7,
                "mobile_user",
                "api_client",
                Some(3),
                Some("/api/v1/streams/12".to_string()),
                1_000,
            )
            .unwrap();
        let entry = svc
            .consume_ticket_at(&ticket2, "/api/v1/streams/12/mse", 2_000)
            .unwrap();
        assert_eq!(entry.role, "api_client");
        assert_eq!(entry.api_key_id, Some(3));
        assert!(
            svc.consume_ticket_at(&ticket2, "/api/v1/streams/12/mse", 2_000)
                .is_none()
        );
    }
}
