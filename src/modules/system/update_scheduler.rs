use std::collections::BTreeSet;
use std::ffi::CStr;
use std::fs;
use std::path::Path;

use rand::Rng;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::config::app_config::get_setting;
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::unix_now_secs;

use super::update_manifest::normalize_update_policy;

pub const DEFAULT_UPDATE_POLICY: &str = "auto_apply";
pub const DEFAULT_CHECK_TIMES: [&str; 2] = ["00:00", "12:00"];
pub const MIN_CHECK_TIMES: usize = 1;
pub const MAX_CHECK_TIMES: usize = 4;
pub const MAX_JITTER_SECS: u64 = 300;
pub const GATE_RETRY_INTERVAL_MS: i64 = 15 * 60 * 1_000;
pub const GATE_MAX_DEFER_MS: i64 = 24 * 60 * 60 * 1_000;
const CLOCK_BACKWARD_RESET_THRESHOLD_MS: i64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocalClockTime {
    pub hour: u8,
    pub minute: u8,
}

impl LocalClockTime {
    pub fn format_hhmm(self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateScheduleConfig {
    pub policy: String,
    pub check_times: Vec<String>,
    pub local_timezone: String,
}

impl Default for UpdateScheduleConfig {
    fn default() -> Self {
        Self {
            policy: DEFAULT_UPDATE_POLICY.to_string(),
            check_times: DEFAULT_CHECK_TIMES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            local_timezone: detect_local_timezone_label(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeferDecision {
    Defer {
        first_deferred_at_ms: i64,
        next_retry_at_ms: i64,
    },
    ForceBypassAfter24h {
        elapsed_ms: i64,
    },
}

#[derive(Debug, Clone)]
pub struct UpdateScheduler {
    pub jitter_secs: u64,
}

impl Default for UpdateScheduler {
    fn default() -> Self {
        Self {
            jitter_secs: sample_jitter_secs(),
        }
    }
}

impl UpdateScheduler {
    pub fn with_jitter(jitter_secs: u64) -> Self {
        Self {
            jitter_secs: jitter_secs.min(MAX_JITTER_SECS),
        }
    }

    pub fn reroll_jitter(&mut self) -> u64 {
        self.jitter_secs = sample_jitter_secs();
        self.jitter_secs
    }

    pub fn is_check_due(&self, now_ms: i64, last_checked_ms: i64, check_times: &[String]) -> bool {
        let parsed = match parse_check_times_list(check_times) {
            Ok(list) => list,
            Err(_) => return false,
        };
        let effective_last = normalize_last_checked(now_ms, last_checked_ms);
        let jitter_ms = (self.jitter_secs.min(MAX_JITTER_SECS) as i64) * 1_000;
        let slots = candidate_slot_epochs_ms(now_ms / 1_000, &parsed);
        slots.into_iter().any(|slot_ms| {
            let trigger_ms = slot_ms.saturating_add(jitter_ms);
            trigger_ms <= now_ms && slot_ms > effective_last
        })
    }

    pub fn next_check_at_ms(
        &self,
        now_ms: i64,
        last_checked_ms: i64,
        check_times: &[String],
    ) -> Option<i64> {
        let parsed = parse_check_times_list(check_times).ok()?;
        let effective_last = normalize_last_checked(now_ms, last_checked_ms);
        let jitter_ms = (self.jitter_secs.min(MAX_JITTER_SECS) as i64) * 1_000;
        let slots = candidate_slot_epochs_ms(now_ms / 1_000, &parsed);
        for slot_ms in &slots {
            let trigger_ms = slot_ms.saturating_add(jitter_ms);
            if trigger_ms <= now_ms && *slot_ms > effective_last {
                return Some(now_ms);
            }
        }
        slots
            .into_iter()
            .map(|slot_ms| slot_ms.saturating_add(jitter_ms))
            .find(|trigger_ms| *trigger_ms > now_ms)
    }

    pub fn evaluate_deferral(now_ms: i64, first_deferred_at_ms: Option<i64>) -> DeferDecision {
        let first = first_deferred_at_ms.unwrap_or(now_ms);
        let elapsed_ms = now_ms.saturating_sub(first);
        if elapsed_ms >= GATE_MAX_DEFER_MS {
            DeferDecision::ForceBypassAfter24h { elapsed_ms }
        } else {
            DeferDecision::Defer {
                first_deferred_at_ms: first,
                next_retry_at_ms: now_ms.saturating_add(GATE_RETRY_INTERVAL_MS),
            }
        }
    }
}

pub fn sample_jitter_secs() -> u64 {
    rand::thread_rng().gen_range(0..=MAX_JITTER_SECS)
}

pub fn parse_check_time(raw: &str) -> Result<LocalClockTime, AppError> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 5
        || bytes[2] != b':'
        || !bytes[0].is_ascii_digit()
        || !bytes[1].is_ascii_digit()
        || !bytes[3].is_ascii_digit()
        || !bytes[4].is_ascii_digit()
    {
        return Err(AppError::BadRequest(format!(
            "Mốc giờ kiểm tra '{raw}' không hợp lệ (bắt buộc định dạng HH:MM, ví dụ 00:00, 12:00)"
        )));
    }
    let hour: u8 = trimmed[0..2]
        .parse()
        .map_err(|_| AppError::BadRequest(format!("Giờ không hợp lệ trong '{raw}'")))?;
    let minute: u8 = trimmed[3..5]
        .parse()
        .map_err(|_| AppError::BadRequest(format!("Phút không hợp lệ trong '{raw}'")))?;
    if hour > 23 || minute > 59 {
        return Err(AppError::BadRequest(format!(
            "Mốc giờ '{raw}' ngoài phạm vi 00:00..=23:59"
        )));
    }
    Ok(LocalClockTime { hour, minute })
}

pub fn parse_check_times_list(raw_list: &[String]) -> Result<Vec<LocalClockTime>, AppError> {
    if raw_list.len() < MIN_CHECK_TIMES || raw_list.len() > MAX_CHECK_TIMES {
        return Err(AppError::BadRequest(format!(
            "update_check_times phải chứa từ {MIN_CHECK_TIMES} đến {MAX_CHECK_TIMES} mốc giờ HH:MM"
        )));
    }
    let mut ordered = BTreeSet::new();
    for item in raw_list {
        let parsed = parse_check_time(item)?;
        if !ordered.insert(parsed) {
            return Err(AppError::BadRequest(format!(
                "Mốc giờ '{}' bị trùng lặp trong update_check_times",
                parsed.format_hhmm()
            )));
        }
    }
    Ok(ordered.into_iter().collect())
}

pub fn normalize_check_times_list(raw_list: &[String]) -> Result<Vec<String>, AppError> {
    Ok(parse_check_times_list(raw_list)?
        .into_iter()
        .map(LocalClockTime::format_hhmm)
        .collect())
}

pub fn parse_check_times_input(raw: &str) -> Result<Vec<String>, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest(
            "Danh sách mốc giờ kiểm tra không được để trống (ví dụ: 00:00,12:00)".into(),
        ));
    }
    if trimmed.starts_with('[') {
        let list: Vec<String> = serde_json::from_str(trimmed)
            .map_err(|_| AppError::BadRequest("JSON update_check_times không hợp lệ".into()))?;
        return normalize_check_times_list(&list);
    }
    let parts: Vec<String> = trimmed
        .split([',', ';', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    normalize_check_times_list(&parts)
}

unsafe extern "C" {
    fn tzset();
}

fn local_tm_for(unix_secs: i64) -> Option<libc::tm> {
    let t = unix_secs as libc::time_t;
    let mut out: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        tzset();
        if libc::localtime_r(&t, &mut out).is_null() {
            return None;
        }
    }
    Some(out)
}

fn local_slot_to_unix_secs(year: i32, mon: i32, mday: i32, hour: u8, minute: u8) -> Option<i64> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year;
    tm.tm_mon = mon;
    tm.tm_mday = mday;
    tm.tm_hour = i32::from(hour);
    tm.tm_min = i32::from(minute);
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    let resolved = unsafe {
        tzset();
        libc::mktime(&mut tm)
    };
    if resolved == -1 {
        None
    } else {
        Some(resolved as i64)
    }
}

fn candidate_slot_epochs_ms(now_secs: i64, times: &[LocalClockTime]) -> Vec<i64> {
    let Some(base_tm) = local_tm_for(now_secs) else {
        return Vec::new();
    };
    let mut slots = BTreeSet::new();
    for day_offset in -1i32..=2i32 {
        for clock in times {
            if let Some(epoch_secs) = local_slot_to_unix_secs(
                base_tm.tm_year,
                base_tm.tm_mon,
                base_tm.tm_mday + day_offset,
                clock.hour,
                clock.minute,
            ) {
                slots.insert(epoch_secs.saturating_mul(1_000));
            }
        }
    }
    slots.into_iter().collect()
}

fn normalize_last_checked(now_ms: i64, last_checked_ms: i64) -> i64 {
    if last_checked_ms <= 0
        || last_checked_ms > now_ms.saturating_add(CLOCK_BACKWARD_RESET_THRESHOLD_MS)
    {
        now_ms.saturating_sub(86_400_000)
    } else {
        last_checked_ms
    }
}

fn format_utc_offset(gmtoff_secs: libc::c_long) -> String {
    let sign = if gmtoff_secs >= 0 { '+' } else { '-' };
    let abs = gmtoff_secs.unsigned_abs();
    let hours = abs / 3_600;
    let mins = (abs % 3_600) / 60;
    format!("{sign}{hours:02}:{mins:02}")
}

fn detect_iana_timezone_name() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        let cleaned = tz.trim().trim_start_matches(':');
        if !cleaned.is_empty() {
            return Some(cleaned.to_string());
        }
    }
    if let Ok(target) = fs::read_link(Path::new("/etc/localtime")) {
        let text = target.to_string_lossy();
        if let Some((_, zone)) = text.rsplit_once("zoneinfo/")
            && !zone.is_empty()
        {
            return Some(zone.to_string());
        }
    }
    if let Ok(raw) = fs::read_to_string(Path::new("/etc/timezone")) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

pub fn detect_local_timezone_label_at(unix_secs: i64) -> String {
    let Some(tm) = local_tm_for(unix_secs) else {
        return "UTC (+00:00)".to_string();
    };
    let offset = format_utc_offset(tm.tm_gmtoff);
    let zone_name = detect_iana_timezone_name().or_else(|| {
        if tm.tm_zone.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(tm.tm_zone) }
                .to_str()
                .ok()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        }
    });
    match zone_name {
        Some(name) => format!("{name} ({offset})"),
        None => format!("Local ({offset})"),
    }
}

