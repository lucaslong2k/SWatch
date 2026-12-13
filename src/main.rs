use std::io::Write;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::params;
use swatch::app_state::AppState;
use swatch::cli::cli_command::{CliCommand, CliInvocation};
use swatch::cli::cli_dispatch::{dispatch, quiet_suppresses_output};
use swatch::cli::cli_exit_codes::{CliError, EXIT_USAGE_ERROR};
use swatch::cli::cli_privilege::ensure_linux_root_privilege;
use swatch::cli::cli_runner::{
    bind_listener_with_fallback, parse_cli_invocation, sync_sqlite_ownership_to_dir,
};
use swatch::cli::cli_runtime_listener::{
    RuntimeListener, format_listener_urls, remove_runtime_listener, write_runtime_listener_atomic,
};
use swatch::cli::install_manifest::InstallManifest;
use swatch::cli::rotating_log_writer::RotatingFileMakeWriter;
use swatch::cli::single_instance_guard::acquire_daemon_lock;
use swatch::config::admin_init_mode::AdminInitMode;
use swatch::config::app_config::{bootstrap_system_with_mode, read_system_settings};
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::modules::cameras::camera_service::{start_all_enabled_cameras, trigger_time_sync};
use swatch::modules::storage::startup_crash_recovery::run_startup_crash_recovery;
use swatch::modules::system::updater_service::{
    UPDATE_PENDING_MARKER, complete_post_update_verification, wait_for_pid_exit,
};
use swatch::utils::systemd_notify::{notify_ready, notify_stopping};
use swatch::{build_router, start_background_services};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn default_log_targets() -> Targets {
    let raw = std::env::var("RUST_LOG")
        .ok()
        .filter(|s| !s.trim().is_empty());
    raw.as_deref()
        .and_then(|s| Targets::from_str(s).ok())
        .unwrap_or_else(|| {
            Targets::from_str("info,swatch=info,retina=error").expect("valid default log targets")
        })
}

fn init_cli_stderr_tracing() {
    tracing_subscriber::registry()
        .with(default_log_targets())
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false),
        )
        .init();
}

fn exit_with_error(err: &CliError) -> ! {
    eprintln!("Lỗi: {}", err.message);
    std::process::exit(err.code);
}

fn write_stdout(text: &str) {
    if text.is_empty() {
        return;
    }
    let mut stdout = std::io::stdout();
    let _ = stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush());
}

fn run_cli_command(inv: &CliInvocation) -> ! {
    if inv.verbose {
        init_cli_stderr_tracing();
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build SWatch CLI current-thread runtime");
    match runtime.block_on(dispatch(inv)) {
        Ok(output) => {
            if !(inv.quiet && !inv.json && quiet_suppresses_output(&inv.cmd)) {
                write_stdout(&output.stdout);
            }
            std::process::exit(output.exit_code);
        }
        Err(err) => exit_with_error(&err),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let inv = match parse_cli_invocation(&args) {
        Ok(inv) => inv,
        Err(msg) => {
            eprintln!("Lỗi cú pháp: {msg}\nChạy `sw --help` để xem hướng dẫn.");
            std::process::exit(EXIT_USAGE_ERROR);
        }
    };

    if let Err(err) = ensure_linux_root_privilege(&inv) {
        exit_with_error(&err);
    }

    let CliCommand::Start {
        host,
        port,
        strict_port,
        wait_pid,
    } = inv.cmd.clone()
    else {
        run_cli_command(&inv);
    };
    let cpu_cores = HardwareProfile::cached().cpu_cores;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(cpu_cores.max(2))
        .enable_all()
        .build()
        .expect("failed to build SWatch server multi-thread runtime");
    runtime.block_on(run_start_mode(
        host,
        port,
        strict_port,
        inv.data_dir,
        wait_pid,
    ));
}

async fn run_start_mode(
    host: String,
    port: Option<u16>,
    strict_port: bool,
    data_dir: std::path::PathBuf,
    wait_pid: Option<u32>,
) {
    if let Some(pid) = wait_pid {
        wait_for_pid_exit(pid, Duration::from_secs(30));
    }
    let file_writer = RotatingFileMakeWriter::new(&data_dir, true);
    tracing_subscriber::registry()
        .with(default_log_targets())
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(file_writer)
                .with_ansi(true),
        )
        .init();

    let daemon_guard = match acquire_daemon_lock(&data_dir) {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("{}", e.message);
            std::process::exit(e.code);
        }
    };

    match run_server(host, port, strict_port, data_dir).await {
        Ok(update_restart) => {
            drop(daemon_guard);
            if update_restart {
                tracing::info!("Exiting with status 42 so systemd restarts updated SWatch");
                std::process::exit(42);
            }
        }
        Err(e) => {
            eprintln!("SWatch dừng do lỗi: {e}");
            tracing::error!("SWatch stopped with error: {e}");
            drop(daemon_guard);
            std::process::exit(1);
        }
    }
}

