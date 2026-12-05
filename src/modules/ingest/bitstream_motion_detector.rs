use std::collections::HashMap;
use std::sync::Mutex;

use super::media_packet::{MediaPacket, PacketTrack};

/// Exponential moving average smoothing factor for P-frame compressed byte sizes.
pub const BITSTREAM_EMA_ALPHA: f64 = 0.06;
/// Minimum non-keyframe packets before firing motion triggers.
pub const BITSTREAM_WARMUP_P_FRAMES: u32 = 12;
/// Consecutive elevated P-frames required to suppress single-frame encoder bitrate jitter.
pub const BITSTREAM_CONSECUTIVE_SPIKES: u32 = 3;
/// Minimum cooldown between emitted motion events per camera (15 seconds).
pub const BITSTREAM_COOLDOWN_MS: i64 = 15_000;

#[derive(Debug, Clone, Default)]
struct CameraBitstreamState {
    ema_bytes: f64,
    warmup_seen: u32,
    consecutive_spikes: u32,
    last_activity_ms: i64,
    last_trigger_ms: i64,
}

/// Zero-decode statistical motion detector operating purely on compressed P-frame packet byte
/// sizes (`MediaPacket::data.len()`). Costs O(1) CPU and ~64 bytes RAM per camera.
#[derive(Debug, Default)]
pub struct BitstreamMotionDetector {
    states: Mutex<HashMap<i64, CameraBitstreamState>>,
}

impl BitstreamMotionDetector {
    pub fn new() -> Self {
        Self {
            states: Mutex::new(HashMap::new()),
        }
    }

    /// Evaluates one incoming `MediaPacket` for `camera_id`.
    /// Returns `Some(confidence)` when compressed P-frame bitrate spikes exceed the dynamic
    /// EMA baseline across `BITSTREAM_CONSECUTIVE_SPIKES` consecutive frames outside cooldown.
    pub fn observe_packet(
        &self,
        camera_id: i64,
        pkt: &MediaPacket,
        now_ms: i64,
    ) -> Option<f32> {
        if pkt.track != PacketTrack::Video || pkt.is_keyframe || pkt.data.is_empty() {
            return None;
        }
        let size = pkt.data.len() as f64;
        let mut map = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let st = map.entry(camera_id).or_default();

        if st.warmup_seen < BITSTREAM_WARMUP_P_FRAMES {
            if st.warmup_seen == 0 {
                st.ema_bytes = size;
            } else {
                st.ema_bytes =
                    st.ema_bytes * (1.0 - BITSTREAM_EMA_ALPHA) + size * BITSTREAM_EMA_ALPHA;
            }
            st.warmup_seen += 1;
            return None;
        }

        let threshold = (st.ema_bytes * 2.6).max(st.ema_bytes + 2_048.0);
        if size > threshold {
            st.consecutive_spikes = st.consecutive_spikes.saturating_add(1);
            // Adapt baseline slowly during spikes so prolonged motion remains detectable.
            let slow_alpha = BITSTREAM_EMA_ALPHA * 0.1;
            st.ema_bytes = st.ema_bytes * (1.0 - slow_alpha) + size * slow_alpha;

            if st.consecutive_spikes >= BITSTREAM_CONSECUTIVE_SPIKES {
                st.last_activity_ms = now_ms;
                st.consecutive_spikes = 0;
                let cooled_down = st.last_trigger_ms == 0
                    || now_ms.saturating_sub(st.last_trigger_ms) >= BITSTREAM_COOLDOWN_MS;
                if cooled_down {
                    st.last_trigger_ms = now_ms;
                    let ratio = (size / threshold.max(1.0)).clamp(1.0, 4.0);
                    let conf = (0.55 + (ratio - 1.0) * 0.14).clamp(0.55, 0.98) as f32;
                    return Some(conf);
                }
            }
            return None;
        }

        st.consecutive_spikes = 0;
        st.ema_bytes = st.ema_bytes * (1.0 - BITSTREAM_EMA_ALPHA) + size * BITSTREAM_EMA_ALPHA;
        None
    }

    /// Returns `true` if `camera_id` exhibited confirmed bitstream motion activity within `window_ms`.
    pub fn has_recent_activity(&self, camera_id: i64, window_ms: i64, now_ms: i64) -> bool {
        let map = self.states.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&camera_id).is_some_and(|st| {
            st.last_activity_ms > 0 && now_ms.saturating_sub(st.last_activity_ms) <= window_ms
        })
    }

    pub fn reset_camera(&self, camera_id: i64) {
        let mut map = self.states.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&camera_id);
    }
}
