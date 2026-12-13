use std::fs;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::Duration;

use http::Method;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use serde_json::json;

use crate::app_state::AppState;
use crate::config::app_config::{bootstrap_system, persist_server_port};
use crate::config::hardware_profile::HardwareProfile;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::modules::system::updater_service::{
    ApplyStagedOutcome, UpdateApplyOptions, apply_pending_update_with_options,
    apply_staged_update_default, check_for_updates_with_options,
};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{hash_password, random_alphanumeric};
use crate::utils::time_formatter::unix_now_ms;

use super::cli_local_daemon_client::{daemon_message, try_local_daemon_json};
use super::cli_offline_write_guard::{acquire_lifecycle_guard, open_offline_write_session};
use super::cli_runtime_listener::parse_bind_ip;
use super::install_manifest::{InstallManifest, map_system_path, resolve_lifecycle_root};
use super::lifecycle_systemctl::SystemctlControl;

pub use super::cli_command::{CliCommand, CliInvocation};
pub use super::cli_parser::{
    parse_cli_args, parse_cli_args_with_tty, parse_cli_invocation, parse_cli_invocation_with_tty,
};
pub use super::cli_privilege::{check_admin_root_privilege_with_euid, ensure_linux_root_privilege};
pub use super::cli_system_ops::{
    SystemSummarySnapshot, collect_system_summary, run_info_command, run_info_command_ext,
    run_status_command, run_status_command_ext,
};
pub use super::cli_uninstall::{
    UNINSTALL_SANDBOX_ENV, UninstallOutcome, UninstallPaths, UninstallPurgeSelection,
    UninstallVideoSummary, inspect_uninstall_videos, run_uninstall_command_with_options,
    run_uninstall_with_options, run_uninstall_with_paths,
};
pub use super::uninstall_scanner::format_human_bytes;

pub(super) const SYSTEMD_SERVICE_PATH: &str = "/etc/systemd/system/swatch.service";
pub(super) use super::install_manifest::DEFAULT_SYSTEM_DATA_DIR;

fn parse_execstart_flag(content: &str, flag: &str) -> Option<String> {
    let eq_prefix = format!("{flag}=");
    for line in content.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("ExecStart=") {
            continue;
        }
        let cmd = trimmed.trim_start_matches("ExecStart=").trim();
        let mut tokens = cmd.split_whitespace();
        while let Some(tok) = tokens.next() {
            if tok == flag {
                if let Some(val) = tokens.next()
                    && !val.trim().is_empty()
                {
                    return Some(val.trim().to_string());
                }
            } else if let Some(val) = tok.strip_prefix(&eq_prefix)
                && !val.trim().is_empty()
            {
                return Some(val.trim().to_string());
            }
        }
    }
    None
}

pub fn parse_data_dir_from_service_content(content: &str) -> Option<PathBuf> {
    parse_execstart_flag(content, "--data-dir").map(PathBuf::from)
}

pub fn parse_host_from_service_content(content: &str) -> Option<String> {
    parse_execstart_flag(content, "--host")
}

pub fn parse_port_from_service_content(content: &str) -> Option<u16> {
    parse_execstart_flag(content, "--port")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p >= 1024)
}

pub fn update_port_in_service_content(content: &str, new_port: u16) -> String {
    let mut lines_out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("ExecStart=") {
            lines_out.push(line.to_string());
            continue;
        }
        let cmd = trimmed.trim_start_matches("ExecStart=").trim();
        let mut tokens: Vec<String> = cmd.split_whitespace().map(ToOwned::to_owned).collect();
        let mut replaced = false;
        let mut i = 0usize;
        while i < tokens.len() {
            if tokens[i] == "--port" {
                if i + 1 < tokens.len() {
                    tokens[i + 1] = new_port.to_string();
                } else {
                    tokens.push(new_port.to_string());
                }
                replaced = true;
                break;
            } else if tokens[i].starts_with("--port=") {
                tokens[i] = format!("--port={new_port}");
                replaced = true;
                break;
            }
            i += 1;
        }
        if !replaced {
            tokens.push("--port".to_string());
            tokens.push(new_port.to_string());
        }
        lines_out.push(format!("ExecStart={}", tokens.join(" ")));
    }
    let mut rendered = lines_out.join("\n");
    if content.ends_with('\n') {
        rendered.push('\n');
    }
    rendered
}

