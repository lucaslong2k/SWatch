use std::time::Duration;

use bytes::Bytes;
use tokio::time::Instant;

/// Target server-side coalescing duration (~80 ms) for decoded 16-bit LE linear PCM WebSocket frames.
pub const PCM_TARGET_CHUNK_MS: u64 = 80;

/// Upper bound before flushing a partially filled PCM chunk during sparse/intermittent audio.
pub const PCM_MAX_COALESCE_AGE_MS: u64 = 90;

/// Computes the sample-frame-aligned byte threshold for `PCM_TARGET_CHUNK_MS` of 16-bit LE PCM.
pub fn target_pcm_chunk_bytes(sample_rate: u32, channels: u16) -> usize {
    let rate = u64::from(sample_rate.max(8_000));
    let ch = u64::from(channels.max(1));
    let frame_bytes = (ch * 2) as usize;
    let raw = ((rate * ch * 2 * PCM_TARGET_CHUNK_MS) / 1_000) as usize;
    let aligned = (raw / frame_bytes) * frame_bytes;
    aligned.max(frame_bytes)
}

/// Coalesces decoded `pcm_s16le` chunks (~80 ms) before sending WebSocket binary frames,
/// cutting frame frequency ~4x on weak networks while flushing immediately on format change
/// or when pending audio ages past `PCM_MAX_COALESCE_AGE_MS` (~90 ms).
pub struct PcmChunkAccumulator {
    buf: Vec<u8>,
    target_bytes: usize,
    chunk_started_at: Option<Instant>,
}

impl PcmChunkAccumulator {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        let target_bytes = target_pcm_chunk_bytes(sample_rate, channels);
        Self {
            buf: Vec::with_capacity(target_bytes.saturating_mul(2)),
            target_bytes,
            chunk_started_at: None,
        }
    }

    pub fn target_bytes(&self) -> usize {
        self.target_bytes
    }

    pub fn has_pending(&self) -> bool {
        !self.buf.is_empty()
    }

    pub fn flush_deadline(&self) -> Option<Instant> {
        self.chunk_started_at
            .map(|started| started + Duration::from_millis(PCM_MAX_COALESCE_AGE_MS))
    }

    pub fn reconfigure(&mut self, sample_rate: u32, channels: u16) {
        self.target_bytes = target_pcm_chunk_bytes(sample_rate, channels);
    }

    /// Appends decoded PCM16 bytes and returns a coalesced frame once `>= target_bytes` is reached.
    pub fn push_pcm(&mut self, pcm: &[u8], now: Instant) -> Option<Bytes> {
        if pcm.is_empty() {
            return None;
        }
        if self.buf.is_empty() {
            self.chunk_started_at = Some(now);
        }
        self.buf.extend_from_slice(pcm);
        if self.buf.len() >= self.target_bytes {
            return self.flush();
        }
        None
    }

    /// Flushes any buffered PCM16 bytes immediately (on format change, ~90 ms timeout, or stream close).
    pub fn flush(&mut self) -> Option<Bytes> {
        if self.buf.is_empty() {
            return None;
        }
        self.chunk_started_at = None;
        let cap = self.target_bytes.saturating_mul(2);
        let out = std::mem::replace(&mut self.buf, Vec::with_capacity(cap));
        Some(Bytes::from(out))
    }
}