async fn run_server(
    host: String,
    cli_port: Option<u16>,
    strict_port: bool,
    data_dir: std::path::PathBuf,
) -> Result<bool, Box<dyn std::error::Error>> {
    let pool = Arc::new(SqlitePool::open(&data_dir)?);
    let writer = DbBatchWriter::start(pool.open_writer_conn()?);
    let hardware = HardwareProfile::refresh_cache();

    let boot = bootstrap_system_with_mode(
        &pool,
        &writer,
        &data_dir,
        cli_port.unwrap_or(8080),
        AdminInitMode::HeadlessLocked,
    )
    .await?;
    if boot.admin_created {
        tracing::warn!(
            "First-run bootstrap completed: admin account is locked until a password is set (run: sudo swatch passwd admin), volume={}",
            boot.default_volume_path.display()
        );
    }

    let listen_port = match cli_port {
        Some(p) => p,
        None => pool
            .read(read_system_settings)?
            .server_port
            .clamp(1024, 65535) as u16,
    };

    let state = AppState::from_bootstrap(data_dir.clone(), pool, writer, boot, hardware)?;

    let rec = run_startup_crash_recovery(&state.pool, &state.writer, &state.event_bus)?;
    if rec.scanned > 0 {
        tracing::info!(
            "StartupCrashRecovery: scanned={}, recovered={}, missing={}",
            rec.scanned,
            rec.recovered,
            rec.missing_files
        );
    }

    let started = start_all_enabled_cameras(&state).await?;
    tracing::info!("Started {started} enabled camera ingest worker(s)");
    let bg_handles = start_background_services(&state);

    let sync_state = state.clone();
    let sync_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(24 * 3600));
        interval.tick().await;
        loop {
            interval.tick().await;
            let cam_ids: Vec<i64> = sync_state
                .pool
                .read(|conn| {
                    let mut stmt = conn.prepare(
                        "SELECT id FROM cameras WHERE enabled = 1 AND sync_time_onvif = 1",
                    )?;
                    let rows = stmt
                        .query_map(params![], |r| r.get(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(rows)
                })
                .unwrap_or_default();
            for cid in cam_ids {
                let _ = trigger_time_sync(&sync_state, cid).await;
            }
        }
    });

    let app = build_router(state.clone());
    let (listener, actual_port, fell_back) =
        bind_listener_with_fallback(&host, listen_port, strict_port, &state.writer).await?;
    if fell_back {
        sync_sqlite_ownership_to_dir(&data_dir);
        InstallManifest::sync_port(&data_dir, actual_port)?;
    }
    let bind_addr = listener
        .local_addr()
        .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], actual_port)));
    let bound_host = bind_addr.ip().to_string();
    let rt_listener = RuntimeListener {
        bind_addr: bind_addr.to_string(),
        host: bound_host.clone(),
        port: actual_port,
        pid: std::process::id(),
        updated_at_ms: swatch::utils::time_formatter::unix_now_ms(),
    };
    if let Err(err) = write_runtime_listener_atomic(&data_dir, &rt_listener) {
        tracing::warn!("Không ghi được runtime-listener.json: {err}");
    }
    complete_post_update_verification(&data_dir, None);
    let (local_url, _) = format_listener_urls(&bound_host, actual_port, &bound_host);
    println!("SWatch NVR đang chạy tại: {local_url} (bind={bind_addr})");
    tracing::info!("SWatch NVR listening on http://{bind_addr}");
    notify_ready(actual_port);

    let shutdown_notify = state.shutdown_notify.clone();

    let serve_res = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal(shutdown_notify))
    .await;
    remove_runtime_listener(&data_dir);
    serve_res?;
    notify_stopping();

    sync_handle.abort();
    for h in bg_handles {
        h.abort();
    }
    let _ = swatch::modules::cameras::camera_service::stop_all_camera_workers(&state).await;
    state.writer.shutdown().await;
    let _ = state.pool.checkpoint_truncate();
    let update_restart = data_dir.join(UPDATE_PENDING_MARKER).exists();
    Ok(update_restart)
}

async fn shutdown_signal(shutdown_notify: Arc<tokio::sync::Notify>) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
        _ = shutdown_notify.notified() => {},
    }
}