pub fn resolve_default_data_dir_with(service_file: &Path, system_data_dir: &Path) -> PathBuf {
    if let Ok(env_dir) = std::env::var("SWATCH_DATA_DIR")
        && !env_dir.trim().is_empty()
    {
        return PathBuf::from(env_dir);
    }
    if cfg!(target_os = "linux") {
        if service_file.exists() {
            if let Ok(content) = fs::read_to_string(service_file)
                && let Some(parsed) = parse_data_dir_from_service_content(&content)
            {
                return parsed;
            }
            return system_data_dir.to_path_buf();
        }
        if system_data_dir.join("swatch.db").exists() {
            return system_data_dir.to_path_buf();
        }
    }
    PathBuf::from("./data")
}

pub fn resolve_default_data_dir() -> PathBuf {
    resolve_default_data_dir_with(
        Path::new("/etc/systemd/system/swatch.service"),
        Path::new("/var/lib/swatch"),
    )
}

pub fn default_data_dir() -> PathBuf {
    resolve_default_data_dir()
}

pub(super) fn is_system_managed_data_dir(data_dir: &Path) -> bool {
    if data_dir.starts_with("/var/lib/swatch")
        || data_dir.starts_with("/etc")
        || data_dir.starts_with("/usr")
    {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = fs::metadata(data_dir)
            && meta.uid() == 0
            && !data_dir.starts_with("/tmp")
        {
            return true;
        }
    }
    false
}

pub fn detect_lan_ipv4() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("8.8.8.8:80").is_ok()
        && let Ok(addr) = sock.local_addr()
        && let std::net::IpAddr::V4(ip) = addr.ip()
        && !ip.is_loopback()
    {
        return ip.to_string();
    }
    "127.0.0.1".to_string()
}

