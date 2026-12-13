use std::collections::HashMap;
use std::time::{Duration, Instant};

use quick_xml::Reader;
use quick_xml::events::Event;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use tokio::task::JoinHandle;
use url::Url;
use uuid::Uuid;

use crate::app_state::AppState;
use crate::events::system_event::SystemEvent;
use crate::modules::discovery::onvif_soap_client::{
    extract_first_tag_value, send_onvif_soap_with_timeout,
};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::decrypt_secret;
use crate::utils::ssrf_guard::validate_probe_url;
use crate::utils::time_formatter::unix_now_ms;

const PULL_CREATE_BODY: &str = r#"<tev:CreatePullPointSubscription xmlns:tev="http://www.onvif.org/ver10/events/wsdl"><tev:InitialTerminationTime>PT60S</tev:InitialTerminationTime></tev:CreatePullPointSubscription>"#;
const PULL_MESSAGES_BODY: &str = r#"<tev:PullMessages xmlns:tev="http://www.onvif.org/ver10/events/wsdl"><tev:Timeout>PT15S</tev:Timeout><tev:MessageLimit>16</tev:MessageLimit></tev:PullMessages>"#;
const RENEW_BODY: &str = r#"<wsnt:Renew xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2"><wsnt:TerminationTime>PT60S</wsnt:TerminationTime></wsnt:Renew>"#;
const UNSUBSCRIBE_BODY: &str =
    r#"<wsnt:Unsubscribe xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2"/>"#;

#[derive(Debug, Clone, Serialize)]
pub struct OnvifEventsTestResultDto {
    pub supported: bool,
    pub endpoint: String,
    pub latency_ms: u64,
    pub message: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOnvifNotification {
    pub event_type: String,
    pub label: String,
    pub severity: String,
    pub severity_code: i64,
    pub topic: String,
    pub active_state: bool,
    pub source_token: String,
}

#[derive(Debug, Default)]
pub struct EventDedupState {
    active_by_key: HashMap<String, bool>,
    last_emit_ms: HashMap<String, i64>,
}

impl EventDedupState {
    pub fn should_record_notification(
        &mut self,
        notif: &ParsedOnvifNotification,
        now_ms: i64,
    ) -> bool {
        let key = format!("{}:{}", notif.topic, notif.source_token);
        if !notif.active_state {
            self.active_by_key.insert(key, false);
            return false;
        }
        let was_active = self.active_by_key.get(&key).copied().unwrap_or(false);
        let prev_ms = self.last_emit_ms.get(&key).copied().unwrap_or(0);
        if was_active && (now_ms - prev_ms) < 15_000 {
            return false;
        }
        self.active_by_key.insert(key.clone(), true);
        self.last_emit_ms.insert(key, now_ms);
        true
    }
}

pub fn sanitise_topic(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.len() <= 120 {
        cleaned
    } else {
        cleaned.chars().take(120).collect()
    }
}

pub fn parse_pull_point_address(xml: &str) -> Option<String> {
    extract_first_tag_value(xml, "Address")
}

pub fn parse_pull_messages_notifications(xml: &str) -> Vec<ParsedOnvifNotification> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut out = Vec::new();

