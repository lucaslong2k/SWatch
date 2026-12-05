use std::collections::VecDeque;
use std::sync::Arc;

use crate::config::hardware_profile::HardwareProfile;

use super::media_packet::{MediaPacket, PacketTrack};

const DEFAULT_MIN_GOPS: usize = 2;

/// Independent OS OOM protection brake: whenever host free RAM drops below 10.0%,
/// shrink pre-record buffers down to at most 1 complete GOP regardless of user budget %.
pub const OS_LOW_FREE_RAM_BRAKE_PCT: f64 = 10.0;

/// Safe per-camera floor (4 MiB) so a single high-bitrate 2K/4K GOP never thrashes.
pub const MIN_PRERECORD_BUDGET_BYTES: usize = 4 * 1024 * 1024;

/// Safe per-camera ceiling (1024 MiB, safely representable in 32-bit `usize` on `armv7`).
pub const MAX_PRERECORD_BUDGET_BYTES: usize = 1024 * 1024 * 1024;

/// Computes the dynamic per-camera byte budget for `events_only` pre-record buffers:
/// `budget_bytes = (ram_total_bytes * pct / 100) / active_events_only_cams.max(1)`
/// clamped within `[MIN_PRERECORD_BUDGET_BYTES, MAX_PRERECORD_BUDGET_BYTES]`.
pub fn compute_prerecord_budget_bytes(
    ram_total_mb: u64,
    ram_limit_pct: u8,
    active_events_only_cams: usize,
) -> usize {
    let pct = u64::from(ram_limit_pct.clamp(5, 80));
    let ram_total_bytes = ram_total_mb.max(128).saturating_mul(1024 * 1024);
    let per_cam =
        (ram_total_bytes.saturating_mul(pct) / 100) / (active_events_only_cams.max(1) as u64);
    per_cam.clamp(
        MIN_PRERECORD_BUDGET_BYTES as u64,
        MAX_PRERECORD_BUDGET_BYTES as u64,
    ) as usize
}

/// Duration & GOP-based RAM Pre-Record Ring Buffer.
/// - In `events_only` storage mode (`max_complete_gops = None`): retains complete GOPs starting on
///   a Video Keyframe (`prerecord_secs` 2..=60s, >= 2 complete GOPs) bounded by the intuitive
///   dynamic RAM budget (`prerecord_ram_limit_pct` % of total host RAM divided by active
///   `events_only` cameras) plus an independent OS OOM brake when `host_free_ram_pct < 10.0%`.
/// - In compact live-priming mode (`max_complete_gops = Some(1)` for `always` recording and all
///   non-storage `sub` hubs): keeps at most 1 complete GOP + current GOP for instant Live View
///   startup without wasting RAM on 1 GB hosts.
pub struct PreRecordRingBuffer {
    target_duration_ms: i64,
    min_gops: usize,
    max_complete_gops: Option<usize>,
    ram_limit_pct: u8,
    ram_total_mb: u64,
    budget_bytes: usize,
    gops: VecDeque<Vec<Arc<MediaPacket>>>,
    current_gop: Vec<Arc<MediaPacket>>,
    total_bytes: usize,
}

impl PreRecordRingBuffer {
    /// Backward-compatible constructor for `events_only` multi-GOP buffering using cached host RAM.
    pub fn new(target_secs: u64, ram_limit_pct: u8) -> Self {
        let ram_total_mb = HardwareProfile::cached().ram_total_mb;
        Self::new_with_budget(target_secs, ram_limit_pct, ram_total_mb, 1, None)
    }

    /// Creates a ring buffer with explicit host total RAM, active `events_only` camera count,
    /// and optional hard cap on complete GOPs (`Some(1)` for `always` / `sub` compact mode).
    pub fn new_with_budget(
        target_secs: u64,
        ram_limit_pct: u8,
        ram_total_mb: u64,
        active_events_only_cams: usize,
        max_complete_gops: Option<usize>,
    ) -> Self {
        let clamped_pct = ram_limit_pct.clamp(5, 80);
        let safe_ram_mb = ram_total_mb.max(128);
        let cap = max_complete_gops.map(|v| v.max(1));
        let budget_bytes = compute_prerecord_budget_bytes(
            safe_ram_mb,
            clamped_pct,
            active_events_only_cams,
        );
        Self {
            target_duration_ms: (target_secs.clamp(2, 60) as i64) * 1_000,
            min_gops: if cap == Some(1) { 1 } else { DEFAULT_MIN_GOPS },
            max_complete_gops: cap,
            ram_limit_pct: clamped_pct,
            ram_total_mb: safe_ram_mb,
            budget_bytes,
            gops: VecDeque::new(),
            current_gop: Vec::new(),
            total_bytes: 0,
        }
    }

