use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::cli_runner::{
    SYSTEMD_SERVICE_PATH, parse_data_dir_from_service_content, parse_host_from_service_content,
    parse_port_from_service_content, sync_sqlite_ownership_to_dir,
};
use super::install_manifest::{DEFAULT_SYSTEM_DATA_DIR, map_system_path};
use super::single_instance_guard::is_daemon_lock_held;

pub const RUNTIME_LISTENER_FILE: &str = "runtime-listener.json";
const DEFAULT_PORT: u16 = 8080;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeListener {
    pub bind_addr: String,
    pub host: String,
    pub port: u16,
    pub pid: u32,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveListener {
    pub host: String,
    pub port: u16,
    pub bind_addr: String,
}

pub fn parse_bind_ip(raw_host: &str) -> Option<IpAddr> {
    let clean = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if clean.eq_ignore_ascii_case("localhost") {
        return Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    clean.parse::<IpAddr>().ok()
}

pub fn format_bind_addr(host: &str, port: u16) -> String {
    if let Some(ip) = parse_bind_ip(host) {
        SocketAddr::new(ip, port).to_string()
    } else {
        let clean = host.trim().trim_start_matches('[').trim_end_matches(']');
        if clean.contains(':') {
            format!("[{clean}]:{port}")
        } else {
            format!("{clean}:{port}")
        }
    }
}

pub fn format_url_authority_host(host: &str) -> String {
    let clean = host.trim().trim_start_matches('[').trim_end_matches(']');
    if clean.parse::<Ipv6Addr>().is_ok() {
        format!("[{clean}]")
    } else {
        clean.to_string()
    }
}

pub fn read_runtime_listener(data_dir: &Path) -> Option<RuntimeListener> {
    let raw = fs::read_to_string(data_dir.join(RUNTIME_LISTENER_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_runtime_listener_atomic(
    data_dir: &Path,
    listener: &RuntimeListener,
) -> std::io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let body = serde_json::to_vec_pretty(listener)
        .map_err(|e| std::io::Error::other(format!("serialize runtime-listener failed: {e}")))?;
    let target = data_dir.join(RUNTIME_LISTENER_FILE);
    let tmp = data_dir.join(format!(
        "{RUNTIME_LISTENER_FILE}.{}.tmp",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)?;
    file.write_all(&body)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, &target)?;
    sync_file_ownership_if_root(data_dir, &target);
    Ok(())
}

pub fn remove_runtime_listener(data_dir: &Path) {
    let _ = fs::remove_file(data_dir.join(RUNTIME_LISTENER_FILE));
    sync_sqlite_ownership_to_dir(data_dir);
}

#[cfg(target_os = "linux")]
fn sync_file_ownership_if_root(data_dir: &Path, target: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let Ok(meta) = fs::metadata(data_dir) else {
        return;
    };
    let (uid, gid) = (meta.uid(), meta.gid());
    if (uid == 0 && gid == 0) || !target.exists() {
        return;
    }
    if let Ok(c_path) = CString::new(target.as_os_str().as_bytes()) {
        unsafe {
            libc::chown(c_path.as_ptr(), uid, gid);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn sync_file_ownership_if_root(_data_dir: &Path, _target: &Path) {}

fn systemd_execstart_host_port(data_dir: &Path) -> (Option<String>, Option<u16>) {
    let unit_path = map_system_path(SYSTEMD_SERVICE_PATH);
    let Ok(content) = fs::read_to_string(&unit_path) else {
        return (None, None);
    };
    let svc_dir = parse_data_dir_from_service_content(&content)
        .unwrap_or_else(|| map_system_path(DEFAULT_SYSTEM_DATA_DIR));
    let same_dir =
        fs::canonicalize(data_dir).ok() == fs::canonicalize(&svc_dir).ok() || data_dir == svc_dir;
    if !same_dir {
        return (None, None);
    }
    (
        parse_host_from_service_content(&content),
        parse_port_from_service_content(&content),
    )
}

pub fn resolve_effective_listener(data_dir: &Path, db_port: Option<u16>) -> EffectiveListener {
    if is_daemon_lock_held(data_dir)
        && let Some(rt) = read_runtime_listener(data_dir)
        && rt.port >= 1024
    {
        return EffectiveListener {
            host: rt.host,
            port: rt.port,
            bind_addr: rt.bind_addr,
        };
    }

    let (svc_host, svc_port) = systemd_execstart_host_port(data_dir);
    let env_host = std::env::var("SWATCH_HOST")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_port = std::env::var("SWATCH_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p >= 1024);

    let host = svc_host
        .or(env_host)
        .unwrap_or_else(|| "0.0.0.0".to_string());
    let port = svc_port.or(db_port).or(env_port).unwrap_or(DEFAULT_PORT);
    let bind_addr = format_bind_addr(&host, port);
    EffectiveListener {
        host,
        port,
        bind_addr,
    }
}

pub fn resolve_probe_addrs(host: &str, port: u16) -> Vec<SocketAddr> {
    match parse_bind_ip(host) {
        Some(IpAddr::V4(v4)) if v4.is_unspecified() => {
            vec![SocketAddr::from(([127, 0, 0, 1], port))]
        }
        Some(IpAddr::V6(v6)) if v6.is_unspecified() => vec![
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
            SocketAddr::from(([127, 0, 0, 1], port)),
        ],
        Some(ip) => vec![SocketAddr::new(ip, port)],
        None => vec![
            SocketAddr::from(([127, 0, 0, 1], port)),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ],
    }
}

pub fn probe_listener(host: &str, port: u16, timeout: Duration) -> Option<SocketAddr> {
    resolve_probe_addrs(host, port)
        .into_iter()
        .find(|addr| TcpStream::connect_timeout(addr, timeout).is_ok())
}

pub fn format_local_probe_url_base(host: &str, port: u16) -> String {
    match parse_bind_ip(host) {
        Some(IpAddr::V4(v4)) if v4.is_unspecified() => format!("http://127.0.0.1:{port}"),
        Some(IpAddr::V6(v6)) if v6.is_unspecified() => format!("http://[::1]:{port}"),
        Some(IpAddr::V4(v4)) => format!("http://{v4}:{port}"),
        Some(IpAddr::V6(v6)) => format!("http://[{v6}]:{port}"),
        None => {
            let trimmed = host.trim();
            if trimmed.is_empty() {
                format!("http://127.0.0.1:{port}")
            } else {
                format!("http://{}:{port}", format_url_authority_host(trimmed))
            }
        }
    }
}

pub fn format_listener_urls(host: &str, port: u16, lan_ip: &str) -> (String, String) {
    let local_url = format_local_probe_url_base(host, port);
    let lan_url = match parse_bind_ip(host) {
        Some(IpAddr::V4(v4)) if !v4.is_unspecified() => local_url.clone(),
        Some(IpAddr::V6(v6)) if !v6.is_unspecified() => local_url.clone(),
        _ => format!("http://{lan_ip}:{port}"),
    };
    (local_url, lan_url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::single_instance_guard::acquire_daemon_lock;
    use tempfile::TempDir;

    #[test]
    fn resolves_probe_addrs_and_urls_for_ipv4_ipv6_and_custom_hosts() {
        assert_eq!(
            resolve_probe_addrs("0.0.0.0", 8080),
            vec![SocketAddr::from(([127, 0, 0, 1], 8080))]
        );
        assert_eq!(
            resolve_probe_addrs("::", 8080),
            vec![
                SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 8080)),
                SocketAddr::from(([127, 0, 0, 1], 8080)),
            ]
        );
        assert_eq!(
            resolve_probe_addrs("::1", 9090),
            vec![SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 9090))]
        );
        assert_eq!(
            resolve_probe_addrs("10.20.30.40", 8088),
            vec![SocketAddr::from(([10, 20, 30, 40], 8088))]
        );

        assert_eq!(
            format_listener_urls("0.0.0.0", 8080, "192.168.1.50"),
            (
                "http://127.0.0.1:8080".to_string(),
                "http://192.168.1.50:8080".to_string(),
            )
        );
        assert_eq!(
            format_listener_urls("::", 8080, "192.168.1.50"),
            (
                "http://[::1]:8080".to_string(),
                "http://192.168.1.50:8080".to_string(),
            )
        );
        assert_eq!(
            format_listener_urls("::1", 8080, "192.168.1.50"),
            (
                "http://[::1]:8080".to_string(),
                "http://[::1]:8080".to_string(),
            )
        );
        assert_eq!(
            format_listener_urls("10.20.30.40", 8088, "192.168.1.50"),
            (
                "http://10.20.30.40:8088".to_string(),
                "http://10.20.30.40:8088".to_string(),
            )
        );
    }

    #[test]
    fn runtime_listener_file_roundtrip_and_cleanup() {
        let dir = TempDir::new().unwrap();
        let _lock = acquire_daemon_lock(dir.path()).unwrap();
        let entry = RuntimeListener {
            bind_addr: "[::1]:18085".to_string(),
            host: "::1".to_string(),
            port: 18085,
            pid: std::process::id(),
            updated_at_ms: 1_700_000_000_000,
        };
        write_runtime_listener_atomic(dir.path(), &entry).unwrap();
        assert_eq!(read_runtime_listener(dir.path()), Some(entry));

        let eff = resolve_effective_listener(dir.path(), Some(8080));
        assert_eq!(eff.host, "::1");
        assert_eq!(eff.port, 18085);
        assert_eq!(eff.bind_addr, "[::1]:18085");

        remove_runtime_listener(dir.path());
        assert!(read_runtime_listener(dir.path()).is_none());
    }
}
