use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::OptionalExtension;
use serde_json::json;

use crate::config::app_config::read_volume_meta;
use crate::config::hardware_profile::HardwareProfile;
use crate::db::schema_migrator::current_schema_version;
use crate::modules::storage::storage_pool::check_volume_health;
use crate::modules::system::update_manifest::read_update_policy_settings;
use crate::modules::system::updater_service::{
    CURRENT_VERSION, UPDATE_PENDING_MARKER, read_update_status_file,
};
use crate::utils::api_response::AppError;

use super::cli_command::ServiceAction;
use super::cli_exit_codes::{CliError, paint_status_keyword, should_colorize_stdout};
use super::cli_json_output::render_json;
use super::cli_readonly_db::open_readonly_pool_optional;
use super::cli_runner::{SYSTEMD_SERVICE_PATH, detect_lan_ipv4};
use super::cli_runtime_health::read_runtime_health;
use super::cli_runtime_listener::{
    format_listener_urls, format_url_authority_host, probe_listener, resolve_effective_listener,
};
use super::install_manifest::{map_system_path, resolve_lifecycle_root};
use super::single_instance_guard::is_daemon_lock_held;

const DEFAULT_PORT: u16 = 8080;
const BYTES_PER_GB: f64 = 1_073_741_824.0;

#[derive(Debug, Clone)]
pub struct VolumeSummary {
    pub name: String,
    pub mount_path: String,
    pub min_free_percent: f64,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub meta_valid: bool,
    pub safety_paused: bool,
}

#[derive(Debug, Clone)]
pub struct UpdaterSummary {
    pub policy: String,
    pub local_timezone: String,
    pub check_times_local: Vec<String>,
    pub status: String,
    pub pending_version: Option<String>,
    pub check_interval_hours: i64,
    pub maintenance_window: String,
    pub pending: bool,
}

#[derive(Debug, Clone)]
pub struct SystemSummarySnapshot {
    pub db_path: PathBuf,
    pub db_initialized: bool,
    pub db_schema_version: Option<i64>,
    pub db_uuid: String,
    pub bind_host: String,
    pub bind_addr: String,
    pub port: u16,
    pub local_url: String,
    pub lan_url: String,
    pub lan_ip: String,
    pub unit_status: String,
    pub daemon_reachable: bool,
    pub hw: HardwareProfile,
    pub users: Vec<(String, String, bool)>,
    pub cam_total: i64,
    pub cam_enabled: i64,
    pub cam_active: i64,
    pub cam_recording: i64,
    pub cam_stalled: usize,
    pub seg_count: i64,
    pub volumes: Vec<VolumeSummary>,
    pub updater: Option<UpdaterSummary>,
}

struct DbSnapshot {
    schema_version: i64,
    port: u16,
    db_uuid: String,
    users: Vec<(String, String, bool)>,
    cam_counts: (i64, i64, i64, i64),
    seg_count: i64,
    raw_volumes: Vec<(String, String, String, f64, i64)>,
    updater: UpdaterSummary,
}

pub fn systemd_unit_path() -> PathBuf {
    map_system_path(SYSTEMD_SERVICE_PATH)
}

pub fn query_systemd_unit_status() -> String {
    if !systemd_unit_path().exists() {
        return "not-installed".to_string();
    }
    if resolve_lifecycle_root().is_some() {
        return "sandbox".to_string();
    }
    crate::utils::command_runner::run_command_sync(
        "systemctl",
        &["--no-ask-password", "is-active", "swatch"],
        Duration::from_secs(5),
    )
    .ok()
    .map(|o| o.stdout.trim().to_string())
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| "inactive".to_string())
}

pub fn probe_local_port(port: u16) -> bool {
    probe_listener("0.0.0.0", port, Duration::from_millis(200)).is_some()
        || TcpStream::connect_timeout(
            &SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port)),
            Duration::from_millis(200),
        )
        .is_ok()
}

fn probe_effective_daemon(data_dir: &Path, host: &str, port: u16, db_initialized: bool) -> bool {
    is_daemon_lock_held(data_dir)
        || (db_initialized && probe_listener(host, port, Duration::from_millis(200)).is_some())
}