pub fn detect_local_timezone_label() -> String {
    detect_local_timezone_label_at(unix_now_secs())
}

pub fn read_schedule_config(conn: &Connection) -> Result<UpdateScheduleConfig, AppError> {
    let policy = match get_setting(conn, "update_policy")? {
        Some(raw) => {
            normalize_update_policy(&raw).unwrap_or_else(|_| DEFAULT_UPDATE_POLICY.to_string())
        }
        None => DEFAULT_UPDATE_POLICY.to_string(),
    };
    let check_times = match get_setting(conn, "update_check_times")? {
        Some(raw) => parse_check_times_input(&raw).unwrap_or_else(|_| {
            DEFAULT_CHECK_TIMES
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        }),
        None => DEFAULT_CHECK_TIMES
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    };
    Ok(UpdateScheduleConfig {
        policy,
        check_times,
        local_timezone: detect_local_timezone_label(),
    })
}

pub fn read_last_checked_at_ms(conn: &Connection) -> Result<i64, AppError> {
    Ok(get_setting(conn, "update_last_checked_at_ms")?
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0))
}

pub fn save_schedule_config(
    conn: &Connection,
    policy: &str,
    check_times: &[String],
    now_ms: i64,
) -> Result<UpdateScheduleConfig, AppError> {
    let norm_policy = normalize_update_policy(policy)?;
    let norm_times = normalize_check_times_list(check_times)?;
    let times_json = serde_json::to_string(&norm_times).map_err(|e| {
        AppError::Internal(format!("Không tuần tự hóa được update_check_times: {e}"))
    })?;
    let upsert = |k: &str, v: &str, vt: &str| -> Result<(), AppError> {
        conn.execute(
            "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, ?3, ?4) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, value_type = excluded.value_type, updated_at = excluded.updated_at",
            params![k, v, vt, now_ms],
        )?;
        Ok(())
    };
    upsert("update_policy", &norm_policy, "string")?;
    upsert("update_check_times", &times_json, "json")?;
    Ok(UpdateScheduleConfig {
        policy: norm_policy,
        check_times: norm_times,
        local_timezone: detect_local_timezone_label(),
    })
}
