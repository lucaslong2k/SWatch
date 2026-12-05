use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const RUNTIME_HEALTH_FILE: &str = "runtime-health.json";

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct StalledCamera {
    #[serde(default)]
    pub camera_id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub stalled_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct RuntimeHealth {
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub stalled_cameras: Vec<StalledCamera>,
}

pub fn read_runtime_health(data_dir: &Path) -> Option<RuntimeHealth> {
    let raw = fs::read_to_string(data_dir.join(RUNTIME_HEALTH_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_runtime_health_atomic(data_dir: &Path, health: &RuntimeHealth) -> std::io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let body = serde_json::to_vec_pretty(health)
        .map_err(|e| std::io::Error::other(format!("serialize runtime-health failed: {e}")))?;
    let target = data_dir.join(RUNTIME_HEALTH_FILE);
    let tmp = data_dir.join(format!("{RUNTIME_HEALTH_FILE}.{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)?;
    file.write_all(&body)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, &target)?;
    Ok(())
}