fn read_db_snapshot(
    pool: &crate::db::sqlite_pool::SqlitePool,
    data_dir: &Path,
) -> Result<DbSnapshot, AppError> {
    pool.read(|conn| {
        let setting = |key: &str| -> Result<Option<String>, AppError> {
            Ok(conn
                .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?)
        };
        let port = setting("server_port")?
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or(DEFAULT_PORT);
        let db_uuid = setting("db_uuid")?.unwrap_or_else(|| "uninitialized".to_string());

        let mut users_stmt =
            conn.prepare("SELECT username, role, is_active FROM users ORDER BY id ASC")?;
        let users = users_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? == 1,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let cam_counts = conn.query_row(
            "SELECT COUNT(*), \
             COALESCE(SUM(CASE WHEN enabled = 1 THEN 1 ELSE 0 END), 0), \
             COALESCE(SUM(CASE WHEN status IN ('online', 'recording') THEN 1 ELSE 0 END), 0), \
             COALESCE(SUM(CASE WHEN status = 'recording' THEN 1 ELSE 0 END), 0) \
             FROM cameras",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let seg_count: i64 =
            conn.query_row("SELECT COUNT(*) FROM recording_segments", [], |r| r.get(0))?;

        let mut vol_stmt = conn.prepare(
            "SELECT name, uuid, mount_path, min_free_percent, reserved_free_bytes FROM storage_volumes ORDER BY id ASC",
        )?;
        let raw_volumes = vol_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let policy = read_update_policy_settings(conn)?;
        let persisted = read_update_status_file(data_dir);
        Ok(DbSnapshot {
            schema_version: current_schema_version(conn)?,
            port,
            db_uuid,
            users,
            cam_counts,
            seg_count,
            raw_volumes,
            updater: UpdaterSummary {
                policy: policy.policy,
                local_timezone: policy.local_timezone,
                check_times_local: policy.check_times_local,
                status: persisted
                    .as_ref()
                    .map_or("Idle", |p| p.status.as_str())
                    .to_string(),
                pending_version: persisted.and_then(|p| p.target_version),
                check_interval_hours: policy.check_interval_hours,
                maintenance_window: policy.maintenance_window,
                pending: data_dir.join(UPDATE_PENDING_MARKER).exists()
                    || data_dir.join("staged").join("apply-trigger.json").exists(),
            },
        })
    })
}

fn summarize_volumes(
    raw: Vec<(String, String, String, f64, i64)>,
    db_uuid: &str,
) -> Vec<VolumeSummary> {
    raw.into_iter()
        .map(|(name, uuid, mount_path, floor, reserved)| {
            let meta_valid = read_volume_meta(Path::new(&mount_path))
                .map(|m| m.volume_uuid == uuid && m.db_uuid == db_uuid)
                .unwrap_or(false);
            let health = check_volume_health(
                Path::new(&mount_path),
                &uuid,
                db_uuid,
                floor,
                reserved.max(0) as u64,
            )
            .ok();
            VolumeSummary {
                name,
                min_free_percent: floor,
                total_bytes: health.as_ref().map_or(0, |h| h.disk.total_bytes),
                free_bytes: health.as_ref().map_or(0, |h| h.disk.free_bytes),
                safety_paused: health.as_ref().is_some_and(|h| h.safety_floor_reached),
                meta_valid,
                mount_path,
            }
        })
        .collect()
}

pub fn collect_system_summary(data_dir: &Path) -> Result<SystemSummarySnapshot, AppError> {
    let hw = HardwareProfile::detect();
    let db_path = data_dir.join("swatch.db");
    let snapshot = match open_readonly_pool_optional(data_dir)? {
        Some(pool) => Some(read_db_snapshot(&pool, data_dir)?),
        None => None,
    };
    let db_initialized = snapshot.is_some();
    let (schema_version, port, db_uuid, users, cam_counts, seg_count, raw_volumes, updater) =
        match snapshot {
            Some(s) => (
                Some(s.schema_version),
                s.port,
                s.db_uuid,
                s.users,
                s.cam_counts,
                s.seg_count,
                s.raw_volumes,
                Some(s.updater),
            ),
            None => (
                None,
                DEFAULT_PORT,
                "uninitialized".to_string(),
                Vec::new(),
                (0, 0, 0, 0),
                0,
                Vec::new(),
                None,
            ),
        };
    let volumes = summarize_volumes(raw_volumes, &db_uuid);
    let listener = resolve_effective_listener(data_dir, Some(port));
    let lan_ip = detect_lan_ipv4();
    let (local_url, lan_url) = format_listener_urls(&listener.host, listener.port, &lan_ip);
    let daemon_reachable =
        probe_effective_daemon(data_dir, &listener.host, listener.port, db_initialized);
    Ok(SystemSummarySnapshot {
        db_path,
        db_initialized,
        db_schema_version: schema_version,
        db_uuid,
        bind_host: listener.host,
        bind_addr: listener.bind_addr,
        port: listener.port,
        local_url,
        lan_url,
        lan_ip,
        unit_status: query_systemd_unit_status(),
        daemon_reachable,
        hw,
        users,
        cam_total: cam_counts.0,
        cam_enabled: cam_counts.1,
        cam_active: cam_counts.2,
        cam_recording: cam_counts.3,
        cam_stalled: read_runtime_health(data_dir).map_or(0, |h| h.stalled_cameras.len()),
        seg_count,
        volumes,
        updater,
    })
}

fn updater_json(updater: Option<&UpdaterSummary>) -> serde_json::Value {
    match updater {
        Some(u) => json!({
            "policy": u.policy,
            "local_timezone": u.local_timezone,
            "check_times_local": u.check_times_local,
            "status": u.status,
            "pending_version": u.pending_version,
            "check_interval_hours": u.check_interval_hours,
            "maintenance_window": u.maintenance_window,
            "pending": u.pending,
        }),
        None => serde_json::Value::Null,
    }
}

fn storage_totals(s: &SystemSummarySnapshot) -> (u64, u64) {
    (
        s.volumes.iter().map(|v| v.total_bytes).sum(),
        s.volumes.iter().map(|v| v.free_bytes).sum(),
    )
}

fn render_status_json(s: &SystemSummarySnapshot, data_dir: &Path) -> Result<String, AppError> {
    let (total_bytes, free_bytes) = storage_totals(s);
    render_json(&json!({
        "product_version": CURRENT_VERSION,
        "service_state": s.unit_status,
        "daemon_reachable": s.daemon_reachable,
        "listen_host": s.bind_host,
        "bind_addr": s.bind_addr,
        "listen_port": s.port,
        "local_url": s.local_url,
        "lan_url": s.lan_url,
        "data_dir": data_dir.display().to_string(),
        "db_initialized": s.db_initialized,
        "db_schema_version": s.db_schema_version,
        "hardware": {
            "cpu_cores": s.hw.cpu_cores,
            "cpu_usage_pct": s.hw.cpu_usage_pct,
            "ram_used_mb": s.hw.ram_used_mb,
            "ram_total_mb": s.hw.ram_total_mb,
            "ram_free_pct": s.hw.ram_free_pct,
        },
        "cameras": {
            "total": s.cam_total,
            "enabled": s.cam_enabled,
            "online": s.cam_active,
            "recording": s.cam_recording,
            "stalled": s.cam_stalled,
        },
        "storage": {
            "volumes_count": s.volumes.len(),
            "segment_count": s.seg_count,
            "total_bytes": total_bytes,
            "free_bytes": free_bytes,
            "safety_paused_volumes": s.volumes.iter().filter(|v| v.safety_paused).count(),
        },
        "updater": updater_json(s.updater.as_ref()),
    }))
}

fn render_status_text(s: &SystemSummarySnapshot, data_dir: &Path, color: bool) -> String {
    let (total_bytes, free_bytes) = storage_totals(s);
    let storage_desc = if total_bytes > 0 {
        format!(
            "{} vol | {} segments | {:.1}/{:.1} GB used ({:.1} GB free)",
            s.volumes.len(),
            s.seg_count,
            total_bytes.saturating_sub(free_bytes) as f64 / BYTES_PER_GB,
            total_bytes as f64 / BYTES_PER_GB,
            free_bytes as f64 / BYTES_PER_GB
        )
    } else {
        format!("{} vol | {} segments", s.volumes.len(), s.seg_count)
    };
    let unit = if s.unit_status == "active" {
        paint_status_keyword("ACTIVE", color)
    } else {
        s.unit_status.clone()
    };
    let mut out = format!(
        "SWatch v{CURRENT_VERSION} | Systemd Unit: {unit} | Listener: {} ({})\n\
         CPU / RAM : {:.1}% ({} cores) | RAM {}/{} MB ({:.1}% free)\n\
         Cameras   : {}/{} online ({} enabled, {} stalled)\n\
         Storage   : {storage_desc}\n\
         Data Dir  : {}\n",
        if s.daemon_reachable {
            "listening"
        } else {
            "offline"
        },
        s.bind_addr,
        s.hw.cpu_usage_pct,
        s.hw.cpu_cores,
        s.hw.ram_used_mb,
        s.hw.ram_total_mb,
        s.hw.ram_free_pct,
        s.cam_active,
        s.cam_total,
        s.cam_enabled,
        s.cam_stalled,
        data_dir.display()
    );
    if !s.db_initialized {
        out.push_str(
            "Database  : chưa khởi tạo (chạy `sudo sw install` hoặc `swatch start` để khởi tạo)\n",
        );
    }
    out
}

pub fn run_status_command_ext(data_dir: &Path, json_output: bool) -> Result<String, AppError> {
    let s = collect_system_summary(data_dir)?;
    if json_output {
        return render_status_json(&s, data_dir);
    }
    Ok(render_status_text(
        &s,
        data_dir,
        should_colorize_stdout(false),
    ))
}

pub fn run_status_command(data_dir: &Path) -> Result<String, AppError> {
    run_status_command_ext(data_dir, false)
}

pub fn run_quick_summary_command(data_dir: &Path, json_output: bool) -> Result<String, AppError> {
    let status = run_status_command_ext(data_dir, json_output)?;
    if json_output {
        return Ok(status);
    }
    Ok(format!("{status}Chạy 'sw --help' để xem danh sách lệnh.\n"))
}

pub fn run_info_command_ext(data_dir: &Path, json_output: bool) -> Result<String, AppError> {
    let s = collect_system_summary(data_dir)?;
    if json_output {
        return render_json(&json!({
            "product_version": CURRENT_VERSION,
            "db_path": s.db_path.display().to_string(),
            "db_initialized": s.db_initialized,
            "db_schema_version": s.db_schema_version,
            "db_uuid": s.db_uuid,
            "listen_host": s.bind_host,
            "bind_addr": s.bind_addr,
            "server_port": s.port,
            "lan_url": s.lan_url,
            "local_url": s.local_url,
            "systemd_unit": s.unit_status,
            "daemon_reachable": s.daemon_reachable,
            "hardware": s.hw,
            "cameras": {
                "total": s.cam_total,
                "enabled": s.cam_enabled,
                "online": s.cam_active,
                "recording": s.cam_recording,
                "stalled": s.cam_stalled,
            },
            "segments": s.seg_count,
            "users": s.users.iter().map(|(u, r, a)| json!({ "username": u, "role": r, "active": a })).collect::<Vec<_>>(),
            "volumes": s.volumes.iter().map(|v| json!({
                "name": v.name,
                "mount_path": v.mount_path,
                "min_free_percent": v.min_free_percent,
                "total_bytes": v.total_bytes,
                "free_bytes": v.free_bytes,
                "meta_valid": v.meta_valid,
                "safety_paused": v.safety_paused,
            })).collect::<Vec<_>>(),
            "updater": updater_json(s.updater.as_ref()),
        }));
    }

    let mut out = format!("=== SWatch NVR System Info (v{CURRENT_VERSION}) ===\n");
    out.push_str(&format!("DB            : {} (WAL)\n", s.db_path.display()));
    out.push_str(&format!(
        "DB Schema     : {}\n",
        s.db_schema_version
            .map_or_else(|| "chưa khởi tạo".to_string(), |v| v.to_string())
    ));
    out.push_str(&format!("DB UUID       : {}\n", s.db_uuid));
    out.push_str(&format!("Server Bind   : {}\n", s.bind_addr));
    out.push_str(&format!("Server Port   : {}\n", s.port));
    out.push_str(&format!(
        "LAN Access URL: {} (Local: {})\n",
        s.lan_url, s.local_url
    ));
    out.push_str(&format!("Systemd Unit  : {}\n", s.unit_status));
    out.push_str(&format!(
        "Hardware      : {} CPU cores (WorkerPool cap {}), RAM {}/{} MB ({:.1}% free)\n",
        s.hw.cpu_cores,
        s.hw.worker_concurrency_cap,
        s.hw.ram_free_mb,
        s.hw.ram_total_mb,
        s.hw.ram_free_pct
    ));
    out.push_str(&format!(
        "Cameras       : {} ({} enabled, {} online, {} recording, {} stalled) | Segments: {}\n",
        s.cam_total, s.cam_enabled, s.cam_active, s.cam_recording, s.cam_stalled, s.seg_count
    ));
    out.push_str("Users         :\n");
    if s.users.is_empty() {
        out.push_str("  (chưa khởi tạo - chạy `swatch start` để tạo admin mặc định)\n");
    }
    for (u, r, act) in &s.users {
        out.push_str(&format!("  - {u} (role={r}, active={act})\n"));
    }
    out.push_str("Volumes       :\n");
    for v in &s.volumes {
        out.push_str(&format!(
            "  - {}: {} (safety_floor={:.1}%, meta_valid={})\n",
            v.name, v.mount_path, v.min_free_percent, v.meta_valid
        ));
    }
    Ok(out)
}

pub fn run_info_command(data_dir: &Path) -> Result<String, AppError> {
    run_info_command_ext(data_dir, false)
}

pub fn run_version_command(json_output: bool) -> Result<String, AppError> {
    if json_output {
        return render_json(&json!({
            "product_version": CURRENT_VERSION,
            "arch": std::env::consts::ARCH,
            "os": std::env::consts::OS,
        }));
    }
    Ok(format!("SWatch v{CURRENT_VERSION}\n"))
}

fn run_systemctl_action(action: ServiceAction) -> Result<String, CliError> {
    if !systemd_unit_path().exists() {
        return Err(CliError::service_unavailable(
            "Dịch vụ swatch.service chưa được cài đặt (hãy chạy `sudo sw install`).",
        ));
    }
    if resolve_lifecycle_root().is_some() {
        return Ok(format!(
            "(sandbox) bỏ qua systemctl {} swatch\n",
            action.as_str()
        ));
    }
    let output = crate::utils::command_runner::run_command_sync(
        "systemctl",
        &["--no-ask-password", action.as_str(), "swatch"],
        Duration::from_secs(20),
    )
    .map_err(|e| CliError::general(format!("Không thể gọi systemctl: {e}")))?;
    let mut msg = format!("systemctl {} swatch\n", action.as_str());
    for text in [output.stdout.trim(), output.stderr.trim()] {
        if !text.is_empty() {
            msg.push_str(text);
            msg.push('\n');
        }
    }
    match output.exit_code {
        Some(0) => Ok(msg),
        Some(code) => Err(CliError::general(format!(
            "{msg}systemctl thoát với mã {code}"
        ))),
        None => Err(CliError::general(format!(
            "{msg}systemctl bị chấm dứt đột ngột"
        ))),
    }
}

pub fn run_service_command(
    data_dir: &Path,
    action: ServiceAction,
    json_output: bool,
) -> Result<String, CliError> {
    if action != ServiceAction::Status {
        return run_systemctl_action(action);
    }
    let unit_status = query_systemd_unit_status();
    let db_port = open_readonly_pool_optional(data_dir)?
        .map(|pool| read_db_snapshot(&pool, data_dir))
        .transpose()?
        .map(|s| s.port);
    let listener = resolve_effective_listener(data_dir, db_port);
    let reachable = is_daemon_lock_held(data_dir)
        || probe_listener(&listener.host, listener.port, Duration::from_millis(200)).is_some();
    let url_host = format_url_authority_host(&listener.host);
    if json_output {
        return Ok(render_json(&json!({
            "service_state": unit_status,
            "daemon_reachable": reachable,
            "listen_host": listener.host,
            "bind_addr": listener.bind_addr,
            "listen_port": listener.port,
            "probe_host": url_host,
            "data_dir": data_dir.display().to_string(),
        }))?);
    }
    Ok(format!(
        "Systemd Unit: {unit_status}\nListener    : {} ({})\n",
        if reachable { "listening" } else { "offline" },
        listener.bind_addr
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::cli_runtime_listener::{RuntimeListener, write_runtime_listener_atomic};
    use crate::cli::single_instance_guard::acquire_daemon_lock;
    use tempfile::TempDir;

    #[test]
    fn status_reports_actual_bound_listener_address_and_urls() {
        let dir = TempDir::new().unwrap();
        let _lock = acquire_daemon_lock(dir.path()).unwrap();
        write_runtime_listener_atomic(
            dir.path(),
            &RuntimeListener {
                bind_addr: "[::1]:18443".to_string(),
                host: "::1".to_string(),
                port: 18443,
                pid: std::process::id(),
                updated_at_ms: 1_700_000_000_000,
            },
        )
        .unwrap();

        let status_json: serde_json::Value =
            serde_json::from_str(&run_status_command_ext(dir.path(), true).unwrap()).unwrap();
        assert_eq!(status_json["daemon_reachable"], true);
        assert_eq!(status_json["listen_port"], 18443);
        assert_eq!(status_json["listen_host"], "::1");
        assert_eq!(status_json["bind_addr"], "[::1]:18443");
        assert_eq!(status_json["local_url"], "http://[::1]:18443");

        let status_text = run_status_command(dir.path()).unwrap();
        assert!(status_text.contains("([::1]:18443)"));
        assert!(!status_text.contains("(127.0.0.1:18443)"));

        let svc_text = run_service_command(dir.path(), ServiceAction::Status, false).unwrap();
        assert!(svc_text.contains("([::1]:18443)"));
    }
}
