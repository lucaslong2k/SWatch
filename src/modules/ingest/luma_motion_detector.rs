use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use futures_util::future::join_all;
use rusqlite::params;
use serde_json::json;
use tokio::sync::{Mutex, Semaphore};
use uuid::Uuid;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;

use crate::app_state::AppState;
use crate::config::hardware_profile::HardwareProfile;
use crate::events::system_event::SystemEvent;
use crate::modules::streaming::snapshot_service::fetch_camera_snapshot;
use crate::modules::zones::zone_service::{ZoneDto, get_cached_camera_zones};
use crate::utils::api_response::AppError;
use crate::utils::polygon_math::{NormPoint, rasterize_polygon_grid};
use crate::utils::time_formatter::unix_now_ms;

const GRID_COLS: usize = 16;
const GRID_ROWS: usize = 16;
const GRID_CELLS: usize = GRID_COLS * GRID_ROWS;
const EMA_ALPHA: f32 = 0.08;
const CELL_LUMA_DIFF_THRESHOLD: f32 = 22.0;
const MIN_CHANGED_CELL_RATIO: f32 = 0.08;
const MOTION_COOLDOWN_MS: i64 = 10_000;

pub const LUMA_CAMERA_TIMEOUT: Duration = Duration::from_millis(2_500);

#[derive(Debug, Clone)]
pub struct LumaGridTracker {
    bg: [f32; GRID_CELLS],
    initialized: bool,
    last_event_ms: i64,
    consecutive_failures: u32,
    skip_until_ms: i64,
}

impl Default for LumaGridTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl LumaGridTracker {
    pub fn new() -> Self {
        Self {
            bg: [0.0; GRID_CELLS],
            initialized: false,
            last_event_ms: 0,
            consecutive_failures: 0,
            skip_until_ms: 0,
        }
    }

    pub fn should_skip_at(&self, now_ms: i64) -> bool {
        self.skip_until_ms > 0 && now_ms < self.skip_until_ms
    }

    pub fn record_failure(&mut self, now_ms: i64) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= 2 {
            let exp = (self.consecutive_failures - 2).min(4);
            let backoff_ms = (2_000i64 << exp).min(30_000);
            self.skip_until_ms = now_ms.saturating_add(backoff_ms);
        }
    }

    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.skip_until_ms = 0;
    }

    pub fn evaluate_frame(
        &mut self,
        grid: &[u8; GRID_CELLS],
        zones: &[ZoneDto],
        now_ms: i64,
    ) -> Option<(Option<i64>, f64)> {
        if !self.initialized {
            for i in 0..GRID_CELLS {
                self.bg[i] = f32::from(grid[i]);
            }
            self.initialized = true;
            return None;
        }

        let mask_polys: Vec<Vec<NormPoint>> = zones
            .iter()
            .filter(|z| z.enabled && z.zone_type == "motion_mask")
            .map(|z| z.polygon_norm.clone())
            .collect();
        let masked_cells = rasterize_polygon_grid(&mask_polys, GRID_COLS, GRID_ROWS);

        let det_zones: Vec<(i64, f64, Vec<bool>)> = zones
            .iter()
            .filter(|z| z.enabled && z.zone_type == "detection")
            .map(|z| {
                let grid_cells = rasterize_polygon_grid(
                    std::slice::from_ref(&z.polygon_norm),
                    GRID_COLS,
                    GRID_ROWS,
                );
                (z.id, z.min_confidence, grid_cells)
            })
            .collect();

        let mut changed = [false; GRID_CELLS];
        for i in 0..GRID_CELLS {
            let cur = f32::from(grid[i]);
            let diff = (cur - self.bg[i]).abs();
            changed[i] = !masked_cells[i] && diff >= CELL_LUMA_DIFF_THRESHOLD;
            self.bg[i] = self.bg[i] * (1.0 - EMA_ALPHA) + cur * EMA_ALPHA;
        }

        if now_ms - self.last_event_ms < MOTION_COOLDOWN_MS {
            return None;
        }

        let mut best_match: Option<(Option<i64>, f64)> = None;
        if det_zones.is_empty() {
            let mut active_cells = 0usize;
            let mut changed_cells = 0usize;
            for i in 0..GRID_CELLS {
                if !masked_cells[i] {
                    active_cells += 1;
                    if changed[i] {
                        changed_cells += 1;
                    }
                }
            }
            if active_cells > 0 {
                let ratio = changed_cells as f64 / active_cells as f64;
                if ratio >= f64::from(MIN_CHANGED_CELL_RATIO) {
                    let conf = (ratio * 3.0).clamp(0.5, 0.99);
                    best_match = Some((None, conf));
                }
            }
        } else {
            for (zid, min_conf, zgrid) in &det_zones {
                let mut zone_cells = 0usize;
                let mut zone_changed = 0usize;
                for i in 0..GRID_CELLS {
                    if zgrid[i] && !masked_cells[i] {
                        zone_cells += 1;
                        if changed[i] {
                            zone_changed += 1;
                        }
                    }
                }
                if zone_cells > 0 {
                    let ratio = zone_changed as f64 / zone_cells as f64;
                    let conf = (ratio * 3.0).clamp(0.0, 0.99);
                    if ratio >= f64::from(MIN_CHANGED_CELL_RATIO) && conf >= *min_conf {
                        match best_match {
                            Some((_, prev)) if prev >= conf => {}
                            _ => best_match = Some((Some(*zid), conf)),
                        }
                    }
                }
            }
        }

        if best_match.is_some() {
            self.last_event_ms = now_ms;
        }
        best_match
    }
}

