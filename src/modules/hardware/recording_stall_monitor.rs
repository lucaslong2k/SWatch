use std::collections::{HashMap, HashSet};

use crate::app_state::AppState;
use crate::cli::cli_runtime_health::{RuntimeHealth, StalledCamera, write_runtime_health_atomic};
use crate::events::system_event::SystemEvent;
use crate::middlewares::audit_logger::log_audit_event;
use crate::modules::cameras::camera_service::restart_camera_worker;
use crate::modules::cameras::record_schedule_evaluator::should_record_at;
use crate::utils::time_formatter::unix_now_ms;

pub const DEFAULT_STALL_THRESHOLD_MS: i64 = 180_000;
pub const DEFAULT_RESTART_COOLDOWN_MS: i64 = 300_000;

#[derive(Debug, Clone, Default)]
pub struct StallCheckOutcome {
    pub stalled_cameras: Vec<StalledCamera>,
    pub restarted_camera_ids: Vec<i64>,
}

pub struct StallTracker {
    stall_threshold_ms: i64,
    restart_cooldown_ms: i64,
    last_restart_ms: HashMap<i64, i64>,
    last_in_schedule: HashMap<i64, bool>,
    schedule_entered_ms: HashMap<i64, i64>,
}

impl Default for StallTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl StallTracker {
    pub fn new() -> Self {
        Self::with_thresholds(DEFAULT_STALL_THRESHOLD_MS, DEFAULT_RESTART_COOLDOWN_MS)
    }

    pub fn with_thresholds(stall_threshold_ms: i64, restart_cooldown_ms: i64) -> Self {
        Self {
            stall_threshold_ms: stall_threshold_ms.max(1_000),
            restart_cooldown_ms: restart_cooldown_ms.max(1_000),
            last_restart_ms: HashMap::new(),
            last_in_schedule: HashMap::new(),
            schedule_entered_ms: HashMap::new(),
        }
    }

    pub async fn evaluate_and_recover(&mut self, state: &AppState) -> StallCheckOutcome {
        self.evaluate_and_recover_at(state, unix_now_ms()).await
    }