    let mut in_msg = false;
    let mut in_topic = false;
    let mut raw_topic = String::new();
    let mut active_state = true;
    let mut source_token = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                if name.eq_ignore_ascii_case("NotificationMessage") {
                    in_msg = true;
                    raw_topic.clear();
                    active_state = true;
                    source_token.clear();
                } else if in_msg && name.eq_ignore_ascii_case("Topic") {
                    in_topic = true;
                } else if in_msg && name.eq_ignore_ascii_case("SimpleItem") {
                    inspect_simple_item(&e, &mut active_state, &mut source_token);
                }
            }
            Ok(Event::Empty(e)) => {
                if in_msg {
                    let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                    if name.eq_ignore_ascii_case("SimpleItem") {
                        inspect_simple_item(&e, &mut active_state, &mut source_token);
                    }
                }
            }
            Ok(Event::Text(e)) if in_msg && in_topic => {
                if let Ok(t) = e.unescape() {
                    raw_topic.push_str(t.trim());
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                if name.eq_ignore_ascii_case("Topic") {
                    in_topic = false;
                } else if name.eq_ignore_ascii_case("NotificationMessage") && in_msg {
                    in_msg = false;
                    let topic = sanitise_topic(&raw_topic);
                    let (event_type, label, severity, severity_code) = classify_topic(&topic);
                    out.push(ParsedOnvifNotification {
                        event_type: event_type.to_string(),
                        label: label.to_string(),
                        severity: severity.to_string(),
                        severity_code,
                        topic: if topic.is_empty() {
                            "onvif/event".to_string()
                        } else {
                            topic
                        },
                        active_state,
                        source_token: sanitise_topic(&source_token),
                    });
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

fn inspect_simple_item(
    e: &quick_xml::events::BytesStart<'_>,
    active_state: &mut bool,
    source_token: &mut String,
) {
    let mut attr_name = String::new();
    let mut attr_val = String::new();
    for attr in e.attributes().flatten() {
        let key = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
        let val = String::from_utf8_lossy(&attr.value).to_string();
        if key == "name" {
            attr_name = val;
        } else if key == "value" {
            attr_val = val;
        }
    }
    let k_lower = attr_name.to_ascii_lowercase();
    let v_lower = attr_val.trim().to_ascii_lowercase();
    if matches!(
        k_lower.as_str(),
        "ismotion"
            | "state"
            | "active"
            | "triggered"
            | "logicalstate"
            | "isinside"
            | "ispeople"
            | "isperson"
            | "ishuman"
    ) {
        if v_lower == "false" || v_lower == "0" || v_lower == "inactive" {
            *active_state = false;
        } else if v_lower == "true" || v_lower == "1" || v_lower == "active" {
            *active_state = true;
        }
    } else if source_token.is_empty()
        && matches!(
            k_lower.as_str(),
            "videosourceconfigurationtoken" | "videosource" | "rule" | "source" | "objectid"
        )
    {
        *source_token = attr_val;
    }
}

fn classify_topic(topic: &str) -> (&'static str, &'static str, &'static str, i64) {
    let lower = topic.to_ascii_lowercase();
    if lower.contains("tamper") || lower.contains("obstruction") || lower.contains("defocus") {
        ("tamper", "tamper", "crit", 3)
    } else if lower.contains("line") || lower.contains("tripwire") || lower.contains("cross") {
        ("onvif", "line_crossing", "warn", 2)
    } else if lower.contains("intrusion") || lower.contains("region") || lower.contains("field") {
        ("onvif", "intrusion", "crit", 3)
    } else if lower.contains("peopledetector")
        || lower.contains("people")
        || lower.contains("person")
        || lower.contains("human")
    {
        ("onvif", "person", "warn", 2)
    } else if lower.contains("motion") || lower.contains("celldetector") {
        ("motion", "motion", "warn", 2)
    } else {
        ("onvif", "onvif_event", "info", 1)
    }
}

pub async fn process_incoming_camera_event(
    state: &AppState,
    camera_id: i64,
    notif: &ParsedOnvifNotification,
    now_ms: i64,
) -> Result<i64, AppError> {
    let cam_cfg = state.pool.read(|conn| {
        conn.query_row(
            "SELECT record_mode, post_record_secs FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(AppError::from)
    })?;
    let Some((record_mode, post_record_secs)) = cam_cfg else {
        return Err(AppError::NotFound(format!("Camera #{camera_id} not found")));
    };

    let trigger_until_ms = now_ms + (post_record_secs.clamp(5, 300) * 1000);
    let hub_seg_id = {
        let hubs = state.media_hubs.lock().await;
        if let Some(hub) = hubs.get(&camera_id) {
            hub.trigger_event_recording(trigger_until_ms);
            hub.active_segment_id()
        } else {
            None
        }
    };

    let segment_id = match hub_seg_id {
        Some(id) => Some(id),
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
    let topic_clean = sanitise_topic(&notif.topic);
    let desc = if notif.source_token.is_empty() {
        topic_clean.clone()
    } else {
        format!("{} ({})", topic_clean, notif.source_token)
    };
    let meta_json = serde_json::json!({
        "topic": topic_clean,
        "severity": notif.severity,
        "severity_code": notif.severity_code,
        "source_token": notif.source_token,
        "description": desc,
        "source": "onvif_pullpoint",
        "active": notif.active_state,
    })
    .to_string();

    let ev_type_c = notif.event_type.clone();
    let label_c = notif.label.clone();
    let sev_code = notif.severity_code;
    let meta_c = meta_json.clone();
    let uuid_c = event_uuid.clone();
    let end_ms = trigger_until_ms;

    let writer = state.writer.clone();
    let event_id = tokio::task::spawn_blocking(move || {
        writer.exec_blocking(move |conn| {
            conn.execute(
                "INSERT INTO events \
                 (event_uuid, camera_id, segment_id, event_type, label, confidence, start_time_ms, end_time_ms, metadata_json, is_pinned, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 1.0, ?6, ?7, ?8, 0, ?9)",
                params![uuid_c, camera_id, segment_id, ev_type_c, label_c, now_ms, end_ms, meta_c, now_ms],
            )?;
            let eid = conn.last_insert_rowid();
            if let Some(sid) = segment_id {
                conn.execute(
                    "UPDATE recording_segments SET has_events = 1, \
                     max_event_severity = MAX(max_event_severity, ?1) \
                     WHERE id = ?2",
                    params![sev_code, sid],
                )?;
            }
            Ok(eid)
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("Lỗi tác vụ ghi CSDL: {e}")))??;

    state.event_bus.publish(SystemEvent::CameraEvent {
        event_uuid,
        camera_id,
        segment_id,
        event_type: notif.event_type.clone(),
        label: notif.label.clone(),
        confidence: 1.0,
        start_time_ms: now_ms,
    });

    if record_mode == "events_only" {
        state
            .event_bus
            .publish(SystemEvent::CameraRecordingTriggered {
                camera_id,
                active_until_ms: trigger_until_ms,
            });
    }

    if notif.active_state
        && !state
            .eco_power_save
            .load(std::sync::atomic::Ordering::Relaxed)
    {
        let st = state.clone();
        state.task_manager.spawn_limited(async move {
            if let Ok(jpeg) =
                crate::modules::streaming::snapshot_service::fetch_camera_snapshot(&st, camera_id)
                    .await
            {
                let eco = st.eco_power_save.load(std::sync::atomic::Ordering::Relaxed);
                let _ = st
                    .plugin_manager
                    .enqueue_frame(eco, camera_id, jpeg, "onvif")
                    .await;
            }
        });
    }

    Ok(event_id)
}

fn rewrite_subscription_url(base_events_xaddr: &str, raw_sub_addr: &str) -> String {
    let Ok(base) = Url::parse(base_events_xaddr) else {
        return raw_sub_addr.to_string();
    };
    let Ok(mut sub) = Url::parse(raw_sub_addr) else {
        return raw_sub_addr.to_string();
    };
    if let Some(host) = base.host_str() {
        let _ = sub.set_host(Some(host));
        let _ = sub.set_port(base.port());
    }
    sub.to_string()
}

pub async fn test_onvif_pullpoint_support(
    events_xaddr: &str,
    username: &str,
    password: &str,
) -> OnvifEventsTestResultDto {
    let endpoint = events_xaddr.trim().to_string();
    if endpoint.is_empty() || validate_probe_url(&endpoint).is_err() {
        return OnvifEventsTestResultDto {
            supported: false,
            endpoint,
            latency_ms: 0,
            message: "URL ONVIF Events không hợp lệ hoặc bị chặn SSRF".into(),
            detail: None,
        };
    }

    let started = Instant::now();
    let res = send_onvif_soap_with_timeout(
        &endpoint,
        username,
        password,
        PULL_CREATE_BODY,
        Duration::from_secs(5),
    )
    .await;
    let latency_ms = started.elapsed().as_millis() as u64;

    match res {
        Ok(xml) => {
            let lower = xml.to_ascii_lowercase();
            if lower.contains(":fault>") || lower.contains("<fault>") {
                let reason = extract_first_tag_value(&xml, "Text")
                    .or_else(|| extract_first_tag_value(&xml, "Reason"));
                return OnvifEventsTestResultDto {
                    supported: false,
                    endpoint,
                    latency_ms,
                    message: "Camera không hỗ trợ PullPoint Events (SOAP Fault)".into(),
                    detail: reason,
                };
            }

            if let Some(raw_sub) = parse_pull_point_address(&xml) {
                let sub_url = rewrite_subscription_url(&endpoint, &raw_sub);
                let _ = send_onvif_soap_with_timeout(
                    &sub_url,
                    username,
                    password,
                    UNSUBSCRIBE_BODY,
                    Duration::from_secs(2),
                )
                .await;
                return OnvifEventsTestResultDto {
                    supported: true,
                    endpoint,
                    latency_ms,
                    message: format!("Hỗ trợ ONVIF PullPoint Events ({latency_ms} ms)"),
                    detail: Some(sub_url),
                };
            }

            OnvifEventsTestResultDto {
                supported: true,
                endpoint,
                latency_ms,
                message: format!("Hỗ trợ ONVIF PullPoint Events ({latency_ms} ms)"),
                detail: None,
            }
        }
        Err(AppError::Unauthorized(msg)) => OnvifEventsTestResultDto {
            supported: false,
            endpoint,
            latency_ms,
            message: "Sai thông tin xác thực ONVIF (HTTP 401)".into(),
            detail: Some(msg),
        },
        Err(err) => {
            let err_str = err.to_string();
            let lower = err_str.to_ascii_lowercase();
            let message = if lower.contains("hết thời gian") || lower.contains("timed out") {
                "Hết thời gian kết nối tới cổng ONVIF Events (5s)".to_string()
            } else if lower.contains("refused") || lower.contains("lỗi kết nối") {
                "Camera từ chối kết nối HTTP tới cổng ONVIF Events".to_string()
            } else if lower.contains("404") || lower.contains("400") || lower.contains("500") {
                "Camera không hỗ trợ ONVIF PullPoint trên đường dẫn này".to_string()
            } else {
                "Không thể kết nối ONVIF PullPoint Events".to_string()
            };
            OnvifEventsTestResultDto {
                supported: false,
                endpoint,
                latency_ms,
                message,
                detail: Some(err_str),
            }
        }
    }
}

pub fn compute_onvif_retry_backoff(attempt: u32) -> Duration {
    let secs = (1u64 << attempt.min(9)).min(300);
    Duration::from_secs(secs)
}

fn is_soap_fault(xml: &str) -> bool {
    let lower = xml.to_ascii_lowercase();
    lower.contains(":fault>") || lower.contains("<fault>")
}

async fn sleep_or_shutdown(state: &AppState, dur: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(dur) => false,
        _ = state.shutdown_notify.notified() => true,
    }
}

pub fn spawn_onvif_event_listener(
    state: AppState,
    camera_id: i64,
    events_xaddr: String,
    username: String,
    password_enc: String,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let password = decrypt_secret(&state.master_enc_key, &password_enc).unwrap_or_default();
        let mut dedup = EventDedupState::default();
        let mut attempt = 0u32;

        loop {
            let create_res = tokio::select! {
                res = send_onvif_soap_with_timeout(
                    &events_xaddr,
                    &username,
                    &password,
                    PULL_CREATE_BODY,
                    Duration::from_secs(6),
                ) => res,
                _ = state.shutdown_notify.notified() => break,
            };

            match create_res {
                Ok(sub_xml) if is_soap_fault(&sub_xml) => {
                    if attempt == 0 || attempt.is_multiple_of(10) {
                        tracing::warn!(
                            "Camera #{camera_id} ONVIF CreatePullPointSubscription SOAP Fault (attempt {})",
                            attempt + 1
                        );
                    }
                    let wait = compute_onvif_retry_backoff(attempt);
                    attempt = attempt.saturating_add(1);
                    if sleep_or_shutdown(&state, wait).await {
                        break;
                    }
                }
                Ok(sub_xml) => {
                    let sub_url = parse_pull_point_address(&sub_xml)
                        .map(|a| rewrite_subscription_url(&events_xaddr, &a))
                        .unwrap_or_else(|| events_xaddr.clone());

                    let mut last_renew_ms = unix_now_ms();
                    let mut received_pull_ok = false;
                    let mut stopped = false;

                    loop {
                        if unix_now_ms() - last_renew_ms >= 40_000 {
                            let renew_res = tokio::select! {
                                res = send_onvif_soap_with_timeout(
                                    &sub_url,
                                    &username,
                                    &password,
                                    RENEW_BODY,
                                    Duration::from_secs(5),
                                ) => res,
                                _ = state.shutdown_notify.notified() => {
                                    stopped = true;
                                    break;
                                }
                            };
                            if let Err(err) = renew_res {
                                tracing::debug!(
                                    "Camera #{camera_id} ONVIF PullPoint Renew error: {}",
                                    crate::utils::crypto_helper::redact_url_credentials(
                                        &err.to_string()
                                    )
                                );
                                break;
                            }
                            last_renew_ms = unix_now_ms();
                        }

                        let pull_res = tokio::select! {
                            res = send_onvif_soap_with_timeout(
                                &sub_url,
                                &username,
                                &password,
                                PULL_MESSAGES_BODY,
                                Duration::from_secs(20),
                            ) => res,
                            _ = state.shutdown_notify.notified() => {
                                stopped = true;
                                break;
                            }
                        };

                        match pull_res {
                            Ok(pull_xml) if !is_soap_fault(&pull_xml) => {
                                received_pull_ok = true;
                                attempt = 0;
                                let now_ms = unix_now_ms();
                                let notifs = parse_pull_messages_notifications(&pull_xml);
                                for n in notifs {
                                    if dedup.should_record_notification(&n, now_ms)
                                        && let Err(err) = process_incoming_camera_event(
                                            &state, camera_id, &n, now_ms,
                                        )
                                        .await
                                    {
                                        tracing::warn!(
                                            "Camera #{camera_id} event persist error: {}",
                                            crate::utils::crypto_helper::redact_url_credentials(
                                                &err.to_string()
                                            )
                                        );
                                    }
                                }
                            }
                            Ok(_) => {
                                tracing::debug!(
                                    "Camera #{camera_id} PullMessages returned SOAP Fault; backing off"
                                );
                                break;
                            }
                            Err(err) => {
                                tracing::debug!(
                                    "Camera #{camera_id} PullMessages exited ({}); backing off",
                                    crate::utils::crypto_helper::redact_url_credentials(
                                        &err.to_string()
                                    )
                                );
                                break;
                            }
                        }
                    }

                    if stopped {
                        let _ = send_onvif_soap_with_timeout(
                            &sub_url,
                            &username,
                            &password,
                            UNSUBSCRIBE_BODY,
                            Duration::from_secs(2),
                        )
                        .await;
                        break;
                    }

                    let wait = if received_pull_ok {
                        Duration::from_secs(1)
                    } else {
                        let d = compute_onvif_retry_backoff(attempt);
                        attempt = attempt.saturating_add(1);
                        d
                    };
                    if sleep_or_shutdown(&state, wait).await {
                        break;
                    }
                }
                Err(err) => {
                    if attempt == 0 || attempt.is_multiple_of(10) {
                        tracing::warn!(
                            "Camera #{camera_id} ONVIF CreatePullPointSubscription failed (attempt {}): {}",
                            attempt + 1,
                            crate::utils::crypto_helper::redact_url_credentials(&err.to_string())
                        );
                    }
                    let backoff = compute_onvif_retry_backoff(attempt);
                    attempt = attempt.saturating_add(1);
                    if sleep_or_shutdown(&state, backoff).await {
                        break;
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onvif_retry_backoff_grows_exponentially_and_caps_at_300s() {
        assert_eq!(compute_onvif_retry_backoff(0), Duration::from_secs(1));
        assert_eq!(compute_onvif_retry_backoff(1), Duration::from_secs(2));
        assert_eq!(compute_onvif_retry_backoff(2), Duration::from_secs(4));
        assert_eq!(compute_onvif_retry_backoff(5), Duration::from_secs(32));
        assert_eq!(compute_onvif_retry_backoff(8), Duration::from_secs(256));
        assert_eq!(compute_onvif_retry_backoff(9), Duration::from_secs(300));
        assert_eq!(compute_onvif_retry_backoff(50), Duration::from_secs(300));
    }
}