pub fn decode_jpeg_to_luma_grid_16x16(jpeg_bytes: &[u8]) -> Result<[u8; GRID_CELLS], AppError> {
    let mut decoder = JpegDecoder::new(jpeg_bytes);
    decoder
        .decode_headers()
        .map_err(|e| AppError::Internal(format!("JPEG motion decode header error: {e:?}")))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| AppError::Internal("JPEG motion missing dimensions".into()))?;
    let colorspace = decoder.get_options().jpeg_get_out_colorspace();
    let pixels = decoder
        .decode()
        .map_err(|e| AppError::Internal(format!("JPEG motion decode error: {e:?}")))?;

    let mut sums = [0u64; GRID_CELLS];
    let mut counts = [0u64; GRID_CELLS];
    let stride = if colorspace == ColorSpace::RGBA {
        4
    } else if colorspace == ColorSpace::Luma || pixels.len() == width * height {
        1
    } else {
        3
    };

    let step_x = (width / 160).max(1);
    let step_y = (height / 96).max(1);

    for py in (0..height).step_by(step_y) {
        let cell_r = (py * GRID_ROWS / height.max(1)).min(GRID_ROWS - 1);
        for px in (0..width).step_by(step_x) {
            let cell_c = (px * GRID_COLS / width.max(1)).min(GRID_COLS - 1);
            let idx = (py * width + px) * stride;
            let luma = if stride == 1 {
                u64::from(*pixels.get(idx).unwrap_or(&0))
            } else {
                let r = u64::from(*pixels.get(idx).unwrap_or(&0));
                let g = u64::from(*pixels.get(idx + 1).unwrap_or(&0));
                let b = u64::from(*pixels.get(idx + 2).unwrap_or(&0));
                (77 * r + 150 * g + 29 * b) >> 8
            };
            let cell = cell_r * GRID_COLS + cell_c;
            sums[cell] += luma;
            counts[cell] += 1;
        }
    }

    let mut out = [0u8; GRID_CELLS];
    for i in 0..GRID_CELLS {
        if let Some(avg) = sums[i].checked_div(counts[i]) {
            out[i] = avg.min(255) as u8;
        }
    }
    Ok(out)
}

pub fn luma_concurrency_limit() -> usize {
    HardwareProfile::cached().cpu_cores.clamp(1, 2)
}

pub fn prune_stale_trackers(
    trackers: &mut HashMap<i64, LumaGridTracker>,
    active_camera_ids: &[i64],
) {
    let active: HashSet<i64> = active_camera_ids.iter().copied().collect();
    trackers.retain(|id, _| active.contains(id));
}