    pub async fn evaluate_and_recover_at(
        &mut self,
        state: &AppState,
        now_ms: i64,
    ) -> StallCheckOutcome {
        let cameras: Vec<(i64, String, String, String, String)> = state
            .pool
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, name, record_mode, record_schedule_json, record_stream \
                     FROM cameras WHERE enabled = 1 ORDER BY id ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap_or_default();

        let active_ids: HashSet<i64> = cameras.iter().map(|(id, _, _, _, _)| *id).collect();
        self.last_restart_ms.retain(|id, _| active_ids.contains(id));
        self.last_in_schedule
            .retain(|id, _| active_ids.contains(id));
        self.schedule_entered_ms
            .retain(|id, _| active_ids.contains(id));

        let main_hub_health: HashMap<i64, (i64, i64, bool, String)> = {
            let hubs = state.media_hubs.lock().await;
            hubs.iter()
                .filter_map(|(&id, hub)| {
                    hub.recording_health()
                        .map(|(s, w, p)| (id, (s, w, p, hub.stats().status)))
                })
                .collect()
        };
        let sub_hub_health: HashMap<i64, (i64, i64, bool, String)> = {
            let hubs = state.sub_media_hubs.lock().await;
            hubs.iter()
                .filter_map(|(&id, hub)| {
                    hub.recording_health()
                        .map(|(s, w, p)| (id, (s, w, p, hub.stats().status)))
                })
                .collect()
        };

        let mut stalled_cameras = Vec::new();
        let mut to_restart: Vec<(i64, String, u64)> = Vec::new();

        for (cam_id, name, record_mode, schedule_json, record_stream) in cameras {
            if record_mode != "always" {
                self.last_in_schedule.remove(&cam_id);
                self.schedule_entered_ms.remove(&cam_id);
                continue;
            }
            let in_schedule = should_record_at(&record_mode, &schedule_json, now_ms / 1_000);
            let prev_in_schedule = self.last_in_schedule.insert(cam_id, in_schedule);
            if !in_schedule {
                self.schedule_entered_ms.remove(&cam_id);
                continue;
            }
            if prev_in_schedule == Some(false) {
                self.schedule_entered_ms.insert(cam_id, now_ms);
            }

            let hub_entry = if record_stream.eq_ignore_ascii_case("sub") {
                sub_hub_health
                    .get(&cam_id)
                    .or_else(|| main_hub_health.get(&cam_id))
            } else {
                main_hub_health.get(&cam_id)
            };
            let Some((started_at_ms, last_disk_write_ms, safety_paused, hub_status)) = hub_entry
            else {
                continue;
            };
            if *safety_paused
                || *started_at_ms <= 0
                || matches!(hub_status.as_str(), "error" | "offline")
            {
                continue;
            }
            let started_at_ms = *started_at_ms;
            let last_disk_write_ms = *last_disk_write_ms;

            let effective_start = self
                .schedule_entered_ms
                .get(&cam_id)
                .copied()
                .unwrap_or(0)
                .max(started_at_ms);
            let since_start_ms = now_ms.saturating_sub(effective_start);
            let since_write_ms = now_ms.saturating_sub(last_disk_write_ms);
            if since_start_ms <= self.stall_threshold_ms
                || since_write_ms <= self.stall_threshold_ms
            {
                continue;
            }

            let silent_ms = if last_disk_write_ms > 0 {
                since_write_ms
            } else {
                since_start_ms
            };
            let stalled_secs = (silent_ms.max(0) / 1_000) as u64;
            stalled_cameras.push(StalledCamera {
                camera_id: cam_id,
                name: name.clone(),
                stalled_secs,
            });

            let can_restart = self
                .last_restart_ms
                .get(&cam_id)
                .is_none_or(|prev| now_ms.saturating_sub(*prev) >= self.restart_cooldown_ms);
            if can_restart {
                self.last_restart_ms.insert(cam_id, now_ms);
                to_restart.push((cam_id, name, stalled_secs));
            }
        }

        let health = RuntimeHealth {
            updated_at_ms: now_ms,
            stalled_cameras: stalled_cameras.clone(),
        };
        let data_dir = state.data_dir.clone();
        match tokio::task::spawn_blocking(move || write_runtime_health_atomic(&data_dir, &health))
            .await
        {
            Ok(Err(err)) => tracing::warn!("Không ghi được runtime-health.json: {err}"),
            Err(err) => tracing::warn!("Lỗi tác vụ ghi runtime-health.json: {err}"),
            Ok(Ok(())) => {}
        }

        let mut restarted_camera_ids = Vec::with_capacity(to_restart.len());
        for (cam_id, name, stalled_secs) in to_restart {
            tracing::warn!(
                "Camera #{} ('{}') bị kẹt ghi hình âm thầm ({}s không ghi đĩa) — tự khởi động lại worker",
                cam_id,
                name,
                stalled_secs
            );
            state.event_bus.publish(SystemEvent::RecordingStalled {
                camera_id: cam_id,
                camera_name: name.clone(),
                stalled_secs,
                restarted: true,
                timestamp_ms: now_ms,
            });
            log_audit_event(
                &state.writer,
                None,
                "system",
                "hardware",
                "recording_stalled",
                Some(cam_id.to_string()),
                "127.0.0.1",
                serde_json::json!({
                    "camera_id": cam_id,
                    "camera_name": name,
                    "stalled_secs": stalled_secs,
                    "restarted": true
                }),
            );
            if let Err(err) = restart_camera_worker(state, cam_id).await {
                tracing::warn!(
                    "Khởi động lại worker cho camera kẹt #{} thất bại: {}",
                    cam_id,
                    err
                );
            }
            restarted_camera_ids.push(cam_id);
        }

        StallCheckOutcome {
            stalled_cameras,
            restarted_camera_ids,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rusqlite::params;
    use tempfile::TempDir;

    use super::{DEFAULT_STALL_THRESHOLD_MS, StallTracker};
    use crate::app_state::AppState;
    use crate::config::app_config::bootstrap_system;
    use crate::config::hardware_profile::HardwareProfile;
    use crate::db::db_batch_writer::DbBatchWriter;
    use crate::db::sqlite_pool::SqlitePool;
    use crate::modules::ingest::media_hub::MediaHub;
    use crate::modules::ingest::media_packet::{StreamCodecInfo, VideoCodecType};

    #[tokio::test]
    async fn stall_tracker_skips_events_only_cameras_without_false_alerts() {
        let dir = TempDir::new().unwrap();
        let pool = Arc::new(SqlitePool::open_with_ram_mb(dir.path(), 956).unwrap());
        let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
        let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
            .await
            .unwrap();
        let state = AppState::from_bootstrap(
            dir.path().to_path_buf(),
            pool.clone(),
            writer.clone(),
            boot,
            HardwareProfile::cached(),
        )
        .unwrap();

        let cam_id: i64 = writer
            .exec_immediate(|conn| {
                let vol_id: i64 =
                    conn.query_row("SELECT id FROM storage_volumes LIMIT 1", [], |r| r.get(0))?;
                conn.execute(
                    "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, record_mode, storage_volume_id, enabled, created_at) \
                     VALUES('cam-ev-only', 'EventsOnlyCam', '10.0.0.5', 'rtsp://10.0.0.5/1', 'events_only', ?1, 1, 1000)",
                    params![vol_id],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
            .unwrap();

        let codec = StreamCodecInfo {
            video_codec: VideoCodecType::H264,
            width: 1280,
            height: 720,
            fps: 15,
            video_sample_entry: Vec::new(),
            pixel_aspect_ratio: None,
            param_fingerprint: b"ev-only".to_vec(),
            audio_codec: None,
            audio_sample_rate: 0,
            audio_channels: 0,
            audio_sample_entry: None,
        };
        let t0 = 1_797_000_000_000i64;
        let (hub, _tx) = MediaHub::start_synthetic(cam_id, codec, Vec::new());
        hub.set_recording_health_for_test(
            t0 - DEFAULT_STALL_THRESHOLD_MS - 60_000,
            t0 - DEFAULT_STALL_THRESHOLD_MS - 60_000,
            false,
        );
        state.media_hubs.lock().await.insert(cam_id, hub);

        let mut tracker = StallTracker::new();
        let outcome = tracker.evaluate_and_recover_at(&state, t0).await;
        assert!(outcome.stalled_cameras.is_empty());
        assert!(outcome.restarted_camera_ids.is_empty());

        if let Some(hub) = state.media_hubs.lock().await.remove(&cam_id) {
            hub.stop().await;
        }
        writer.shutdown().await;
    }
}
