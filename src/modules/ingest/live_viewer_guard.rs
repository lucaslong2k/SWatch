use std::sync::Arc;

use portable_atomic::{AtomicI64, AtomicU64, Ordering};

use crate::utils::time_formatter::unix_now_ms;

pub struct LiveViewerGuard {
    count: Arc<AtomicU64>,
    last_at_ms: Arc<AtomicI64>,
}

impl LiveViewerGuard {
    pub fn new(count: Arc<AtomicU64>, last_at_ms: Arc<AtomicI64>) -> Self {
        Self { count, last_at_ms }
    }
}

impl Drop for LiveViewerGuard {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::Relaxed);
        self.last_at_ms.store(unix_now_ms(), Ordering::Relaxed);
    }
}
