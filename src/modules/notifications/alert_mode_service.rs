use std::sync::atomic::Ordering;

use rusqlite::params;
use serde::Serialize;
use serde_json::json;

use crate::app_state::AppState;
use crate::config::app_config::{get_setting, read_system_settings};
use crate::events::system_event::SystemEvent;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::unix_now_ms;

use super::alert_mode_snapshot::AlertModeSnapshot;

/// Updates the shared in-memory `AlertModeSnapshot` cache so ingest hot-loops never query SQLite.
pub fn sync_alert_mode_cache(state: &AppState, alert_mode: &str, alerts_snoozed_until_ms: i64) {
    if let Ok(mut guard) = state.alert_mode_cache.write() {
        *guard = AlertModeSnapshot::new(alert_mode, alerts_snoozed_until_ms);
    }
}

/// Reloads `alert_mode` and `alerts_snoozed_until_ms` from SQLite into `AppState.alert_mode_cache`.
pub fn reload_alert_mode_cache_from_db(state: &AppState) -> Result<(), AppError> {
    let sys = state.pool.read(read_system_settings)?;
    sync_alert_mode_cache(state, &sys.alert_mode, sys.alerts_snoozed_until_ms);
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct AlertModeStateDto {
    pub alert_mode: String,
    pub alerts_snoozed_until_ms: i64,
    pub is_snoozed: bool,
    pub snooze_remaining_secs: i64,
    pub eco_power_save: bool,
}

/// Shared alert suppression rule:
/// - Never halts 24/7 or event-triggered disk recording or DB event persistence.
/// - Suppresses external push/alarm escalation during active Snooze or `'home'` mode motion alerts.
pub fn should_suppress_external_alert(
    alert_mode: &str,
    snoozed_until_ms: i64,
    event_type: &str,
    now_ms: i64,
) -> bool {
    if snoozed_until_ms > now_ms {
        return true;
    }
    alert_mode == "home" && matches!(event_type, "motion" | "onvif")
}

pub fn read_alert_mode_state(state: &AppState) -> Result<AlertModeStateDto, AppError> {
    let now_ms = unix_now_ms();
    let (alert_mode, snoozed_until) = state.pool.read(|conn| {
        let mode = get_setting(conn, "alert_mode")?.unwrap_or_else(|| "away".to_string());
        let snooze = get_setting(conn, "alerts_snoozed_until_ms")?
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        Ok((mode, snooze))
    })?;
    let active_snooze = snoozed_until > now_ms;
    let remaining = if active_snooze {
        (snoozed_until - now_ms) / 1000
    } else {
        0
    };
    Ok(AlertModeStateDto {
        alert_mode,
        alerts_snoozed_until_ms: if active_snooze { snoozed_until } else { 0 },
        is_snoozed: active_snooze,
        snooze_remaining_secs: remaining,
        eco_power_save: state.eco_power_save.load(Ordering::Relaxed),
    })
}

pub async fn set_alert_mode(
    state: &AppState,
    actor: &AuthUser,
    mode: &str,
) -> Result<AlertModeStateDto, AppError> {
    let normalized = mode.trim().to_ascii_lowercase();
    if !matches!(normalized.as_str(), "home" | "away" | "night") {
        return Err(AppError::BadRequest(
            "alert_mode phải là home | away | night".into(),
        ));
    }
    let now_ms = unix_now_ms();
    let mode_c = normalized.clone();
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO settings(key, value, value_type, updated_at) VALUES('alert_mode', ?1, 'string', ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![mode_c, now_ms],
            )?;
            Ok(())
        })
        .await?;

    let dto = read_alert_mode_state(state)?;
    sync_alert_mode_cache(state, &dto.alert_mode, dto.alerts_snoozed_until_ms);
    state.event_bus.publish(SystemEvent::AlertModeChanged {
        alert_mode: dto.alert_mode.clone(),
        alerts_snoozed_until_ms: dto.alerts_snoozed_until_ms,
        is_snoozed: dto.is_snoozed,
    });
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "notifications",
        "alert_mode_changed",
        None,
        &actor.client_ip,
        json!({ "alert_mode": normalized }),
    );
    Ok(dto)
}

pub async fn snooze_alerts(
    state: &AppState,
    actor: &AuthUser,
    duration_minutes: i64,
) -> Result<AlertModeStateDto, AppError> {
    if !(0..=1440).contains(&duration_minutes) {
        return Err(AppError::BadRequest(
            "duration_minutes phải nằm trong khoảng 0..=1440".into(),
        ));
    }
    let now_ms = unix_now_ms();
    let until_ms = if duration_minutes == 0 {
        0
    } else {
        now_ms + duration_minutes * 60_000
    };

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO settings(key, value, value_type, updated_at) VALUES('alerts_snoozed_until_ms', ?1, 'int', ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![until_ms.to_string(), now_ms],
            )?;
            Ok(())
        })
        .await?;

    let dto = read_alert_mode_state(state)?;
    sync_alert_mode_cache(state, &dto.alert_mode, dto.alerts_snoozed_until_ms);
    state.event_bus.publish(SystemEvent::AlertModeChanged {
        alert_mode: dto.alert_mode.clone(),
        alerts_snoozed_until_ms: dto.alerts_snoozed_until_ms,
        is_snoozed: dto.is_snoozed,
    });
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        &actor.username,
        "notifications",
        if duration_minutes == 0 {
            "alerts_snooze_cancelled"
        } else {
            "alerts_snoozed"
        },
        None,
        &actor.client_ip,
        json!({ "duration_minutes": duration_minutes, "alerts_snoozed_until_ms": until_ms }),
    );
    Ok(dto)
}