pub async fn run_luma_cycle_with_timeout(
    state: &AppState,
    trackers: &Arc<Mutex<HashMap<i64, LumaGridTracker>>>,
    concurrency: usize,
    per_camera_timeout: Duration,
) -> usize {
    run_luma_cycle_with_fetcher(
        state,
        trackers,
        concurrency,
        per_camera_timeout,
        |st, cam_id| async move { fetch_camera_snapshot(&st, cam_id).await },
    )
    .await
}

pub async fn run_luma_cycle_with_fetcher<F, Fut>(
    state: &AppState,
    trackers: &Arc<Mutex<HashMap<i64, LumaGridTracker>>>,
    concurrency: usize,
    per_camera_timeout: Duration,
    fetch_snapshot: F,
) -> usize
where
    F: Fn(AppState, i64) -> Fut + Clone + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Bytes, AppError>> + Send,
{
    let cameras: Vec<(i64, String, i64)> = state
        .pool
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, record_mode, post_record_secs FROM cameras \
                 WHERE enabled = 1 AND detect_source IN ('sub_keyframe', 'both') \
                 AND snapshot_url IS NOT NULL AND TRIM(snapshot_url) != ''",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap_or_default();

    let active_ids: Vec<i64> = cameras.iter().map(|(id, _, _)| *id).collect();
    let now_ms = unix_now_ms();
    let offline_cam_ids: HashSet<i64> = {
        let hubs = state.media_hubs.lock().await;
        hubs.iter()
            .filter_map(|(&id, hub)| {
                matches!(hub.stats().status.as_str(), "error" | "offline").then_some(id)
            })
            .collect()
    };
    let skipped_backoff_ids: HashSet<i64> = {
        let mut map = trackers.lock().await;
        prune_stale_trackers(&mut map, &active_ids);
        map.iter()
            .filter_map(|(&id, tr)| tr.should_skip_at(now_ms).then_some(id))
            .collect()
    };

    let eligible_cameras: Vec<(i64, String, i64)> = cameras
        .into_iter()
        .filter(|(id, _, _)| !offline_cam_ids.contains(id) && !skipped_backoff_ids.contains(id))
        .collect();

    if eligible_cameras.is_empty() {
        return 0;
    }

    let semaphore = Arc::new(Semaphore::new(concurrency.max(1)));
    let tasks = eligible_cameras
        .into_iter()
        .map(|(cam_id, rec_mode, post_secs)| {
            let sem = semaphore.clone();
            let st = state.clone();
            let trackers_ref = trackers.clone();
            let fetcher = fetch_snapshot.clone();
            async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return false;
                };
                let fut = process_single_camera(
                    &st,
                    &trackers_ref,
                    cam_id,
                    &rec_mode,
                    post_secs,
                    fetcher,
                );
                let ok = tokio::time::timeout(per_camera_timeout, fut)
                    .await
                    .unwrap_or(false);
                if !ok {
                    let mut map = trackers_ref.lock().await;
                    map.entry(cam_id).or_default().record_failure(unix_now_ms());
                }
                ok
            }
        });

    join_all(tasks).await.into_iter().filter(|ok| *ok).count()
}

