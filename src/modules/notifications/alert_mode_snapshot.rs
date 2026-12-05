use super::alert_mode_service::should_suppress_external_alert;

/// In-memory snapshot of the global alert mode & snooze deadline stored in `AppState`,
/// eliminating synchronous SQLite reads inside high-frequency camera ingest hot-loops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertModeSnapshot {
    pub alert_mode: String,
    pub alerts_snoozed_until_ms: i64,
}

impl AlertModeSnapshot {
    pub fn new(alert_mode: impl Into<String>, alerts_snoozed_until_ms: i64) -> Self {
        let raw = alert_mode.into();
        let normalized = raw.trim().to_ascii_lowercase();
        let valid_mode = if matches!(normalized.as_str(), "home" | "away" | "night") {
            normalized
        } else {
            "away".to_string()
        };
        Self {
            alert_mode: valid_mode,
            alerts_snoozed_until_ms: alerts_snoozed_until_ms.max(0),
        }
    }

    pub fn is_suppressed(&self, event_type: &str, now_ms: i64) -> bool {
        should_suppress_external_alert(
            &self.alert_mode,
            self.alerts_snoozed_until_ms,
            event_type,
            now_ms,
        )
    }
}

impl Default for AlertModeSnapshot {
    fn default() -> Self {
        Self {
            alert_mode: "away".to_string(),
            alerts_snoozed_until_ms: 0,
        }
    }
}