    /// Creates a compact ring buffer (`max_complete_gops = Some(1)`) for `always` recording
    /// and non-storage `sub` streams — keeps just 1 complete GOP + current GOP for instant Live View.
    pub fn new_compact_live() -> Self {
        Self::new_with_budget(2, 15, 1024, 1, Some(1))
    }

    /// Pushes a packet into the ring buffer, starting a new GOP whenever a Video Keyframe arrives.
    pub fn push(&mut self, pkt: Arc<MediaPacket>, host_free_ram_pct: f64) {
        let pkt_bytes = pkt.data.len();

        if pkt.track == PacketTrack::Video && pkt.is_keyframe && !self.current_gop.is_empty() {
            let finished = std::mem::take(&mut self.current_gop);
            self.gops.push_back(finished);
        }

        // Only start recording into current_gop once we have seen a video keyframe
        if self.current_gop.is_empty() && !(pkt.track == PacketTrack::Video && pkt.is_keyframe) {
            return;
        }

        self.total_bytes = self.total_bytes.saturating_add(pkt_bytes);
        self.current_gop.push(pkt);

        self.enforce_bounds(host_free_ram_pct);
    }

    /// Updates dynamic per-camera byte budget from current active `events_only` camera count and pushes `pkt`.
    pub fn push_with_active_cams(
        &mut self,
        pkt: Arc<MediaPacket>,
        host_free_ram_pct: f64,
        active_events_only_cams: usize,
    ) {
        if self.max_complete_gops.is_none() {
            self.budget_bytes = compute_prerecord_budget_bytes(
                self.ram_total_mb,
                self.ram_limit_pct,
                active_events_only_cams,
            );
        }
        self.push(pkt, host_free_ram_pct);
    }

    fn enforce_bounds(&mut self, host_free_ram_pct: f64) {
        // 1. Compact live-priming cap (`always` recording & `sub` streams): retain at most 1 complete GOP
        if let Some(max_gops) = self.max_complete_gops {
            while self.gops.len() > max_gops {
                self.pop_oldest_gop();
            }
            return;
        }

        // 2. Independent OS OOM protection brake when host free RAM drops below 10.0%
        if host_free_ram_pct < OS_LOW_FREE_RAM_BRAKE_PCT {
            while self.gops.len() > 1 {
                self.pop_oldest_gop();
            }
            return;
        }

        // 3. Enforce intuitive dynamic byte budget while always retaining >= 1 complete GOP
        while self.total_bytes > self.budget_bytes && self.gops.len() > 1 {
            self.pop_oldest_gop();
        }

        // 4. Keep at least `min_gops` complete GOPs OR `target_duration_ms`, whichever is larger
        while self.gops.len() > self.min_gops {
            let Some(oldest) = self.gops.front() else {
                break;
            };
            let Some(newest_ts) = self
                .current_gop
                .last()
                .or_else(|| self.gops.back().and_then(|g| g.last()))
                .map(|p| p.wall_clock_ms)
            else {
                break;
            };
            let oldest_ts = oldest.first().map(|p| p.wall_clock_ms).unwrap_or(newest_ts);
            let span_ms = newest_ts.saturating_sub(oldest_ts);
            if span_ms > self.target_duration_ms {
                let next_oldest_ts = self
                    .gops
                    .get(1)
                    .and_then(|g| g.first())
                    .map(|p| p.wall_clock_ms)
                    .unwrap_or(newest_ts);
                if newest_ts.saturating_sub(next_oldest_ts) >= self.target_duration_ms {
                    self.pop_oldest_gop();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
    }

    fn pop_oldest_gop(&mut self) {
        if let Some(removed) = self.gops.pop_front() {
            let bytes: usize = removed.iter().map(|p| p.data.len()).sum();
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
    }

    /// Returns a snapshot of complete buffered GOPs + current partial GOP (always starts at a Keyframe).
    pub fn snapshot_packets(&self) -> Vec<Arc<MediaPacket>> {
        let mut out = Vec::new();
        for gop in &self.gops {
            out.extend(gop.iter().cloned());
        }
        out.extend(self.current_gop.iter().cloned());
        out
    }

    /// Returns the most recent complete GOP (or current GOP if only 1 exists) for instant live-view priming.
    pub fn latest_gop(&self) -> Vec<Arc<MediaPacket>> {
        if let Some(last) = self.gops.back() {
            let mut out = last.clone();
            out.extend(self.current_gop.iter().cloned());
            out
        } else {
            self.current_gop.clone()
        }
    }

    pub fn complete_gop_count(&self) -> usize {
        self.gops.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    pub fn max_complete_gops(&self) -> Option<usize> {
        self.max_complete_gops
    }

    pub fn clear(&mut self) {
        self.gops.clear();
        self.current_gop.clear();
        self.total_bytes = 0;
    }
}