#[cfg(target_os = "linux")]
pub fn sync_sqlite_ownership_to_dir(data_dir: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let Ok(meta) = fs::metadata(data_dir) else {
        return;
    };
    let uid = meta.uid();
    let gid = meta.gid();
    if uid == 0 && gid == 0 {
        return;
    }
    for fname in [
        "swatch.db",
        "swatch.db-wal",
        "swatch.db-shm",
        "swatch.db.pre-update.bak",
        ".update_pending_verify",
    ] {
        let p = data_dir.join(fname);
        if p.exists()
            && let Ok(c_path) = CString::new(p.as_os_str().as_bytes())
        {
            unsafe {
                libc::chown(c_path.as_ptr(), uid, gid);
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn sync_sqlite_ownership_to_dir(_data_dir: &Path) {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetPortOutcome {
    pub port: u16,
    pub service_synced: bool,
    pub service_restarted: bool,
}

fn maybe_sync_systemd_port(data_dir: &Path, new_port: u16) -> (bool, bool) {
    let sandboxed = resolve_lifecycle_root().is_some();
    if !sandboxed && unsafe { libc::geteuid() } != 0 {
        return (false, false);
    }
    let svc_path = map_system_path(SYSTEMD_SERVICE_PATH);
    let Ok(content) = fs::read_to_string(&svc_path) else {
        return (false, false);
    };
    let svc_dir = parse_data_dir_from_service_content(&content)
        .unwrap_or_else(|| map_system_path(DEFAULT_SYSTEM_DATA_DIR));
    let same_dir =
        fs::canonicalize(data_dir).ok() == fs::canonicalize(&svc_dir).ok() || data_dir == svc_dir;
    if !same_dir {
        return (false, false);
    }
    let systemctl = SystemctlControl::new(sandboxed);
    let mut service_synced = false;
    if content.contains("--port") {
        if fs::write(
            &svc_path,
            update_port_in_service_content(&content, new_port),
        )
        .is_err()
        {
            return (false, false);
        }
        systemctl.daemon_reload();
        service_synced = true;
    }
    let restarted = systemctl.is_active("swatch") && systemctl.restart(&["swatch"]);
    (service_synced, restarted)
}

pub async fn run_set_port_command_detailed(
    data_dir: &Path,
    new_port: u16,
) -> Result<SetPortOutcome, AppError> {
    if new_port < 1024 {
        return Err(AppError::BadRequest(
            "Cổng web phải nằm trong khoảng 1024..=65535".into(),
        ));
    }
    let lifecycle = acquire_lifecycle_guard(data_dir)?;
    if let Some((status, body)) = try_local_daemon_json(
        data_dir,
        Method::PUT,
        "/api/v1/settings",
        Some(json!({ "server_port": new_port })),
    )
    .await?
    {
        if !status.is_success() {
            return Err(AppError::BadRequest(daemon_message(
                &body,
                "Không cập nhật được server_port qua daemon",
            )));
        }
        InstallManifest::sync_port(data_dir, new_port)?;
        let (service_synced, service_restarted) = maybe_sync_systemd_port(data_dir, new_port);
        drop(lifecycle);
        return Ok(SetPortOutcome {
            port: new_port,
            service_synced,
            service_restarted,
        });
    }
    drop(lifecycle);
    let session = open_offline_write_session(data_dir)?;
    let writer = DbBatchWriter::start(session.pool.open_writer_conn()?);
    let res = persist_server_port(&writer, new_port).await;
    writer.shutdown().await;
    res?;
    sync_sqlite_ownership_to_dir(data_dir);
    InstallManifest::sync_port(data_dir, new_port)?;
    let (service_synced, service_restarted) = maybe_sync_systemd_port(data_dir, new_port);
    drop(session);
    Ok(SetPortOutcome {
        port: new_port,
        service_synced,
        service_restarted,
    })
}

pub async fn run_set_port_command(data_dir: &Path, new_port: u16) -> Result<u16, AppError> {
    Ok(run_set_port_command_detailed(data_dir, new_port)
        .await?
        .port)
}

pub async fn run_backup_config_command(
    data_dir: &Path,
    output: Option<PathBuf>,
) -> Result<PathBuf, AppError> {
    let db_path = data_dir.join("swatch.db");
    if !db_path.is_file() {
        return Err(AppError::ServiceUnavailable(format!(
            "Cơ sở dữ liệu chưa được khởi tạo: {}",
            db_path.display()
        )));
    }
    let target = output
        .unwrap_or_else(|| data_dir.join(format!("swatch-config-backup-{}.db", unix_now_ms())));
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let target_str = target.to_string_lossy().into_owned();
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.execute("VACUUM INTO ?1", params![target_str])?;
    Ok(target)
}

pub async fn run_reset_password_command(
    data_dir: &Path,
    username: &str,
    new_password: Option<String>,
) -> Result<String, AppError> {
    let plain = new_password.unwrap_or_else(|| random_alphanumeric(16));
    if plain.len() < 8 {
        return Err(AppError::BadRequest(
            "Mật khẩu mới phải có ít nhất 8 ký tự".into(),
        ));
    }
    let uname = username.trim().to_string();
    let lifecycle = acquire_lifecycle_guard(data_dir)?;
    if let Some((list_status, list_body)) =
        try_local_daemon_json(data_dir, Method::GET, "/api/v1/users", None).await?
        && list_status.is_success()
        && let Some(items) = list_body["data"].as_array()
    {
        let matched_id = items.iter().find_map(|item| {
            let name = item["username"].as_str()?;
            name.eq_ignore_ascii_case(&uname)
                .then(|| item["id"].as_i64())
                .flatten()
        });
        let Some(user_id) = matched_id else {
            let existing: Vec<&str> = items
                .iter()
                .filter_map(|item| item["username"].as_str())
                .collect();
            let list_desc = if existing.is_empty() {
                "(chưa có tài khoản nào — hãy khởi động SWatch server trước để bootstrap admin)"
                    .to_string()
            } else {
                existing.join(", ")
            };
            return Err(AppError::NotFound(format!(
                "Không tìm thấy tài khoản '{uname}' trên daemon đang chạy. Hiện có: {list_desc}"
            )));
        };
        if let Some((put_status, put_body)) = try_local_daemon_json(
            data_dir,
            Method::PUT,
            &format!("/api/v1/users/{user_id}"),
            Some(json!({ "password": plain, "is_active": true })),
        )
        .await?
        {
            if !put_status.is_success() {
                return Err(AppError::BadRequest(daemon_message(
                    &put_body,
                    "Không đặt lại được mật khẩu qua daemon",
                )));
            }
            drop(lifecycle);
            return Ok(plain);
        }
    }
    drop(lifecycle);

    let session = open_offline_write_session(data_dir)?;
    let db_path_display = session.pool.db_path().display().to_string();
    let writer = DbBatchWriter::start(session.pool.open_writer_conn()?);
    let hash = hash_password(&plain).await?;
    let now_ms = unix_now_ms();
    let uname_c = uname.clone();
    let db_path_c = db_path_display.clone();

    let res = writer
        .exec_immediate(move |conn| {
            let row: Option<(i64, String)> = conn
                .query_row(
                    "SELECT id, username FROM users WHERE LOWER(username) = LOWER(?1)",
                    params![uname_c],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((user_id, canonical_username)) = row else {
                let mut stmt = conn.prepare("SELECT username FROM users ORDER BY id ASC")?;
                let existing = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                let list_desc = if existing.is_empty() {
                    "(chưa có tài khoản nào — hãy khởi động SWatch server trước để bootstrap admin)"
                        .to_string()
                } else {
                    existing.join(", ")
                };
                return Err(AppError::NotFound(format!(
                    "Không tìm thấy tài khoản '{uname_c}' trong DB {db_path_c}. Hiện có: {list_desc}"
                )));
            };
            let affected = conn.execute(
                "UPDATE users SET password_hash = ?1, is_active = 1, must_change_password = 0, password_locked = 0 WHERE id = ?2",
                params![hash, user_id],
            )?;
            if affected != 1 {
                return Err(AppError::Internal(format!(
                    "Cập nhật mật khẩu thất bại (rows_affected={affected})"
                )));
            }
            conn.execute(
                "INSERT INTO audit_logs(user_id, username, category, action, target_id, client_ip, details_json, created_at) \
                 VALUES(?1, ?2, 'cli', 'cli_reset_password', ?3, '127.0.0.1', '{}', ?4)",
                params![user_id, canonical_username, user_id.to_string(), now_ms],
            )?;
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            Ok(())
        })
        .await;

    writer.shutdown().await;
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    res?;
    Ok(plain)
}

pub fn fallback_port_candidates(preferred_port: u16) -> Vec<u16> {
    (8081u16..=8099)
        .chain(18080u16..=18099)
        .filter(|&p| p != preferred_port)
        .collect()
}

pub async fn bind_listener_with_fallback(
    host: &str,
    preferred_port: u16,
    strict_port: bool,
    writer: &DbBatchWriter,
) -> Result<(tokio::net::TcpListener, u16, bool), AppError> {
    let bind_ip = parse_bind_ip(host)
        .ok_or_else(|| AppError::BadRequest(format!("Địa chỉ bind không hợp lệ: {host}")))?;
    let primary_addr = SocketAddr::new(bind_ip, preferred_port);

    match tokio::net::TcpListener::bind(primary_addr).await {
        Ok(listener) => return Ok((listener, preferred_port, false)),
        Err(err) if err.kind() != io::ErrorKind::AddrInUse || strict_port => {
            return Err(AppError::Internal(format!(
                "Không thể lắng nghe tại {primary_addr}: {err}"
            )));
        }
        Err(_) => {}
    }

    for cand in fallback_port_candidates(preferred_port) {
        let cand_addr = SocketAddr::new(bind_ip, cand);
        match tokio::net::TcpListener::bind(cand_addr).await {
            Ok(listener) => {
                persist_server_port(writer, cand).await?;
                let warn_msg = format!(
                    "Cổng {preferred_port} đang bị tiến trình khác chiếm — SWatch tự động chuyển sang cổng {cand}"
                );
                eprintln!("CẢNH BÁO: {warn_msg}");
                tracing::warn!("{warn_msg}");
                return Ok((listener, cand, true));
            }
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
            Err(e) => {
                return Err(AppError::Internal(format!(
                    "Không thể lắng nghe tại {cand_addr}: {e}"
                )));
            }
        }
    }

    Err(AppError::Internal(format!(
        "Cổng {preferred_port} và toàn bộ dải dự phòng (8081..=8099, 18080..=18099) đều đang bị chiếm."
    )))
}

pub async fn run_update_command_with_options(
    data_dir: &Path,
    check_only: bool,
    no_restart: bool,
) -> Result<String, AppError> {
    let session = open_offline_write_session(data_dir)?;
    let pool = session.pool.clone();
    let writer = DbBatchWriter::start(pool.open_writer_conn()?);
    let hw = HardwareProfile::detect();
    let boot = match bootstrap_system(&pool, &writer, data_dir, 8080).await {
        Ok(b) => b,
        Err(e) => {
            writer.shutdown().await;
            return Err(e);
        }
    };
    let state = match AppState::from_bootstrap(
        data_dir.to_path_buf(),
        pool.clone(),
        writer.clone(),
        boot,
        hw,
    ) {
        Ok(s) => s,
        Err(e) => {
            writer.shutdown().await;
            return Err(e);
        }
    };

    #[cfg(target_os = "linux")]
    let target_bin_override = {
        let sys_bin = PathBuf::from("/usr/local/bin/swatch");
        if sys_bin.exists() {
            Some(sys_bin)
        } else {
            None
        }
    };
    #[cfg(not(target_os = "linux"))]
    let target_bin_override: Option<PathBuf> = None;

    let opts = UpdateApplyOptions {
        manifest_url_override: None,
        target_bin_override,
        restart_process: false,
        respect_apply_gate: false,
        now_ms_override: None,
    };

    let status = match check_for_updates_with_options(&state, opts.clone(), true).await {
        Ok(s) => s,
        Err(e) => {
            writer.shutdown().await;
            sync_sqlite_ownership_to_dir(data_dir);
            return Err(e);
        }
    };

    if let Some(ref err_msg) = status.last_error
        && !err_msg.is_empty()
    {
        writer.shutdown().await;
        sync_sqlite_ownership_to_dir(data_dir);
        return Err(AppError::BadGateway(err_msg.clone()));
    }

    let Some(ref latest) = status.latest_version else {
        writer.shutdown().await;
        sync_sqlite_ownership_to_dir(data_dir);
        return Ok(format!(
            "SWatch đang chạy phiên bản mới nhất: v{}",
            status.current_version
        ));
    };

    if status.state == "up_to_date" {
        writer.shutdown().await;
        sync_sqlite_ownership_to_dir(data_dir);
        return Ok(format!(
            "SWatch đang chạy phiên bản mới nhất: v{} (manifest: v{latest})",
            status.current_version
        ));
    }

    if status.environment == "docker" || status.state == "docker_manual" {
        writer.shutdown().await;
        sync_sqlite_ownership_to_dir(data_dir);
        return Ok(format!(
            "Phát hiện bản mới v{latest} (hiện tại v{}) trong môi trường Docker.\nVui lòng chạy: docker compose pull && docker compose up -d",
            status.current_version
        ));
    }

    if check_only {
        writer.shutdown().await;
        sync_sqlite_ownership_to_dir(data_dir);
        return Ok(format!(
            "Có bản cập nhật mới: v{} -> v{latest} ({}).\nChạy `sw update apply` để tải và cài đặt.",
            status.current_version,
            status.update_type.as_deref().unwrap_or("patch")
        ));
    }

    let applied = apply_pending_update_with_options(&state, opts).await;
    writer.shutdown().await;
    let _ = pool.checkpoint_truncate();
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    let applied_status = applied?;

    if no_restart {
        return Ok(format!(
            "Đã tải, xác thực chữ ký ed25519 và chuẩn bị bản cập nhật v{} -> v{latest} (trạng thái: {}).",
            applied_status.current_version, applied_status.status
        ));
    }

    let can_apply_now = resolve_lifecycle_root().is_some() || unsafe { libc::geteuid() } == 0;
    if can_apply_now {
        match apply_staged_update_default(data_dir).await? {
            ApplyStagedOutcome::Succeeded {
                target_version,
                elapsed_ms,
            } => {
                return Ok(format!(
                    "Đã cập nhật SWatch v{} -> v{target_version} thành công và vượt qua hậu kiểm ({elapsed_ms} ms).",
                    status.current_version
                ));
            }
            ApplyStagedOutcome::RolledBack { reason, .. } => {
                return Err(AppError::Internal(reason));
            }
            ApplyStagedOutcome::NoTrigger => {}
        }
    }

    Ok(format!(
        "Đã chuẩn bị gói cập nhật ký số v{} -> v{latest} và ghi apply-trigger.json cho swatch-apply.service.",
        status.current_version
    ))
}
