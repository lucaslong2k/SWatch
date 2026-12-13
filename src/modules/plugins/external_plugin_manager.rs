use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

use crate::app_state::AppState;
use crate::extensions::event_detector_trait::{
    DetectedObject, EventDetectorPlugin, FrameDetectionRequest,
};
use crate::modules::notifications::notification_dispatcher::dispatch_event_by_id;
use crate::modules::zones::privacy_mask_renderer::apply_privacy_masks_to_jpeg;
use crate::modules::zones::zone_service::{ZoneDto, get_cached_camera_zones};
use crate::utils::api_response::AppError;
use crate::utils::polygon_math::{NormPoint, point_in_polygon};
use crate::utils::time_formatter::unix_now_ms;

use super::codeproject_ai_adapter::CodeProjectAiAdapter;
use super::plugin_store::{
    PluginRowDecrypted, list_enabled_plugins_decrypted, update_plugin_runtime_status,
};

pub const CIRCUIT_BREAKER_FAIL_THRESHOLD: u32 = 5;
pub const CIRCUIT_OPEN_DURATION_MS: i64 = 30_000;
const AI_PLUGIN_TYPES: &[&str] = &["codeproject_ai", "vision_api", "local_ai_sidecar"];

#[derive(Debug, Clone)]
struct CircuitState {
    consecutive_failures: u32,
    open_until_ms: i64,
    half_open_probe_due: bool,
    last_dispatch_ms: i64,
    last_persisted_status: String,
}

