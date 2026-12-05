use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct PowerSupplyReading {
    pub ac_online: bool,
    pub has_battery: bool,
    pub battery_pct: Option<f64>,
    pub battery_status: Option<String>,
}

pub fn read_power_supply_from_dir(base: &Path) -> PowerSupplyReading {
    let Ok(entries) = fs::read_dir(base) else {
        return PowerSupplyReading {
            ac_online: true,
            has_battery: false,
            battery_pct: None,
            battery_status: None,
        };
    };

    let mut seen_mains = false;
    let mut mains_online = false;
    let mut bat_caps: Vec<f64> = Vec::new();
    let mut bat_statuses: Vec<String> = Vec::new();

    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let kind = fs::read_to_string(dir.join("type"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();

        if matches!(kind.as_str(), "mains" | "usb") {
            seen_mains = true;
            if let Ok(raw_on) = fs::read_to_string(dir.join("online"))
                && raw_on.trim() == "1"
            {
                mains_online = true;
            }
        } else if kind == "battery" {
            let present_ok = fs::read_to_string(dir.join("present"))
                .map(|s| s.trim() != "0")
                .unwrap_or(true);
            if !present_ok {
                continue;
            }
            let cap = fs::read_to_string(dir.join("capacity"))
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .map(|v| v.clamp(0.0, 100.0));
            if let Some(c) = cap {
                bat_caps.push(c);
            }
            if let Ok(st) = fs::read_to_string(dir.join("status")) {
                let trimmed = st.trim().to_string();
                if !trimmed.is_empty() {
                    bat_statuses.push(trimmed);
                }
            }
        }
    }

    let has_battery = !bat_caps.is_empty() || !bat_statuses.is_empty();
    let battery_pct = if bat_caps.is_empty() {
        None
    } else {
        let sum: f64 = bat_caps.iter().sum();
        Some(((sum / bat_caps.len() as f64) * 10.0).round() / 10.0)
    };
    let battery_status = bat_statuses.into_iter().next();

    let ac_online = if seen_mains {
        mains_online
    } else if has_battery {
        !matches!(
            battery_status.as_deref(),
            Some(s) if s.eq_ignore_ascii_case("Discharging")
        )
    } else {
        true
    };

    PowerSupplyReading {
        ac_online,
        has_battery,
        battery_pct,
        battery_status,
    }
}

pub fn read_host_power_supply() -> PowerSupplyReading {
    read_power_supply_from_dir(Path::new("/sys/class/power_supply"))
}

pub fn read_thermal_from_dir(base: &Path) -> Option<f64> {
    let Ok(entries) = fs::read_dir(base) else {
        return None;
    };
    let mut max_temp: Option<f64> = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("thermal_zone") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(dir.join("temp")) else {
            continue;
        };
        if let Ok(milli) = raw.trim().parse::<f64>() {
            let deg = milli / 1000.0;
            if (-20.0..=130.0).contains(&deg) {
                let rounded = (deg * 10.0).round() / 10.0;
                max_temp = Some(max_temp.map_or(rounded, |m| m.max(rounded)));
            }
        }
    }
    max_temp
}

pub fn read_host_cpu_temp_c() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        read_thermal_from_dir(Path::new("/sys/class/thermal"))
    }

    #[cfg(not(target_os = "linux"))]
    {
        let components = sysinfo::Components::new_with_refreshed_list();
        let mut max_temp: Option<f64> = None;
        for comp in &components {
            if let Some(t) = comp.temperature() {
                let deg = f64::from(t);
                if (-20.0..=130.0).contains(&deg) {
                    let rounded = (deg * 10.0).round() / 10.0;
                    max_temp = Some(max_temp.map_or(rounded, |m| m.max(rounded)));
                }
            }
        }
        max_temp
    }
}
