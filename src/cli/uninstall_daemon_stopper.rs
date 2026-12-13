use std::fs;
use std::path::Path;
use std::time::Duration;

use super::install_manifest::DEFAULT_SYSTEM_DATA_DIR;
use super::install_service_unit_writer::{
    APPLY_PATH_UNIT_NAME, APPLY_SERVICE_UNIT_NAME, SERVICE_UNIT_NAME,
};
use super::lifecycle_systemctl::SystemctlControl;

const GRACE_PERIOD: Duration = Duration::from_millis(600);
const UNIT_NAMES: [&str; 3] = [
    APPLY_PATH_UNIT_NAME,
    APPLY_SERVICE_UNIT_NAME,
    SERVICE_UNIT_NAME,
];

fn lingering_daemon_pids(data_dir: &Path) -> Vec<i32> {
    let self_pid = std::process::id();
    let data_dir_str = data_dir.to_string_lossy().to_string();
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_string_lossy().parse::<u32>().ok()?;
            if pid == self_pid || pid <= 1 {
                return None;
            }
            let raw = fs::read(entry.path().join("cmdline")).ok()?;
            let args: Vec<String> = raw
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).to_string())
                .collect();
            let exe_name = Path::new(args.first()?).file_name()?.to_str()?.to_string();
            let is_daemon = exe_name == "swatch"
                && args.iter().any(|a| a == "start")
                && args
                    .iter()
                    .any(|a| *a == data_dir_str || a == DEFAULT_SYSTEM_DATA_DIR);
            if is_daemon {
                i32::try_from(pid).ok()
            } else {
                None
            }
        })
        .collect()
}

pub fn stop_swatch_services(systemctl: &SystemctlControl, sandboxed: bool, data_dir: &Path) {
    systemctl.stop(&UNIT_NAMES);
    systemctl.disable(&[APPLY_PATH_UNIT_NAME, SERVICE_UNIT_NAME]);
    if sandboxed {
        return;
    }
    let pids = lingering_daemon_pids(data_dir);
    for pid in &pids {
        unsafe {
            libc::kill(*pid, libc::SIGTERM);
        }
    }
    if !pids.is_empty() {
        std::thread::sleep(GRACE_PERIOD);
    }
}
