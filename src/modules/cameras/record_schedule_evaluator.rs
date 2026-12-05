use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::utils::time_formatter::utc_components;

const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeeklySchedule(pub HashMap<String, Vec<String>>);

fn parse_hhmm(raw: &str) -> Option<u16> {
    let (h_str, m_str) = raw.trim().split_once(':')?;
    let h: u16 = h_str.parse().ok()?;
    let m: u16 = m_str.parse().ok()?;
    if h > 24 || (h == 24 && m > 0) || m >= 60 {
        return None;
    }
    Some(h * 60 + m)
}

fn parse_range(raw: &str) -> Option<(u16, u16)> {
    let (start_s, end_s) = raw.split_once('-')?;
    let start = parse_hhmm(start_s)?;
    let end = parse_hhmm(end_s)?;
    if end <= start {
        return None;
    }
    Some((start, end))
}

/// Evaluates whether recording is permitted at `unix_secs` under `record_mode` and `record_schedule_json`.
/// Empty `{}` schedule in `always` mode means record 24/7.
pub fn should_record_at(record_mode: &str, schedule_json: &str, unix_secs: i64) -> bool {
    match record_mode {
        "disabled" | "events_only" => return false,
        "always" => {}
        _ => return false,
    }

    let trimmed = schedule_json.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return true;
    }
    let Ok(map) = serde_json::from_str::<HashMap<String, Vec<String>>>(trimmed) else {
        return true;
    };
    if map.is_empty() {
        return true;
    }

    let (_, _, _, hh, mm, _, weekday_idx) = utc_components(unix_secs);
    let day_key = WEEKDAYS[weekday_idx as usize % 7];
    let Some(ranges) = map.get(day_key) else {
        return false;
    };
    let minute_of_day = u16::from(hh) * 60 + u16::from(mm);
    ranges.iter().any(|r| {
        parse_range(r)
            .map(|(s, e)| minute_of_day >= s && minute_of_day < e)
            .unwrap_or(false)
    })
}
