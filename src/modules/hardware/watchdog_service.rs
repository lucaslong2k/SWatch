use std::sync::atomic::Ordering;
use std::time::Duration;

use rusqlite::params;
use serde::Serialize;

use crate::app_state::AppState;
use crate::config::config_backup_service::{
    AutoBackupReason, run_auto_config_backup, should_run_daily_auto_backup,
};
use crate::config::hardware_profile::HardwareProfile;
use crate::events::system_event::SystemEvent;
use crate::middlewares::audit_logger::log_audit_event;
use crate::utils::systemd_notify::notify_watchdog;
use crate::utils::time_formatter::unix_now_ms;

use super::power_supply_monitor::{read_host_cpu_temp_c, read_host_power_supply};
use super::recording_stall_monitor::StallTracker;
use super::smart_disk_monitor::{SmartDiskReport, scan_volume_smart_disks};

const THERMAL_WARN_THRESHOLD_C: f64 = 80.0;
const THERMAL_CLEAR_THRESHOLD_C: f64 = 75.0;
const WRITER_PING_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Serialize, Default)]
pub struct HardwareHealthSnapshot {
    pub updated_at_ms: i64,
    pub ac_online: bool,
    pub has_battery: bool,
    pub battery_pct: Option<f64>,
    pub battery_status: Option<String>,
    pub eco_power_save: bool,
    pub emergency_flushed_at_ms: Option<i64>,
    pub cpu_temp_c: Option<f64>,
    pub thermal_warning: bool,
    pub smart_disks: Vec<SmartDiskReport>,
}

pub async fn trigger_emergency_battery_flush(state: &AppState, battery_pct: f64) -> usize {
    let mut flushed = 0usize;
    {
        let hubs = state.media_hubs.lock().await;
        for hub in hubs.values() {
            hub.trigger_emergency_flush();
            flushed += 1;
        }
    }
    {
        let sub_hubs = state.sub_media_hubs.lock().await;
        for hub in sub_hubs.values() {
            hub.trigger_emergency_flush();
        }
    }

    if flushed > 0 {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    if let Err(err) = state.pool.checkpoint_truncate() {
        tracing::warn!("Emergency WAL checkpoint failed: {err}");
    }

    let now_ms = unix_now_ms();
    if let Ok(mut snap) = state.hardware_snapshot.write() {
        snap.emergency_flushed_at_ms = Some(now_ms);
    }
    state
        .event_bus
        .publish(SystemEvent::EmergencyBatteryFlushTriggered {
            battery_pct,
            flushed_hubs: flushed,
            timestamp_ms: now_ms,
        });
    log_audit_event(
        &state.writer,
        None,
        "system",
        "hardware",
        "emergency_battery_flush",
        None,
        "127.0.0.1",
        serde_json::json!({ "battery_pct": battery_pct, "flushed_hubs": flushed }),
    );
    flushed
}

pub async fn poll_power_and_thermal_once(
    state: &AppState,
    prev_ac_online: &mut Option<bool>,
    flush_latched: &mut bool,
    last_thermal_warn_ms: &mut i64,
) -> HardwareHealthSnapshot {
    let (low_battery_pct, eco_auto) = state
        .watchdog_settings
        .read()
        .map(|cfg| (cfg.low_battery_pct as f64, cfg.eco_mode_auto))
        .unwrap_or((10.0, true));

    let pwr = read_host_power_supply();
    let cpu_temp = read_host_cpu_temp_c();
    let now_ms = unix_now_ms();

    let mut eco_active = state.eco_power_save.load(Ordering::Relaxed);
    if pwr.has_battery {
        if prev_ac_online.unwrap_or(true) && !pwr.ac_online {
            if eco_auto {
                eco_active = true;
                state.eco_power_save.store(true, Ordering::SeqCst);
            }
            state.event_bus.publish(SystemEvent::PowerAcLost {
                battery_pct: pwr.battery_pct,
                eco_power_save: eco_active,
                timestamp_ms: now_ms,
            });
            log_audit_event(
                &state.writer,
                None,
                "system",
                "hardware",
                "power_ac_lost",
                None,
                "127.0.0.1",
                serde_json::json!({ "battery_pct": pwr.battery_pct, "eco_power_save": eco_active }),
            );
        } else if *prev_ac_online == Some(false) && pwr.ac_online {
            eco_active = false;
            *flush_latched = false;
            state.eco_power_save.store(false, Ordering::SeqCst);
            state.event_bus.publish(SystemEvent::PowerAcRestored {
                battery_pct: pwr.battery_pct,
                eco_power_save: false,
                timestamp_ms: now_ms,
            });
            log_audit_event(
                &state.writer,
                None,
                "system",
                "hardware",
                "power_ac_restored",
                None,
                "127.0.0.1",
                serde_json::json!({ "battery_pct": pwr.battery_pct }),
            );
        } else if !pwr.ac_online && eco_auto && !eco_active {
            eco_active = true;
            state.eco_power_save.store(true, Ordering::SeqCst);
        }

        if !pwr.ac_online {
            if let Some(pct) = pwr.battery_pct {
                if pct <= low_battery_pct && !*flush_latched {
                    *flush_latched = true;
                    trigger_emergency_battery_flush(state, pct).await;
                } else if pct >= low_battery_pct + 5.0 {
                    *flush_latched = false;
                }
            }
        } else {
            *flush_latched = false;
        }
    } else if eco_active {
        eco_active = false;
        state.eco_power_save.store(false, Ordering::SeqCst);
    }
    *prev_ac_online = Some(pwr.ac_online);

    let mut thermal_warning = cpu_temp.is_some_and(|t| t >= THERMAL_WARN_THRESHOLD_C);
    if let Some(temp_c) = cpu_temp {
        if temp_c >= THERMAL_WARN_THRESHOLD_C {
            if now_ms - *last_thermal_warn_ms >= 300_000 {
                *last_thermal_warn_ms = now_ms;
                state.event_bus.publish(SystemEvent::ThermalWarning {
                    cpu_temp_c: temp_c,
                    threshold_c: THERMAL_WARN_THRESHOLD_C,
                    timestamp_ms: now_ms,
                });
            }
        } else if temp_c < THERMAL_CLEAR_THRESHOLD_C {
            thermal_warning = false;
        }
    }

    let mut next = state
        .hardware_snapshot
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    next.updated_at_ms = now_ms;
    next.ac_online = pwr.ac_online;
    next.has_battery = pwr.has_battery;
    next.battery_pct = pwr.battery_pct;
    next.battery_status = pwr.battery_status;
    next.eco_power_save = eco_active;
    next.cpu_temp_c = cpu_temp;
    next.thermal_warning = thermal_warning;

    if let Ok(mut guard) = state.hardware_snapshot.write() {
        *guard = next.clone();
    }
    next
}

pub fn is_camera_status_active(status: &str) -> bool {
    matches!(status, "recording" | "online")
}

pub async fn send_watchdog_heartbeat(state: &AppState) -> bool {
    if !state.writer.ping(WRITER_PING_TIMEOUT).await {
        tracing::warn!("DbBatchWriter không phản hồi ping watchdog — bỏ qua nhịp WATCHDOG=1");
        return false;
    }
    notify_watchdog()
}

async fn record_system_health_sample(state: &AppState, snap: &HardwareHealthSnapshot) {
    let hw = HardwareProfile::cached();
    let (active_cams, write_bps): (i64, i64) = {
        let hubs = state.media_hubs.lock().await;
        let mut active = 0i64;
        let mut total_bps = 0i64;
        for hub in hubs.values() {
            let st = hub.stats();
            if is_camera_status_active(&st.status) {
                active += 1;
                total_bps = total_bps.saturating_add((st.bitrate_bps / 8) as i64);
            }
        }
        (active, total_bps)
    };
    let retention_days = state
        .watchdog_settings
        .read()
        .map(|cfg| cfg.health_retention_days.clamp(1, 90))
        .unwrap_or(7);

    let ts = unix_now_ms();
    let cutoff = ts - retention_days * 86_400_000;
    let cpu_pct = hw.cpu_usage_pct;
    let mem_used_mb = hw.ram_used_mb as f64;
    let temp = snap.cpu_temp_c;
    let ac_online = i64::from(snap.ac_online);
    let bat_pct = snap.battery_pct;

    state.writer.enqueue_batch(move |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO system_health(\
             timestamp_ms, cpu_usage_pct, mem_used_mb, disk_write_bps, cpu_temp_c, \
             ac_online, battery_pct, active_cameras, dropped_frames) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)",
            params![
                ts,
                cpu_pct,
                mem_used_mb,
                write_bps,
                temp,
                ac_online,
                bat_pct,
                active_cams
            ],
        )?;
        conn.execute(
            "DELETE FROM system_health WHERE timestamp_ms < ?1",
            params![cutoff],
        )?;
        Ok(())
    });
}

