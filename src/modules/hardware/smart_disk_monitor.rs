use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::app_state::AppState;
use crate::utils::command_runner::{run_command_safe, validate_block_device_path};
use crate::utils::time_formatter::unix_now_ms;

#[derive(Debug, Clone, Serialize)]
pub struct SmartMessageItem {
    pub key: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SmartDiskReport {
    pub device: String,
    pub mount_paths: Vec<String>,
    pub model: Option<String>,
    pub status: String, // passed | warning | failing | unavailable
    pub temp_c: Option<i32>,
    pub power_on_hours: Option<u64>,
    pub reallocated_sectors: Option<u64>,
    pub wear_level_pct: Option<u8>,
    pub smart_exit_code: Option<i32>,
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_key: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_params: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub message_items: Vec<SmartMessageItem>,
    pub scanned_at_ms: i64,
}

/// Strips partition suffix (`/dev/sda1` -> `/dev/sda`, `/dev/nvme0n1p1` -> `/dev/nvme0n1`) for S.M.A.R.T queries.
pub fn normalize_physical_disk_device(raw_dev: &str) -> Option<String> {
    let clean = validate_block_device_path(raw_dev).ok()?;
    let canon = fs::canonicalize(&clean)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(clean);
    if !canon.starts_with("/dev/") {
        return None;
    }
    let name = canon.trim_start_matches("/dev/");
    if let Some((base, _)) = name.split_once('p')
        && (base.starts_with("nvme") || base.starts_with("mmcblk"))
        && canon[canon.rfind('p').unwrap_or(0) + 1..]
            .bytes()
            .all(|b| b.is_ascii_digit())
    {
        return Some(format!("/dev/{base}"));
    }
    if (name.starts_with("sd") || name.starts_with("hd") || name.starts_with("vd"))
        && name.bytes().last().is_some_and(|b| b.is_ascii_digit())
    {
        let trimmed = canon.trim_end_matches(|c: char| c.is_ascii_digit());
        if trimmed.len() > "/dev/".len() {
            return Some(trimmed.to_string());
        }
    }
    Some(canon)
}

/// Maps mounted SWatch `storage_volumes.mount_path` paths to underlying `/dev/*` physical disks via `/proc/mounts`.
pub fn resolve_volume_block_devices(mount_paths: &[String]) -> BTreeMap<String, Vec<String>> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = mount_paths;
        BTreeMap::new()
    }

    #[cfg(target_os = "linux")]
    {
        let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let Ok(mounts_raw) = fs::read_to_string("/proc/mounts") else {
            return BTreeMap::new();
        };

        let mut mount_entries: Vec<(String, String)> = mounts_raw
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                let dev = parts.next()?;
                let mp = parts.next()?;
                if dev.starts_with("/dev/") {
                    Some((mp.to_string(), dev.to_string()))
                } else {
                    None
                }
            })
            .collect();
        mount_entries.sort_by_key(|a| std::cmp::Reverse(a.0.len()));

        for vol_path in mount_paths {
            let canon_vol = fs::canonicalize(Path::new(vol_path))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| vol_path.clone());

            if let Some((_, raw_dev)) = mount_entries.iter().find(|(mp, _)| {
                mp == "/"
                    || canon_vol == *mp
                    || canon_vol.starts_with(&format!("{}/", mp.trim_end_matches('/')))
            }) && let Some(phys) = normalize_physical_disk_device(raw_dev)
            {
                map.entry(phys).or_default().insert(vol_path.clone());
            }
        }

        map.into_iter()
            .map(|(k, v)| (k, v.into_iter().collect()))
            .collect()
    }
}

