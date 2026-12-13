use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::utils::api_response::AppError;

const MAX_FAILED_ATTEMPTS: u32 = 5;
const WINDOW_SECS: u64 = 5 * 60;
const BLOCK_SECS: u64 = 15 * 60;
const MAX_RATE_LIMIT_ENTRIES: usize = 10_000;

#[derive(Debug, Clone)]
struct AttemptRecord {
    failures: u32,
    first_failure_at: Instant,
    blocked_until: Option<Instant>,
}

fn is_record_expired(rec: &AttemptRecord, now: Instant) -> bool {
    match rec.blocked_until {
        Some(until) => until <= now,
        None => now.duration_since(rec.first_failure_at) > Duration::from_secs(WINDOW_SECS),
    }
}

/// In-memory IP brute-force rate limiter keyed by resolved real client IP.
pub struct RateLimiter {
    records: Mutex<HashMap<String, AttemptRecord>>,
    max_entries: usize,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::with_max_entries(MAX_RATE_LIMIT_ENTRIES)
    }

    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            records: Mutex::new(HashMap::new()),
            max_entries: max_entries.max(1),
        }
    }

    fn prune_if_needed(map: &mut HashMap<String, AttemptRecord>, max_entries: usize, now: Instant) {
        if map.len() < max_entries {
            return;
        }
        map.retain(|_, rec| !is_record_expired(rec, now));
        while map.len() >= max_entries {
            let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, rec)| {
                    let actively_blocked = rec.blocked_until.is_some_and(|until| until > now);
                    (actively_blocked, rec.first_failure_at)
                })
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest_key);
        }
    }

    pub fn check_allowed(&self, client_ip: &str) -> Result<(), AppError> {
        let mut map = self
            .records
            .lock()
            .map_err(|_| AppError::Internal("RateLimiter mutex poisoned".into()))?;
        let now = Instant::now();
        if let Some(rec) = map.get(client_ip) {
            if let Some(until) = rec.blocked_until {
                if until > now {
                    let remain = until.duration_since(now).as_secs().max(1);
                    return Err(AppError::TooManyRequests(format!(
                        "Quá nhiều lần đăng nhập sai từ IP {client_ip}. Vui lòng thử lại sau {remain} giây"
                    )));
                }
                map.remove(client_ip);
            } else if is_record_expired(rec, now) {
                map.remove(client_ip);
            }
        }
        Ok(())
    }

    /// Records a failed attempt; returns `true` if this attempt triggered the 15-minute IP block.
    pub fn record_failure(&self, client_ip: &str) -> bool {
        let Ok(mut map) = self.records.lock() else {
            return false;
        };
        let now = Instant::now();
        if !map.contains_key(client_ip) {
            Self::prune_if_needed(&mut map, self.max_entries, now);
        }
        let entry = map
            .entry(client_ip.to_string())
            .or_insert_with(|| AttemptRecord {
                failures: 0,
                first_failure_at: now,
                blocked_until: None,
            });
        let active_block = entry.blocked_until.is_some_and(|until| now < until);
        if active_block {
            entry.failures = entry.failures.saturating_add(1);
            return true;
        }
        if entry.blocked_until.is_some()
            || now.duration_since(entry.first_failure_at) > Duration::from_secs(WINDOW_SECS)
        {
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

    pub fn len(&self) -> usize {
        self.records.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_bounds_memory_and_blocks_after_max_failures() {
        let rl = RateLimiter::with_max_entries(4);
        for i in 0..10 {
            rl.record_failure(&format!("192.168.1.{i}"));
        }
        assert!(rl.len() <= 4);

        for _ in 0..4 {
            assert!(!rl.record_failure("10.0.0.1"));
        }
        assert!(rl.record_failure("10.0.0.1"));
        assert!(rl.check_allowed("10.0.0.1").is_err());
        rl.clear("10.0.0.1");
        assert!(rl.check_allowed("10.0.0.1").is_ok());
    }

    #[test]
    fn rate_limiter_keeps_active_blocks_across_window_and_prefers_evicting_unblocked() {
        let rl = RateLimiter::with_max_entries(2);
        for _ in 0..MAX_FAILED_ATTEMPTS {
            rl.record_failure("10.0.0.99");
        }
        // Backdate first_failure_at past WINDOW_SECS while keeping blocked_until in the future.
        {
            let mut map = rl.records.lock().unwrap();
            let rec = map.get_mut("10.0.0.99").unwrap();
            rec.first_failure_at = Instant::now() - Duration::from_secs(WINDOW_SECS + 60);
        }
        assert!(rl.record_failure("10.0.0.99"));
        assert!(rl.check_allowed("10.0.0.99").is_err());

        // Inserting two unblocked IPs at capacity 2 must evict unblocked entries first, keeping 10.0.0.99 blocked.
        rl.record_failure("10.0.0.100");
        rl.record_failure("10.0.0.101");
        assert!(rl.check_allowed("10.0.0.99").is_err());
    }
}