pub async fn run_smart_scan_and_update(state: &AppState) -> Vec<SmartDiskReport> {
    let reports = scan_volume_smart_disks(state).await;
    let now_ms = unix_now_ms();
    for r in &reports {
        if matches!(r.status.as_str(), "warning" | "failing") {
            state.event_bus.publish(SystemEvent::DiskSmartWarning {
                device: r.device.clone(),
                status: r.status.clone(),
                temp_c: r.temp_c,
                reason: r
                    .message
                    .clone()
                    .unwrap_or_else(|| "S.M.A.R.T warning".to_string()),
                timestamp_ms: now_ms,
            });
        }
    }
    if let Ok(mut guard) = state.hardware_snapshot.write() {
        guard.smart_disks = reports.clone();
    }
    reports
}

pub fn spawn_watchdog_service(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut prev_ac: Option<bool> = None;
        let mut flush_latched = false;
        let mut last_thermal_warn = 0i64;
        let mut tick_count = 0u64;
        let mut stall_tracker = StallTracker::new();

        let _ = tokio::task::spawn_blocking(HardwareProfile::refresh_cache).await;
        let snap = poll_power_and_thermal_once(
            &state,
            &mut prev_ac,
            &mut flush_latched,
            &mut last_thermal_warn,
        )
        .await;
        record_system_health_sample(&state, &snap).await;
        let _ = run_smart_scan_and_update(&state).await;

        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            tick_count += 1;

            let _ = tokio::task::spawn_blocking(HardwareProfile::refresh_cache).await;
            let snap = poll_power_and_thermal_once(
                &state,
                &mut prev_ac,
                &mut flush_latched,
                &mut last_thermal_warn,
            )
            .await;

            if tick_count.is_multiple_of(3) {
                let _ = send_watchdog_heartbeat(&state).await;
            }
            if tick_count.is_multiple_of(6) {
                state.stream_tickets.prune_expired();
                let _ = stall_tracker.evaluate_and_recover(&state).await;
            }
            if tick_count.is_multiple_of(12) {
                record_system_health_sample(&state, &snap).await;
                if should_run_daily_auto_backup(&state, unix_now_ms())
                    && let Err(err) =
                        run_auto_config_backup(&state, AutoBackupReason::DailyIfChanged).await
                {
                    tracing::warn!("Sao lưu cấu hình tự động hằng ngày thất bại: {err}");
                }
            }
            if tick_count.is_multiple_of(4320) {
                let _ = run_smart_scan_and_update(&state).await;
            }
        }
    })
}