async fn process_single_camera<F, Fut>(
    state: &AppState,
    trackers: &Arc<Mutex<HashMap<i64, LumaGridTracker>>>,
    cam_id: i64,
    rec_mode: &str,
    post_secs: i64,
    fetch_snapshot: F,
) -> bool
where
    F: Fn(AppState, i64) -> Fut,
    Fut: std::future::Future<Output = Result<Bytes, AppError>>,
{
    let Ok(jpeg) = fetch_snapshot(state.clone(), cam_id).await else {
        return false;
    };
    let zones = get_cached_camera_zones(state, cam_id).unwrap_or_default();
    let now_ms = unix_now_ms();

    let mut tracker = {
        let map = trackers.lock().await;
        map.get(&cam_id).cloned().unwrap_or_default()
    };

    let jpeg_for_decode = jpeg.clone();
    let eval_res = tokio::task::spawn_blocking(move || {
        let grid = decode_jpeg_to_luma_grid_16x16(&jpeg_for_decode)?;
        let matched = tracker.evaluate_frame(&grid, &zones, now_ms);
        Ok::<(LumaGridTracker, Option<(Option<i64>, f64)>), AppError>((tracker, matched))
    })
    .await;

    let Ok(Ok((mut updated_tracker, match_res))) = eval_res else {
        return false;
    };
    updated_tracker.record_success();

    {
        let mut map = trackers.lock().await;
        map.insert(cam_id, updated_tracker);
    }

    if let Some((zone_id, confidence)) = match_res {
        record_luma_motion_event(
            state, cam_id, rec_mode, post_secs, zone_id, confidence, now_ms,
        )
        .await;
        let eco = state.eco_power_save.load(Ordering::Relaxed);
        let _ = state
            .plugin_manager
            .enqueue_frame(eco, cam_id, Bytes::copy_from_slice(&jpeg), "motion")
            .await;
    }
    true
}

pub fn spawn_luma_motion_loop(state: AppState) -> tokio::task::JoinHandle<()> {
    let trackers: Arc<Mutex<HashMap<i64, LumaGridTracker>>> = Arc::new(Mutex::new(HashMap::new()));
    let interval_ms = if HardwareProfile::cached().cpu_cores <= 2 {
        1_000
    } else {
        600
    };

    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            if state.eco_power_save.load(Ordering::Relaxed) {
                continue;
            }
            let concurrency = luma_concurrency_limit();
            let _ =
                run_luma_cycle_with_timeout(&state, &trackers, concurrency, LUMA_CAMERA_TIMEOUT)
                    .await;
        }
    })
}

async fn record_luma_motion_event(
    state: &AppState,
    camera_id: i64,
    record_mode: &str,
    post_record_secs: i64,
    zone_id: Option<i64>,
    confidence: f64,
    now_ms: i64,
) {
    let mut segment_id = None;
    {
        let hubs = state.media_hubs.lock().await;
        if let Some(hub) = hubs.get(&camera_id) {
            segment_id = hub.active_segment_id();
            if record_mode == "events_only" {
                let until_ms = now_ms + post_record_secs.clamp(5, 300) * 1_000;
                hub.trigger_event_recording(until_ms);
                state
                    .event_bus
                    .publish(SystemEvent::CameraRecordingTriggered {
                        camera_id,
                        active_until_ms: until_ms,
                    });
            }
        }
    }

    let suppressed = state
        .alert_mode_cache
        .read()
        .map(|snap| snap.is_suppressed("motion", now_ms))
        .unwrap_or(false);

    let event_uuid = Uuid::new_v4().to_string();
    let uuid_c = event_uuid.clone();
    let meta_json = json!({
        "severity": "warn",
        "source": "luma_grid_16x16",
        "zone_id": zone_id,
        "notification_suppressed": suppressed
    })
    .to_string();

    state.writer.enqueue_batch(move |conn| {
        conn.execute(
            "INSERT INTO events(\
             event_uuid, camera_id, segment_id, event_type, label, confidence, zone_id, \
             start_time_ms, end_time_ms, metadata_json, created_at) \
             VALUES(?1, ?2, ?3, 'motion', 'Motion', ?4, ?5, ?6, ?6, ?7, ?6)",
            params![
                uuid_c, camera_id, segment_id, confidence, zone_id, now_ms, meta_json
            ],
        )?;
        if let Some(sid) = segment_id {
            conn.execute(
                "UPDATE recording_segments SET has_events = 1, max_event_severity = MAX(max_event_severity, 2) WHERE id = ?1",
                params![sid],
            )?;
        }
        Ok(())
    });

    state.event_bus.publish(SystemEvent::CameraEvent {
        event_uuid,
        camera_id,
        segment_id,
        event_type: "motion".to_string(),
        label: "Motion".to_string(),
        confidence,
        start_time_ms: now_ms,
    });
}