impl Default for CircuitState {
    fn default() -> Self {
        Self {
            consecutive_failures: 0,
            open_until_ms: 0,
            half_open_probe_due: false,
            last_dispatch_ms: 0,
            last_persisted_status: "idle".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingAiFrame {
    pub camera_id: i64,
    pub jpeg_bytes: Bytes,
    pub trigger_source: String,
    pub captured_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedBbox {
    pub label: String,
    pub confidence: f32,
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
    pub zone_id: Option<i64>,
}

/// Manages external AI plugin lifecycles with strict Recording-First isolation:
/// - Capacity-1 `Drop-Oldest` frame slot per camera (stale frames are overwritten in O(1))
/// - `max_fps` throttling & hard per-request `timeout_ms`
/// - 5-consecutive-failure Circuit Breaker opening for 30s with Half-Open recovery probe
/// - Automatic pause during `eco_power_save` (laptop AC battery loss)
/// - Mandatory `PrivacyMaskRenderer` redaction before any frame leaves SWatch
pub struct ExternalPluginManager {
    /// Capacity-1 Drop-Oldest frame slot per camera_id.
    frame_slots: Arc<Mutex<HashMap<i64, PendingAiFrame>>>,
    circuits: Arc<Mutex<HashMap<i64, CircuitState>>>,
    frame_notify: Arc<Notify>,
}

impl Default for ExternalPluginManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalPluginManager {
    pub fn new() -> Self {
        Self {
            frame_slots: Arc::new(Mutex::new(HashMap::new())),
            circuits: Arc::new(Mutex::new(HashMap::new())),
            frame_notify: Arc::new(Notify::new()),
        }
    }

    /// Pushes a raw camera snapshot into a capacity-1 `Drop-Oldest` slot (non-blocking for ingest).
    /// Drops immediately when `eco_power_save` is active.
    pub async fn enqueue_frame(
        &self,
        eco_power_save: bool,
        camera_id: i64,
        jpeg_bytes: Bytes,
        trigger_source: &str,
    ) -> bool {
        if eco_power_save || jpeg_bytes.is_empty() {
            return false;
        }
        let mut slots = self.frame_slots.lock().await;
        let replaced = slots.insert(
            camera_id,
            PendingAiFrame {
                camera_id,
                jpeg_bytes,
                trigger_source: trigger_source.to_string(),
                captured_at_ms: unix_now_ms(),
            },
        );
        drop(slots);
        self.frame_notify.notify_one();
        replaced.is_some()
    }

    /// Reads and drains all pending capacity-1 `Drop-Oldest` slots atomically.
    pub async fn drain_pending_slots(&self) -> Vec<PendingAiFrame> {
        let mut slots = self.frame_slots.lock().await;
        slots.drain().map(|(_, frame)| frame).collect()
    }

    pub async fn pending_slot_count(&self) -> usize {
        self.frame_slots.lock().await.len()
    }

    pub async fn reset_circuit(&self, plugin_id: i64) {
        self.circuits.lock().await.remove(&plugin_id);
    }

    pub async fn is_circuit_open(&self, plugin_id: i64, now_ms: i64) -> bool {
        let map = self.circuits.lock().await;
        map.get(&plugin_id)
            .is_some_and(|st| st.open_until_ms > now_ms)
    }

    async fn should_dispatch(
        &self,
        plugin: &PluginRowDecrypted,
        now_ms: i64,
        bypass_rate_limit: bool,
    ) -> (bool, bool) {
        let mut map = self.circuits.lock().await;
        let st = map.entry(plugin.id).or_default();

        if st.open_until_ms > 0 {
            if now_ms < st.open_until_ms {
                return (false, false);
            }
            if !st.half_open_probe_due {
                st.half_open_probe_due = true;
                st.last_dispatch_ms = now_ms;
                return (true, true);
            }
            return (false, false);
        }

        if !bypass_rate_limit {
            let min_interval_ms = (1000.0 / plugin.max_fps.clamp(0.2, 10.0)).round() as i64;
            if now_ms - st.last_dispatch_ms < min_interval_ms {
                return (false, false);
            }
        }
        st.last_dispatch_ms = now_ms;
        (true, false)
    }

    async fn record_success(&self, state: &AppState, plugin: &PluginRowDecrypted) {
        let need_db_update = {
            let mut map = self.circuits.lock().await;
            let st = map.entry(plugin.id).or_default();
            let changed = st.last_persisted_status != "online" || st.open_until_ms > 0;
            st.consecutive_failures = 0;
            st.open_until_ms = 0;
            st.half_open_probe_due = false;
            st.last_persisted_status = "online".to_string();
            changed
        };
        if need_db_update {
            update_plugin_runtime_status(state, plugin.id, "online", None).await;
        }
    }

    async fn record_failure(
        &self,
        state: &AppState,
        plugin: &PluginRowDecrypted,
        err_msg: &str,
        now_ms: i64,
        was_half_open: bool,
    ) {
        let (opened_now, reopen_at_ms) = {
            let mut map = self.circuits.lock().await;
            let st = map.entry(plugin.id).or_default();
            st.consecutive_failures = st.consecutive_failures.saturating_add(1);
            st.half_open_probe_due = false;
            if was_half_open || st.consecutive_failures >= CIRCUIT_BREAKER_FAIL_THRESHOLD {
                let until = now_ms + CIRCUIT_OPEN_DURATION_MS;
                let newly_opened = st.last_persisted_status != "circuit_open";
                st.open_until_ms = until;
                st.last_persisted_status = "circuit_open".to_string();
                (newly_opened || was_half_open, Some(until))
            } else {
                st.last_persisted_status = "error".to_string();
                (false, None)
            }
        };

        if let Some(until) = reopen_at_ms {
            update_plugin_runtime_status(state, plugin.id, "circuit_open", Some(err_msg)).await;
            if opened_now {
                state.event_bus.publish(
                    crate::events::system_event::SystemEvent::PluginCircuitOpened {
                        plugin_id: plugin.id,
                        plugin_name: plugin.name.clone(),
                        last_error: err_msg.chars().take(240).collect(),
                        reopen_at_ms: until,
                    },
                );
            }
        } else {
            update_plugin_runtime_status(state, plugin.id, "error", Some(err_msg)).await;
        }
    }
}

/// Evaluates normalized object detections against enabled `detection` zones using the **bottom-center** point
/// (`cx = (x_min + x_max) / 2.0`, `cy = y_max`).
pub fn filter_detections_by_bottom_center_zones(
    detections: &[DetectedObject],
    zones: &[ZoneDto],
    plugin_target_labels: &[String],
    plugin_min_conf: f64,
) -> Vec<PersistedBbox> {
    let det_zones: Vec<&ZoneDto> = zones
        .iter()
        .filter(|z| z.enabled && z.zone_type == "detection")
        .collect();

    let mut matched = Vec::new();
    for det in detections {
        if !plugin_target_labels.is_empty()
            && !plugin_target_labels
                .iter()
                .any(|l| l.eq_ignore_ascii_case(&det.label))
        {
            continue;
        }

        let cx = f64::from((det.x_min + det.x_max) * 0.5).clamp(0.0, 1.0);
        let cy = f64::from(det.y_max).clamp(0.0, 1.0);
        let conf = f64::from(det.confidence);

        if det_zones.is_empty() {
            if conf >= plugin_min_conf {
                matched.push(PersistedBbox {
                    label: det.label.clone(),
                    confidence: det.confidence,
                    x_min: det.x_min,
                    y_min: det.y_min,
                    x_max: det.x_max,
                    y_max: det.y_max,
                    zone_id: None,
                });
            }
            continue;
        }

        for z in &det_zones {
            let label_ok = z.target_labels.is_empty()
                || z.target_labels
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case(&det.label));
            if !label_ok {
                continue;
            }
            let min_c = z.min_confidence.max(plugin_min_conf);
            if conf >= min_c && point_in_polygon(cx, cy, &z.polygon_norm) {
                matched.push(PersistedBbox {
                    label: det.label.clone(),
                    confidence: det.confidence,
                    x_min: det.x_min,
                    y_min: det.y_min,
                    x_max: det.x_max,
                    y_max: det.y_max,
                    zone_id: Some(z.id),
                });
                break;
            }
        }
    }
    matched
}

fn parse_string_list(val: &serde_json::Value) -> Vec<String> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Processes a single camera frame across enabled AI vision plugins immediately:
/// 1. Skips completely if `eco_power_save` is active.
/// 2. Redacts enabled `privacy_mask` zones from the JPEG before leaving SWatch.
/// 3. Dispatches to healthy AI plugins guarded by `timeout_ms` + Circuit Breaker.
/// 4. Applies bottom-center `DetectionZone` polygon filtering & persists `ai_object` event + redacted thumbnail.
///
/// Returns created `event_id`s.
pub async fn process_camera_frame_with_plugins(
    state: &AppState,
    camera_id: i64,
    raw_jpeg: Bytes,
    bypass_rate_limit: bool,
) -> Result<Vec<i64>, AppError> {
    if state.eco_power_save.load(Ordering::Relaxed) || raw_jpeg.is_empty() {
        return Ok(Vec::new());
    }

    let plugins = list_enabled_plugins_decrypted(state, AI_PLUGIN_TYPES)?;
    if plugins.is_empty() {
        return Ok(Vec::new());
    }

    let zones = get_cached_camera_zones(state, camera_id).unwrap_or_default();
    let privacy_masks: Vec<Vec<NormPoint>> = zones
        .iter()
        .filter(|z| z.enabled && z.zone_type == "privacy_mask")
        .map(|z| z.polygon_norm.clone())
        .collect();
    let redacted_jpeg = if privacy_masks.is_empty() {
        raw_jpeg
    } else {
        apply_privacy_masks_to_jpeg(&raw_jpeg, &privacy_masks)?
    };

    let mut created_event_ids = Vec::new();
    for plugin in plugins {
        let now_ms = unix_now_ms();
        let (allow, was_half_open) = state
            .plugin_manager
            .should_dispatch(&plugin, now_ms, bypass_rate_limit)
            .await;
        if !allow {
            continue;
        }

        let adapter = match CodeProjectAiAdapter::from_plugin_row(&plugin) {
            Ok(a) => a,
            Err(e) => {
                state
                    .plugin_manager
                    .record_failure(state, &plugin, &e.to_string(), now_ms, was_half_open)
                    .await;
                continue;
            }
        };

        let plugin_min_conf = plugin
            .config
            .get("min_confidence")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.45)
            .clamp(0.05, 0.99);
        let plugin_labels = plugin
            .config
            .get("target_labels")
            .map(parse_string_list)
            .unwrap_or_default();

        let timeout_dur = Duration::from_millis(plugin.timeout_ms.clamp(200, 15_000) as u64);
        let req = FrameDetectionRequest {
            camera_id,
            jpeg_bytes: redacted_jpeg.clone(),
            min_confidence: plugin_min_conf as f32,
        };

        let res = tokio::time::timeout(timeout_dur, adapter.detect_frame(req)).await;
        match res {
            Ok(Ok(detections)) => {
                state.plugin_manager.record_success(state, &plugin).await;
                let matched = filter_detections_by_bottom_center_zones(
                    &detections,
                    &zones,
                    &plugin_labels,
                    plugin_min_conf,
                );
                if matched.is_empty() {
                    continue;
                }

                if let Ok(eid) = persist_ai_detection_event(
                    state,
                    camera_id,
                    &plugin,
                    &matched,
                    &redacted_jpeg,
                    now_ms,
                )
                .await
                {
                    created_event_ids.push(eid);
                    let state_c = state.clone();
                    state.task_manager.spawn_limited(async move {
                        dispatch_event_by_id(&state_c, eid).await;
                    });
                }
            }
            Ok(Err(e)) => {
                state
                    .plugin_manager
                    .record_failure(state, &plugin, &e.to_string(), now_ms, was_half_open)
                    .await;
            }
            Err(_) => {
                state
                    .plugin_manager
                    .record_failure(
                        state,
                        &plugin,
                        &format!("Timeout {} ms", plugin.timeout_ms),
                        now_ms,
                        was_half_open,
                    )
                    .await;
            }
        }
    }

    Ok(created_event_ids)
}

async fn persist_ai_detection_event(
    state: &AppState,
    camera_id: i64,
    plugin: &PluginRowDecrypted,
    matched: &[PersistedBbox],
    redacted_jpeg: &Bytes,
    now_ms: i64,
) -> Result<i64, AppError> {
    let primary = matched
        .iter()
        .max_by(|a, b| a.confidence.total_cmp(&b.confidence))
        .ok_or_else(|| AppError::Internal("Empty matched detections".into()))?;

    let cam_cfg = state.pool.read(|conn| {
        conn.query_row(
            "SELECT record_mode, post_record_secs FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(AppError::from)
    })?;
    let (record_mode, post_secs) = cam_cfg.unwrap_or_else(|| ("always".to_string(), 15));
    let trigger_until_ms = now_ms + (post_secs.clamp(5, 300) * 1_000);

    let hub_seg_id = {
        let hubs = state.media_hubs.lock().await;
        if let Some(hub) = hubs.get(&camera_id) {
            if record_mode == "events_only" {
                hub.trigger_event_recording(trigger_until_ms);
            }
            hub.active_segment_id()
        } else {
            None
        }
    };

    let segment_id = match hub_seg_id {
        Some(sid) => Some(sid),
        None => state.pool.read(|conn| {
            conn.query_row(
                "SELECT id FROM recording_segments \
                 WHERE camera_id = ?1 AND start_time_ms <= ?2 \
                 AND (end_time_ms >= ?2 OR status = 'in_progress') \
                 ORDER BY start_time_ms DESC LIMIT 1",
                params![camera_id, now_ms],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map_err(AppError::from)
        })?,
    };

    let event_uuid = Uuid::new_v4().to_string();
    let rel_thumb = format!("thumbnails/{event_uuid}.jpg");
    let thumb_dir = state.data_dir.join("thumbnails");
    let _ = tokio::fs::create_dir_all(&thumb_dir).await;
    let abs_thumb = state.data_dir.join(&rel_thumb);
    tokio::fs::write(&abs_thumb, redacted_jpeg.as_ref()).await?;

    let bbox_json = serde_json::to_string(matched).unwrap_or_else(|_| "[]".to_string());
    let meta_json = json!({
        "severity": "crit",
        "source": plugin.name,
        "plugin_id": plugin.id,
        "zone_id": primary.zone_id,
        "detections_count": matched.len(),
    })
    .to_string();

    let uuid_c = event_uuid.clone();
    let label_c = primary.label.clone();
    let conf = f64::from(primary.confidence);
    let zone_id = primary.zone_id;
    let thumb_c = rel_thumb.clone();
    let bbox_c = bbox_json.clone();

    let writer = state.writer.clone();
    let event_id = tokio::task::spawn_blocking(move || {
        writer.exec_blocking(move |conn| {
            conn.execute(
                "INSERT INTO events(\
                 event_uuid, camera_id, segment_id, event_type, label, confidence, zone_id, \
                 start_time_ms, end_time_ms, thumbnail_path, bbox_json, metadata_json, \
                 offsite_sync_status, created_at) \
                 VALUES(?1, ?2, ?3, 'ai_object', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'none', ?7)",
                params![
                    uuid_c,
                    camera_id,
                    segment_id,
                    label_c,
                    conf,
                    zone_id,
                    now_ms,
                    trigger_until_ms,
                    thumb_c,
                    bbox_c,
                    meta_json
                ],
            )?;
            let eid = conn.last_insert_rowid();
            if let Some(sid) = segment_id {
                conn.execute(
                    "UPDATE recording_segments SET has_events = 1, max_event_severity = MAX(max_event_severity, 3) WHERE id = ?1",
                    params![sid],
                )?;
            }
            Ok(eid)
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("Lỗi tác vụ ghi CSDL: {e}")))??;

    state
        .event_bus
        .publish(crate::events::system_event::SystemEvent::CameraEvent {
            event_uuid,
            camera_id,
            segment_id,
            event_type: "ai_object".to_string(),
            label: primary.label.clone(),
            confidence: conf,
            start_time_ms: now_ms,
        });

    if record_mode == "events_only" {
        state.event_bus.publish(
            crate::events::system_event::SystemEvent::CameraRecordingTriggered {
                camera_id,
                active_until_ms: trigger_until_ms,
            },
        );
    }

    Ok(event_id)
}

/// Spawns the asynchronous worker draining capacity-1 `Drop-Oldest` frame slots without touching ingest paths.
pub fn spawn_external_plugin_worker(state: AppState) -> tokio::task::JoinHandle<()> {
    let notify = state.plugin_manager.frame_notify.clone();
    tokio::spawn(async move {
        let mut fallback_tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                _ = notify.notified() => {},
                _ = fallback_tick.tick() => {},
            }
            if state.eco_power_save.load(Ordering::Relaxed) {
                let _ = state.plugin_manager.drain_pending_slots().await;
                continue;
            }
            let frames = state.plugin_manager.drain_pending_slots().await;
            for frame in frames {
                let _ = process_camera_frame_with_plugins(
                    &state,
                    frame.camera_id,
                    frame.jpeg_bytes,
                    false,
                )
                .await;
            }
        }
    })
}