/// Parses `smartctl -H -A -j` output and SMART exit bitmask into a structured `SmartDiskReport`.
pub fn parse_smartctl_json(
    device: &str,
    mount_paths: Vec<String>,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    now_ms: i64,
) -> SmartDiskReport {
    let parsed: Option<serde_json::Value> = serde_json::from_str(stdout).ok();
    let Some(val) = parsed else {
        return SmartDiskReport {
            device: device.to_string(),
            mount_paths,
            model: None,
            status: "unavailable".to_string(),
            temp_c: None,
            power_on_hours: None,
            reallocated_sectors: None,
            wear_level_pct: None,
            smart_exit_code: exit_code,
            message: Some(if stderr.trim().is_empty() {
                "smartctl không trả về JSON hợp lệ".into()
            } else {
                stderr.lines().next().unwrap_or("").trim().to_string()
            }),
            message_key: Some("smartInvalidJson"),
            message_params: None,
            message_items: vec![SmartMessageItem {
                key: "smartInvalidJson",
                params: None,
            }],
            scanned_at_ms: now_ms,
        };
    };

    let model = val
        .get("model_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let smart_passed = val
        .get("smart_status")
        .and_then(|s| s.get("passed"))
        .and_then(|b| b.as_bool());
    let temp_c = val
        .get("temperature")
        .and_then(|t| t.get("current"))
        .and_then(|n| n.as_i64())
        .map(|n| n as i32);
    let power_on_hours = val
        .get("power_on_time")
        .and_then(|p| p.get("hours"))
        .and_then(|n| n.as_u64());
    let wear_level_pct = val
        .get("nvme_smart_health_information_log")
        .and_then(|l| l.get("percentage_used"))
        .and_then(|n| n.as_u64())
        .map(|n| n.min(100) as u8);

    let mut reallocated: Option<u64> = None;
    if let Some(table) = val
        .get("ata_smart_attributes")
        .and_then(|a| a.get("table"))
        .and_then(|t| t.as_array())
    {
        for attr in table {
            let id = attr.get("id").and_then(|i| i.as_u64()).unwrap_or(0);
            if matches!(id, 5 | 197 | 198) {
                let raw_val = attr
                    .get("raw")
                    .and_then(|r| r.get("value"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                reallocated = Some(reallocated.unwrap_or(0).saturating_add(raw_val));
            }
        }
    }

    let code = exit_code.unwrap_or(0);
    let mut warnings = Vec::new();
    let mut message_items: Vec<SmartMessageItem> = Vec::new();
    let status = if smart_passed == Some(false) || (code & 0x04) != 0 {
        warnings.push("S.M.A.R.T báo lỗi hỏng ổ cứng".to_string());
        message_items.push(SmartMessageItem {
            key: "smartDiskFailing",
            params: None,
        });
        "failing"
    } else {
        if (code & 0x08) != 0 {
            warnings.push("Thuộc tính S.M.A.R.T vượt ngưỡng cảnh báo".to_string());
            message_items.push(SmartMessageItem {
                key: "smartThresholdExceeded",
                params: None,
            });
        }
        if reallocated.unwrap_or(0) > 0 {
            let count = reallocated.unwrap_or(0);
            warnings.push(format!("{count} sector lỗi/chờ xử lý"));
            let mut params = Map::new();
            params.insert("count".to_string(), Value::from(count));
            message_items.push(SmartMessageItem {
                key: "smartBadSectors",
                params: Some(params),
            });
        }
        if temp_c.is_some_and(|t| t > 55) {
            let temp = temp_c.unwrap_or(0);
            warnings.push(format!("Nhiệt độ ổ đĩa cao: {temp}°C"));
            let mut params = Map::new();
            params.insert("temp".to_string(), Value::from(temp));
            message_items.push(SmartMessageItem {
                key: "smartHighTemp",
                params: Some(params),
            });
        }
        if !warnings.is_empty() {
            "warning"
        } else if smart_passed.is_some() || model.is_some() {
            "passed"
        } else {
            "unavailable"
        }
    };

    let (message_key, message_params) = match message_items.first() {
        Some(first) => (Some(first.key), first.params.clone()),
        None => (None, None),
    };

    SmartDiskReport {
        device: device.to_string(),
        mount_paths,
        model,
        status: status.to_string(),
        temp_c,
        power_on_hours,
        reallocated_sectors: reallocated,
        wear_level_pct,
        smart_exit_code: exit_code,
        message: if warnings.is_empty() {
            None
        } else {
            Some(warnings.join("; "))
        },
        message_key,
        message_params,
        message_items,
        scanned_at_ms: now_ms,
    }
}

/// Scans physical block devices backing SWatch storage volumes using `command_runner` (`0` shell injection).
pub async fn scan_volume_smart_disks(state: &AppState) -> Vec<SmartDiskReport> {
    let mount_paths: Vec<String> = state
        .pool
        .read(|conn| {
            let mut stmt =
                conn.prepare("SELECT mount_path FROM storage_volumes ORDER BY id ASC")?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap_or_default();

    let dev_map = resolve_volume_block_devices(&mount_paths);
    let mut reports = Vec::with_capacity(dev_map.len());
    let now_ms = unix_now_ms();

    for (device, mounts) in dev_map {
        let Ok(validated_dev) = validate_block_device_path(&device) else {
            continue;
        };
        let dev_clone = validated_dev.clone();
        let mounts_clone = mounts.clone();
        let scan_res = state
            .task_manager
            .run_limited(async move {
                run_command_safe(
                    "smartctl",
                    &["-H", "-A", "-j", &dev_clone],
                    Duration::from_secs(10),
                )
                .await
            })
            .await;

        let report = match scan_res {
            Ok(res) => parse_smartctl_json(
                &validated_dev,
                mounts_clone,
                res.exit_code,
                &res.stdout,
                &res.stderr,
                now_ms,
            ),
            Err(err) => SmartDiskReport {
                device: validated_dev,
                mount_paths: mounts_clone,
                model: None,
                status: "unavailable".to_string(),
                temp_c: None,
                power_on_hours: None,
                reallocated_sectors: None,
                wear_level_pct: None,
                smart_exit_code: None,
                message: Some(err.to_string()),
                message_key: Some("smartUnavailable"),
                message_params: None,
                message_items: vec![SmartMessageItem {
                    key: "smartUnavailable",
                    params: None,
                }],
                scanned_at_ms: now_ms,
            },
        };
        reports.push(report);
    }
    reports
}
