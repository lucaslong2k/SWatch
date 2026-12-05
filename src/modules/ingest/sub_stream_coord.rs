use std::sync::Arc;

use portable_atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

/// Cooldown window (10 minutes) before retrying secondary RTSP sessions (`sub` or MJPEG snapshot)
/// after a single-session camera rejects a concurrent session while primary ingest is online.
pub const SUB_UNAVAILABLE_COOLDOWN_MS: i64 = 600_000;

#[derive(Debug, Default)]
pub struct SubStreamCoord {
    pub sub_rtsps_active: AtomicUsize,
    pub primary_online: AtomicBool,
    pub sub_unavailable_until_ms: AtomicI64,
}

pub struct SubRtspActiveGuard {
    coord: Arc<SubStreamCoord>,
}

impl SubRtspActiveGuard {
    pub fn acquire(coord: Arc<SubStreamCoord>) -> Self {
        coord.sub_rtsps_active.fetch_add(1, Ordering::Relaxed);
        Self { coord }
    }
}

impl Drop for SubRtspActiveGuard {
    fn drop(&mut self) {
        self.coord.sub_rtsps_active.fetch_sub(1, Ordering::Relaxed);
    }
}
