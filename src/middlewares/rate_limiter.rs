use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::utils::api_response::AppError;

const MAX_FAILED_ATTEMPTS: u32 = 5;
const WINDOW_SECS: u64 = 5 * 60;
const BLOCK_SECS: u64 = 15 * 60;

#[derive(Debug, Clone)]
struct AttemptRecord {
    failures: u32,
    first_failure_at: Instant,
    blocked_until: Option<Instant>,
}

/// In-memory IP brute-force rate limiter keyed by resolved real client IP.
pub struct RateLimiter {
    records: Mutex<HashMap<String, AttemptRecord>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            records: Mutex::new(HashMap::new()),
        }
    }

    pub fn check_allowed(&self, client_ip: &str) -> Result<(), AppError> {
        let mut map = self
            .records
            .lock()
            .map_err(|_| AppError::Internal("RateLimiter mutex poisoned".into()))?;
        let now = Instant::now();
        if let Some(rec) = map.get(client_ip)
            && let Some(until) = rec.blocked_until
        {
            if until > now {
                let remain = until.duration_since(now).as_secs().max(1);
                return Err(AppError::TooManyRequests(format!(
                    "Quá nhiều lần đăng nhập sai từ IP {client_ip}. Vui lòng thử lại sau {remain} giây"
                )));
            }
            map.remove(client_ip);
        }
        Ok(())
    }

    /// Records a failed attempt; returns `true` if this attempt triggered the 15-minute IP block.
    pub fn record_failure(&self, client_ip: &str) -> bool {
        let Ok(mut map) = self.records.lock() else {
            return false;
        };
        let now = Instant::now();
        let entry = map
            .entry(client_ip.to_string())
            .or_insert_with(|| AttemptRecord {
                failures: 0,
                first_failure_at: now,
                blocked_until: None,
            });
        if now.duration_since(entry.first_failure_at) > Duration::from_secs(WINDOW_SECS) {
            entry.failures = 0;
            entry.first_failure_at = now;
            entry.blocked_until = None;
        }
        entry.failures += 1;
        if entry.failures >= MAX_FAILED_ATTEMPTS {
            entry.blocked_until = Some(now + Duration::from_secs(BLOCK_SECS));
            return true;
        }
        false
    }

    pub fn clear(&self, client_ip: &str) {
        if let Ok(mut map) = self.records.lock() {
            map.remove(client_ip);
        }
    }
}
