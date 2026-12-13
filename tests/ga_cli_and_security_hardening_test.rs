use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use rusqlite::Connection;
use serde_json::Value;
use swatch::cli::cli_command::{
    CliCommand, CompletionShell, LogSource, ServiceAction, UninstallOptions,
};
use swatch::cli::cli_command_tree::COMMAND_TREE;
use swatch::cli::cli_completion::generate_completion_script;
use swatch::cli::cli_exit_codes::{
    EXIT_CANCELLED_OR_NEEDS_CONFIRM, EXIT_GENERAL_ERROR, EXIT_LOCK_BUSY, EXIT_OK,
    EXIT_PERMISSION_DENIED, EXIT_SERVICE_UNAVAILABLE, EXIT_USAGE_ERROR, paint_status_keyword,
};
use swatch::cli::cli_runner::{parse_cli_invocation, parse_cli_invocation_with_tty};
use swatch::cli::single_instance_guard::{acquire_daemon_lock, acquire_lifecycle_lock};
use swatch::config::app_config::bootstrap_system;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::utils::time_formatter::{format_iso8601_utc, unix_now_secs};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_swatch");
const READ_ONLY_JSON_COMMANDS: &[&[&str]] = &[
    &["version"],
    &["status"],
    &["info"],
    &["doctor"],
    &["logs"],
    &["cam", "ls"],
    &["storage", "ls"],
    &["storage", "check"],
    &["user", "ls"],
    &["config", "get"],
    &["update", "status"],
];

fn base_command() -> Command {
    let mut cmd = Command::new(BIN);
    cmd.env_remove("SWATCH_DATA_DIR")
        .env_remove("SWATCH_PORT")
        .env_remove("SWATCH_HOST")
        .env_remove("RUST_LOG")
        .env_remove("NO_COLOR")
        .env_remove("SWATCH_LIFECYCLE_SANDBOX_DIR")
        .env_remove("SWATCH_UNINSTALL_SANDBOX_DIR")
        .stdin(Stdio::null());
    cmd
}

fn run_cli(data_dir: &Path, args: &[&str]) -> Output {
    base_command()
        .args(args)
        .arg("--data-dir")
        .arg(data_dir)
        .output()
        .unwrap()
}

fn run_cli_stdin(data_dir: &Path, args: &[&str], stdin_text: &str) -> Output {
    let mut child = base_command()
        .args(args)
        .arg("--data-dir")
        .arg(data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin_text.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn json_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout không phải JSON hợp lệ: {e}\nstdout={}\nstderr={}",
            stdout_of(out),
            stderr_of(out)
        )
    })
}

fn code_of(out: &Output) -> i32 {
    out.status.code().expect("tiến trình bị tín hiệu chấm dứt")
}

fn assert_code(out: &Output, expected: i32) {
    assert_eq!(
        code_of(out),
        expected,
        "stdout={}\nstderr={}",
        stdout_of(out),
        stderr_of(out)
    );
}

fn dir_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

async fn seed_database(data_dir: &Path) {
    let pool = Arc::new(SqlitePool::open(data_dir).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    bootstrap_system(&pool, &writer, data_dir, 18080)
        .await
        .unwrap();
    writer.shutdown().await;
    pool.checkpoint_truncate().unwrap();
}

fn parse(args: &[&str]) -> swatch::cli::cli_command::CliInvocation {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    parse_cli_invocation(&owned).unwrap_or_else(|e| panic!("phân tích {args:?} thất bại: {e}"))
}

fn parse_err(args: &[&str]) -> String {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    parse_cli_invocation(&owned).unwrap_err()
}

#[test]
fn no_argument_prints_readonly_summary_exit_zero_and_creates_nothing() {
    let dir = TempDir::new().unwrap();
    let out = base_command()
        .env("SWATCH_DATA_DIR", dir.path())
        .output()
        .unwrap();
    assert_code(&out, EXIT_OK);
    let text = stdout_of(&out);
    assert!(text.contains("SWatch v"), "{text}");
    assert!(text.contains("sw --help"), "{text}");
    assert!(text.lines().count() <= 8, "{text}");
    assert!(!text.contains('\u{1b}'));
    assert!(
        dir_entries(dir.path()).is_empty(),
        "sw không đối số phải chỉ-đọc"
    );
}

#[test]
fn help_and_version_exit_zero_without_touching_disk() {
    let dir = TempDir::new().unwrap();
    for args in [
        vec!["--help"],
        vec!["-h"],
        vec!["help"],
        vec!["cam", "--help"],
        vec!["cam"],
        vec!["storage", "-h"],
        vec!["--version"],
        vec!["-V"],
        vec!["version"],
    ] {
        let out = run_cli(dir.path(), &args);
        assert_code(&out, EXIT_OK);
        assert!(!stdout_of(&out).is_empty(), "{args:?}");
    }
    let help = stdout_of(&run_cli(dir.path(), &["--help"]));
    for spec in COMMAND_TREE {
        assert!(help.contains(spec.name), "help thiếu lệnh {}", spec.name);
    }
    assert!(dir_entries(dir.path()).is_empty());
}

#[test]
fn usage_errors_exit_two_with_message_on_stderr() {
    let dir = TempDir::new().unwrap();
    for args in [
        vec!["frobnicate"],
        vec!["cam", "teleport"],
        vec!["cam", "rm"],
        vec!["cam", "rm", "abc"],
        vec!["cam", "edit", "1"],
        vec!["storage", "add"],
        vec!["port"],
        vec!["port", "80"],
        vec!["port", "70000"],
        vec!["passwd"],
        vec!["completion", "fish"],
        vec!["completion"],
        vec!["service", "explode"],
        vec!["logs", "--install", "--update"],
        vec!["status", "extra"],
        vec!["status", "--no-such-flag"],
        vec!["logs", "-n"],
        vec!["logs", "--since", "garbage"],
        vec!["config", "set", "only_key"],
        vec!["update", "schedule"],
    ] {
        let out = run_cli(dir.path(), &args);
        assert_code(&out, EXIT_USAGE_ERROR);
        assert!(
            stdout_of(&out).is_empty(),
            "{args:?} không được in ra stdout"
        );
        assert!(!stderr_of(&out).trim().is_empty(), "{args:?}");
    }
    assert!(dir_entries(dir.path()).is_empty());
}

#[test]
fn readonly_commands_on_empty_dir_never_create_or_migrate_database() {
    let dir = TempDir::new().unwrap();
    for args in [
        vec!["status"],
        vec!["status", "--json"],
        vec!["info"],
        vec!["version", "--json"],
        vec!["logs"],
        vec!["doctor", "--preflight", "--json"],
        vec!["doctor", "--json"],
    ] {
        let out = run_cli(dir.path(), &args);
        assert!(
            matches!(code_of(&out), EXIT_OK | EXIT_GENERAL_ERROR),
            "{args:?}: {}",
            stderr_of(&out)
        );
        assert!(
            dir_entries(dir.path()).is_empty(),
            "{args:?} đã tạo tệp trong data-dir: {:?}",
            dir_entries(dir.path())
        );
    }
    for args in [
        vec!["cam", "ls"],
        vec!["storage", "ls"],
        vec!["storage", "check"],
        vec!["user", "ls"],
        vec!["config", "get"],
        vec!["update", "status"],
    ] {
        let out = run_cli(dir.path(), &args);
        assert_code(&out, EXIT_SERVICE_UNAVAILABLE);
        assert!(stderr_of(&out).contains("chưa được khởi tạo"), "{args:?}");
        assert!(dir_entries(dir.path()).is_empty(), "{args:?}");
    }
    assert!(!dir.path().join("swatch.db").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readonly_commands_do_not_modify_database_and_json_carries_schema_version() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    let db_before = fs::read(dir.path().join("swatch.db")).unwrap();

    for args in READ_ONLY_JSON_COMMANDS {
        let mut full: Vec<&str> = args.to_vec();
        full.push("--json");
        let out = run_cli(dir.path(), &full);
        assert!(
            matches!(code_of(&out), EXIT_OK | EXIT_GENERAL_ERROR),
            "{full:?}: stderr={}",
            stderr_of(&out)
        );
        let value = json_of(&out);
        assert_eq!(value["schema_version"], "1.0", "{full:?}");
        assert!(!stdout_of(&out).contains("INFO swatch"), "{full:?}");
    }

    let db_after = fs::read(dir.path().join("swatch.db")).unwrap();
    assert!(
        db_before == db_after,
        "lệnh đọc không được thay đổi swatch.db"
    );

    let status = json_of(&run_cli(dir.path(), &["status", "--json"]));
    assert_eq!(status["listen_port"], 18080);
    assert_eq!(status["db_initialized"], true);
    assert_eq!(status["db_schema_version"], 3);
    assert_eq!(status["cameras"]["total"], 0);
    assert_eq!(status["storage"]["volumes_count"], 1);
    assert!(status["updater"]["policy"].is_string());

    let storage = json_of(&run_cli(dir.path(), &["storage", "ls", "--json"]));
    assert_eq!(storage["volumes"].as_array().unwrap().len(), 1);
    let users = json_of(&run_cli(dir.path(), &["user", "ls", "--json"]));
    assert_eq!(users["users"][0]["username"], "admin");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verbose_logging_goes_to_stderr_and_keeps_stdout_valid_json() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    let out = base_command()
        .env("RUST_LOG", "debug")
        .args(["status", "--json", "--verbose", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_code(&out, EXIT_OK);
    assert_eq!(json_of(&out)["schema_version"], "1.0");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readonly_database_file_0444_and_readonly_directory_remain_readable() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    let db_path = dir.path().join("swatch.db");
    fs::set_permissions(&db_path, fs::Permissions::from_mode(0o444)).unwrap();

    for args in [
        vec!["status", "--json"],
        vec!["cam", "ls", "--json"],
        vec!["user", "ls", "--json"],
    ] {
        let out = run_cli(dir.path(), &args);
        assert_code(&out, EXIT_OK);
        assert_eq!(json_of(&out)["schema_version"], "1.0");
    }

    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let ro_status = run_cli(dir.path(), &["status", "--json"]);
    let ro_cams = run_cli(dir.path(), &["cam", "ls", "--json"]);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&db_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_code(&ro_status, EXIT_OK);
    assert_code(&ro_cams, EXIT_OK);
    assert_eq!(json_of(&ro_status)["db_initialized"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn piped_output_has_no_ansi_even_when_log_file_contains_escapes() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    fs::write(
        dir.path().join("swatch.log"),
        "\u{1b}[2m2026-11-29T00:00:00Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m swatch: tô màu\n",
    )
    .unwrap();
    for args in [
        vec!["status"],
        vec!["info"],
        vec!["doctor"],
        vec!["logs"],
        vec!["storage", "ls"],
        vec!["storage", "check"],
        vec!["user", "ls"],
        vec!["config", "get"],
        vec!["update", "status"],
    ] {
        let out = run_cli(dir.path(), &args);
        assert!(
            !stdout_of(&out).contains('\u{1b}'),
            "{args:?} chứa ANSI khi pipe"
        );
        assert!(
            !stderr_of(&out).contains('\u{1b}'),
            "{args:?} stderr chứa ANSI"
        );
    }
    let no_color = base_command()
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .args(["doctor", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(!stdout_of(&no_color).contains('\u{1b}'));
    let logs = stdout_of(&run_cli(dir.path(), &["logs"]));
    assert!(logs.contains("INFO swatch: tô màu"), "{logs}");

    assert_eq!(paint_status_keyword("PASS", false), "PASS");
    assert_eq!(
        paint_status_keyword("FAIL", true),
        "\u{1b}[31mFAIL\u{1b}[0m"
    );
    assert_eq!(paint_status_keyword("OTHER", true), "OTHER");
}

#[test]
fn doctor_json_reports_checks_and_exit_one_only_on_failure() {
    let dir = TempDir::new().unwrap();
    let out = run_cli(dir.path(), &["doctor", "--json"]);
    let report = json_of(&out);
    assert_eq!(report["schema_version"], "1.0");
    assert_eq!(report["mode"], "runtime");
    let checks = report["checks"].as_array().unwrap();
    let ids: Vec<&str> = checks.iter().map(|c| c["id"].as_str().unwrap()).collect();
    for expected in [
        "glibc_version",
        "cpu_arch",
        "ram_swap",
        "ntp_sync",
        "ca_certificates",
        "disk_floor",
        "http_port",
        "udp_3702",
        "webrtc_udp_ports",
        "recording_stall",
        "tool_ffmpeg",
        "tool_go2rtc",
    ] {
        assert!(
            ids.contains(&expected),
            "doctor thiếu mục {expected}: {ids:?}"
        );
    }
    for check in checks {
        assert!(matches!(
            check["status"].as_str().unwrap(),
            "PASS" | "WARN" | "FAIL"
        ));
        let id = check["id"].as_str().unwrap();
        if id.starts_with("tool_") {
            assert_ne!(
                check["status"], "FAIL",
                "công cụ tùy chọn không bao giờ FAIL"
            );
        }
    }
    let glibc = checks.iter().find(|c| c["id"] == "glibc_version").unwrap();
    if cfg!(target_env = "gnu") {
        assert_eq!(glibc["status"], "PASS");
    }
    let summary = &report["summary"];
    let fails = summary["fail"].as_u64().unwrap();
    assert_eq!(
        code_of(&out),
        if fails > 0 {
            EXIT_GENERAL_ERROR
        } else {
            EXIT_OK
        }
    );
    assert_eq!(
        report["overall"] == "FAIL",
        fails > 0,
        "overall phải khớp số mục FAIL"
    );

    let preflight = run_cli(dir.path(), &["doctor", "--preflight", "--json"]);
    let preflight_report = json_of(&preflight);
    assert_eq!(preflight_report["mode"], "preflight");
    let preflight_ids: Vec<&str> = preflight_report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert!(!preflight_ids.contains(&"recording_stall"));
    assert!(preflight_ids.contains(&"root"));
    assert!(!dir.path().join("swatch.db").exists());
    assert!(dir_entries(dir.path()).is_empty());
}

#[test]
fn doctor_exits_one_with_valid_json_when_recording_is_stalled() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("runtime-health.json"),
        r#"{"stalled_cameras":[{"camera_id":7,"name":"Cổng chính","stalled_secs":240}]}"#,
    )
    .unwrap();
    let out = run_cli(dir.path(), &["doctor", "--json"]);
    assert_code(&out, EXIT_GENERAL_ERROR);
    let report = json_of(&out);
    assert_eq!(report["overall"], "FAIL");
    let stall = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "recording_stall")
        .unwrap();
    assert_eq!(stall["status"], "FAIL");
    assert!(stall["message"].as_str().unwrap().contains("Cổng chính"));
    assert!(stall["remediation"].is_string());

    let text = run_cli(dir.path(), &["doctor"]);
    assert_code(&text, EXIT_GENERAL_ERROR);
    assert!(stdout_of(&text).contains("[FAIL] recording_stall"));
}

#[test]
fn completion_scripts_are_generated_from_command_tree_and_valid_bash() {
    let dir = TempDir::new().unwrap();
    let bash = run_cli(dir.path(), &["completion", "bash"]);
    assert_code(&bash, EXIT_OK);
    let bash_text = stdout_of(&bash);
    assert!(bash_text.contains("complete -F _swatch_complete swatch sw"));
    assert_eq!(bash_text, generate_completion_script(CompletionShell::Bash));

    let zsh = run_cli(dir.path(), &["completion", "zsh"]);
    assert_code(&zsh, EXIT_OK);
    let zsh_text = stdout_of(&zsh);
    assert!(zsh_text.starts_with("#compdef swatch sw"));
    assert_eq!(zsh_text, generate_completion_script(CompletionShell::Zsh));

    for spec in COMMAND_TREE {
        assert!(bash_text.contains(spec.name), "bash thiếu {}", spec.name);
        assert!(zsh_text.contains(spec.name), "zsh thiếu {}", spec.name);
        for sub in spec.subcommands {
            assert!(bash_text.contains(sub), "bash thiếu {}/{sub}", spec.name);
        }
    }

    let mut checker = Command::new("bash")
        .arg("-n")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    checker
        .stdin
        .take()
        .unwrap()
        .write_all(bash_text.as_bytes())
        .unwrap();
    let checked = checker.wait_with_output().unwrap();
    assert!(
        checked.status.success(),
        "bash -n: {}",
        String::from_utf8_lossy(&checked.stderr)
    );
}

#[test]
fn logs_follow_tails_appended_lines_from_file() {
    let dir = TempDir::new().unwrap();
    let log_path = dir.path().join("swatch.log");
    fs::write(&log_path, "dòng một\ndòng hai\n").unwrap();

    let mut child = base_command()
        .args(["logs", "-n", "1", "-f", "--data-dir"])
        .arg(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let first = rx.recv_timeout(Duration::from_secs(10));
    let second_result = if first.is_ok() {
        let mut file = fs::OpenOptions::new().append(true).open(&log_path).unwrap();
        writeln!(file, "dòng ba mới").unwrap();
        file.flush().unwrap();
        rx.recv_timeout(Duration::from_secs(10))
    } else {
        Err(mpsc::RecvTimeoutError::Timeout)
    };
    child.kill().unwrap();
    child.wait().unwrap();

    assert_eq!(first.unwrap(), "dòng hai");
    assert_eq!(second_result.unwrap(), "dòng ba mới");
}

#[test]
fn logs_read_files_directly_with_since_filter_and_lifecycle_log_sources() {
    let dir = TempDir::new().unwrap();
    let recent = format_iso8601_utc(unix_now_secs());
    fs::write(
        dir.path().join("swatch.log"),
        format!(
            "2020-01-01T00:00:00Z INFO swatch: cũ\n{recent} INFO swatch: mới\n  tiếp nối mới\n"
        ),
    )
    .unwrap();

    let all = stdout_of(&run_cli(dir.path(), &["logs", "-n", "10"]));
    assert!(all.contains("cũ") && all.contains("mới"));
    let since = stdout_of(&run_cli(dir.path(), &["logs", "--since", "1h"]));
    assert!(!since.contains("cũ"), "{since}");
    assert!(
        since.contains("mới") && since.contains("tiếp nối mới"),
        "{since}"
    );
    let since_abs = stdout_of(&run_cli(dir.path(), &["logs", "--since", "2021-01-01"]));
    assert!(!since_abs.contains("cũ") && since_abs.contains("mới"));
    let last_one = stdout_of(&run_cli(dir.path(), &["logs", "-n", "1"]));
    assert_eq!(last_one.lines().count(), 1);
    assert!(dir_entries(dir.path()) == vec!["swatch.log".to_string()]);

    let sandbox = TempDir::new().unwrap();
    let log_dir = sandbox.path().join("var/log/swatch");
    fs::create_dir_all(&log_dir).unwrap();
    fs::write(
        log_dir.join("install-20260101-000000.log"),
        "cài đặt: bước 1\n",
    )
    .unwrap();
    fs::write(log_dir.join("update.log"), "cập nhật: bước A\n").unwrap();
    let install = base_command()
        .env("SWATCH_LIFECYCLE_SANDBOX_DIR", sandbox.path())
        .args(["logs", "--install", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert_code(&install, EXIT_OK);
    assert!(stdout_of(&install).contains("cài đặt: bước 1"));
    let update = base_command()
        .env("SWATCH_LIFECYCLE_SANDBOX_DIR", sandbox.path())
        .args(["logs", "--update", "--data-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(stdout_of(&update).contains("cập nhật: bước A"));

    let empty = TempDir::new().unwrap();
    let missing = run_cli(empty.path(), &["logs"]);
    assert_code(&missing, EXIT_OK);
    assert!(stdout_of(&missing).contains("Chưa có tệp nhật ký"));
    let missing_json = json_of(&run_cli(empty.path(), &["logs", "--json"]));
    assert_eq!(missing_json["lines"].as_array().unwrap().len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirmation_without_tty_exits_five_and_never_hangs_or_mutates() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    let db_before = fs::read(dir.path().join("swatch.db")).unwrap();

    for args in [
        vec!["cam", "rm", "1"],
        vec!["config", "restore", "/nonexistent-backup.db"],
        vec!["update", "apply"],
    ] {
        let out = run_cli(dir.path(), &args);
        assert_code(&out, EXIT_CANCELLED_OR_NEEDS_CONFIRM);
        assert!(
            stderr_of(&out).contains("--yes"),
            "{args:?}: {}",
            stderr_of(&out)
        );
        assert!(stdout_of(&out).is_empty());
    }
    let db_after = fs::read(dir.path().join("swatch.db")).unwrap();
    assert!(db_before == db_after);

    let sandbox = TempDir::new().unwrap();
    let service = sandbox.path().join("etc/systemd/system/swatch.service");
    fs::create_dir_all(service.parent().unwrap()).unwrap();
    fs::write(&service, "[Unit]\n").unwrap();
    let refused = base_command()
        .env("SWATCH_LIFECYCLE_SANDBOX_DIR", sandbox.path())
        .args(["uninstall", "--data-dir"])
        .arg(sandbox.path().join("var/lib/swatch"))
        .output()
        .unwrap();
    assert_code(&refused, EXIT_CANCELLED_OR_NEEDS_CONFIRM);
    assert!(service.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dry_run_reports_plan_without_executing() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    let db_before = fs::read(dir.path().join("swatch.db")).unwrap();
    let out = run_cli(
        dir.path(),
        &["config", "set", "cli_dry_key", "1", "--dry-run"],
    );
    assert_code(&out, EXIT_OK);
    assert!(stdout_of(&out).contains("[dry-run]"));
    let json_out = run_cli(dir.path(), &["cam", "rm", "1", "--dry-run", "--json"]);
    assert_code(&json_out, EXIT_OK);
    let plan = json_of(&json_out);
    assert_eq!(plan["dry_run"], true);
    assert_eq!(plan["performed"], false);
    let sandbox = TempDir::new().unwrap();
    let service = sandbox.path().join("etc/systemd/system/swatch.service");
    fs::create_dir_all(service.parent().unwrap()).unwrap();
    fs::write(&service, "[Unit]\n").unwrap();
    let uninstall = base_command()
        .env("SWATCH_LIFECYCLE_SANDBOX_DIR", sandbox.path())
        .args(["uninstall", "--dry-run", "--data-dir"])
        .arg(sandbox.path().join("var/lib/swatch"))
        .output()
        .unwrap();
    assert_code(&uninstall, EXIT_OK);
    assert!(service.exists());
    assert!(fs::read(dir.path().join("swatch.db")).unwrap() == db_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_locks_yield_exit_six_for_offline_writes() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;

    {
        let _lifecycle = acquire_lifecycle_lock(dir.path()).unwrap();
        let out = run_cli_stdin(
            dir.path(),
            &["passwd", "admin", "--stdin"],
            "NewPassword123\n",
        );
        assert_code(&out, EXIT_LOCK_BUSY);
        assert!(stderr_of(&out).contains("khóa"), "{}", stderr_of(&out));
        let out = run_cli(dir.path(), &["config", "set", "cli_lock_key", "x"]);
        assert_code(&out, EXIT_LOCK_BUSY);
        let out = run_cli(dir.path(), &["port", "19091"]);
        assert_code(&out, EXIT_LOCK_BUSY);
    }

    {
        let _daemon = acquire_daemon_lock(dir.path()).unwrap();
        let out = run_cli(dir.path(), &["config", "set", "cli_lock_key", "x"]);
        assert_code(&out, EXIT_LOCK_BUSY);
        assert!(stderr_of(&out).contains("đang chạy"), "{}", stderr_of(&out));
        let out = run_cli_stdin(
            dir.path(),
            &["passwd", "admin", "--stdin"],
            "NewPassword123\n",
        );
        assert_code(&out, EXIT_LOCK_BUSY);
        let out = run_cli(dir.path(), &["migrate"]);
        assert_code(&out, EXIT_LOCK_BUSY);
        let status = json_of(&run_cli(dir.path(), &["status", "--json"]));
        assert_eq!(status["daemon_reachable"], true);
    }

    let out = run_cli(
        dir.path(),
        &["config", "set", "cli_lock_key", "x", "--json"],
    );
    assert_code(&out, EXIT_OK);
    assert_eq!(json_of(&out)["schema_version"], "1.0");
}

#[test]
fn system_data_dir_writes_without_root_exit_four_with_sudo_hint() {
    if is_root() {
        return;
    }
    let system_dir = "/etc/swatch-cli-test-nonexistent";
    for args in [
        vec!["passwd", "admin", "--stdin"],
        vec!["config", "set", "k", "v"],
        vec!["cam", "rm", "1", "--yes"],
        vec!["migrate"],
        vec!["port", "9000"],
    ] {
        let out = run_cli(Path::new(system_dir), &args);
        assert_code(&out, EXIT_PERMISSION_DENIED);
        assert!(
            stderr_of(&out).contains("sudo sw"),
            "{args:?}: {}",
            stderr_of(&out)
        );
    }
    for args in [
        vec!["service", "start"],
        vec!["install", "--yes"],
        vec!["repair"],
        vec!["uninstall", "--yes"],
    ] {
        let out = run_cli(Path::new(system_dir), &args);
        assert_code(&out, EXIT_PERMISSION_DENIED);
    }
    assert!(!Path::new(system_dir).exists());
    let readonly = run_cli(Path::new(system_dir), &["status", "--json"]);
    assert_code(&readonly, EXIT_OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passwd_clears_lock_flags_and_user_ls_reflects_it() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    let db_path = dir.path().join("swatch.db");
    let old_hash: String = {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE users SET must_change_password = 1, password_locked = 1 WHERE username = 'admin'",
            [],
        )
        .unwrap();
        conn.query_row(
            "SELECT password_hash FROM users WHERE username = 'admin'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };

    let before = json_of(&run_cli(dir.path(), &["user", "ls", "--json"]));
    assert_eq!(before["users"][0]["must_change_password"], true);
    assert_eq!(before["users"][0]["password_locked"], true);

    let short = run_cli_stdin(dir.path(), &["passwd", "admin", "--stdin"], "short\n");
    assert_code(&short, EXIT_GENERAL_ERROR);

    let missing_user = run_cli_stdin(
        dir.path(),
        &["passwd", "ghost", "--stdin"],
        "ValidPass123!\n",
    );
    assert_code(&missing_user, EXIT_GENERAL_ERROR);
    assert!(stderr_of(&missing_user).contains("admin"));

    let ok = run_cli_stdin(
        dir.path(),
        &["passwd", "admin", "--stdin", "--json"],
        "ValidPass123!\n",
    );
    assert_code(&ok, EXIT_OK);
    let payload = json_of(&ok);
    assert_eq!(payload["password_generated"], false);
    assert!(
        payload.get("password").is_none(),
        "không in lại mật khẩu do người dùng nhập"
    );
    assert!(!stdout_of(&ok).contains("ValidPass123!"));

    let after = json_of(&run_cli(dir.path(), &["user", "ls", "--json"]));
    assert_eq!(after["users"][0]["must_change_password"], false);
    assert_eq!(after["users"][0]["password_locked"], false);
    let new_hash: String = Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT password_hash FROM users WHERE username = 'admin'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_ne!(old_hash, new_hash);

    let generated = run_cli(dir.path(), &["passwd", "admin", "--json"]);
    assert_code(&generated, EXIT_OK);
    let generated_json = json_of(&generated);
    assert_eq!(generated_json["password_generated"], true);
    assert_eq!(generated_json["password"].as_str().unwrap().len(), 16);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_get_hides_secrets_and_set_backup_restore_roundtrip() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    let secret_values: Vec<String> = {
        let conn = Connection::open(dir.path().join("swatch.db")).unwrap();
        ["master_enc_key", "jwt_secret"]
            .iter()
            .map(|key| {
                conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                    r.get(0)
                })
                .unwrap()
            })
            .collect()
    };

    let listing = run_cli(dir.path(), &["config", "get", "--json"]);
    assert_code(&listing, EXIT_OK);
    let text = stdout_of(&listing);
    assert!(!text.contains("master_enc_key") && !text.contains("jwt_secret"));
    for secret in &secret_values {
        assert!(!text.contains(secret.as_str()), "rò rỉ giá trị bí mật");
    }
    let plain = stdout_of(&run_cli(dir.path(), &["config", "get"]));
    assert!(plain.contains("server_port"));
    assert!(!plain.contains("jwt_secret"));
    let port = run_cli(dir.path(), &["config", "get", "server_port"]);
    assert_eq!(stdout_of(&port).trim(), "18080");
    for key in ["jwt_secret", "master_enc_key"] {
        let hidden = run_cli(dir.path(), &["config", "get", key]);
        assert_code(&hidden, EXIT_GENERAL_ERROR);
        assert!(!stdout_of(&hidden).contains(&secret_values[0]));
        let set = run_cli(dir.path(), &["config", "set", key, "x"]);
        assert_code(&set, EXIT_GENERAL_ERROR);
    }
    assert_code(
        &run_cli(dir.path(), &["config", "get", "no_such_setting"]),
        EXIT_GENERAL_ERROR,
    );
    assert_code(
        &run_cli(dir.path(), &["config", "set", "server_port", "80"]),
        EXIT_GENERAL_ERROR,
    );
    assert_code(
        &run_cli(dir.path(), &["config", "set", "Bad-Key", "x"]),
        EXIT_GENERAL_ERROR,
    );

    assert_code(
        &run_cli(dir.path(), &["config", "set", "cli_roundtrip", "alpha"]),
        EXIT_OK,
    );
    assert_eq!(
        stdout_of(&run_cli(dir.path(), &["config", "get", "cli_roundtrip"])).trim(),
        "alpha"
    );

    let backup_file = dir.path().join("backup-out.db");
    let backup = run_cli(
        dir.path(),
        &[
            "config",
            "backup",
            "--output",
            backup_file.to_str().unwrap(),
            "--json",
        ],
    );
    assert_code(&backup, EXIT_OK);
    assert_eq!(json_of(&backup)["schema_version"], "1.0");
    assert!(backup_file.is_file());

    assert_code(
        &run_cli(dir.path(), &["config", "set", "cli_roundtrip", "beta"]),
        EXIT_OK,
    );
    let restored = run_cli(
        dir.path(),
        &[
            "config",
            "restore",
            backup_file.to_str().unwrap(),
            "--yes",
            "--json",
        ],
    );
    assert_code(&restored, EXIT_OK);
    assert!(json_of(&restored)["previous_db_backup"].is_string());
    assert_eq!(
        stdout_of(&run_cli(dir.path(), &["config", "get", "cli_roundtrip"])).trim(),
        "alpha"
    );

    let garbage = dir.path().join("garbage.db");
    fs::write(&garbage, b"khong phai sqlite").unwrap();
    assert_code(
        &run_cli(
            dir.path(),
            &["config", "restore", garbage.to_str().unwrap(), "--yes"],
        ),
        EXIT_GENERAL_ERROR,
    );

    let migrate = run_cli(dir.path(), &["migrate", "--json"]);
    assert_code(&migrate, EXIT_OK);
    let migrated = json_of(&migrate);
    assert_eq!(migrated["applied"], false);
    assert_eq!(migrated["to_version"], migrated["latest_version"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storage_check_reports_failures_with_exit_one() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    Connection::open(dir.path().join("swatch.db"))
        .unwrap()
        .execute(
            "UPDATE storage_volumes SET min_free_percent = 0.0, reserved_free_bytes = 0",
            [],
        )
        .unwrap();
    let healthy = run_cli(dir.path(), &["storage", "check", "--json"]);
    assert_code(&healthy, EXIT_OK);
    let rows = json_of(&healthy);
    assert_eq!(rows["volumes"][0]["status"], "PASS");

    let mount: String = Connection::open(dir.path().join("swatch.db"))
        .unwrap()
        .query_row("SELECT mount_path FROM storage_volumes LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    fs::remove_file(Path::new(&mount).join(".swatch_volume_meta")).unwrap();
    let broken = run_cli(dir.path(), &["storage", "check", "--json"]);
    assert_code(&broken, EXIT_GENERAL_ERROR);
    let broken_json = json_of(&broken);
    assert_eq!(broken_json["volumes"][0]["status"], "FAIL");
    assert_eq!(broken_json["volumes"][0]["meta_valid"], false);
}

#[test]
fn parser_builds_full_command_tree_and_global_flags() {
    let tree: Vec<(Vec<&str>, CliCommand)> = vec![
        (vec!["status"], CliCommand::Status),
        (vec!["info"], CliCommand::Info),
        (vec!["version"], CliCommand::Version),
        (vec!["-V"], CliCommand::Version),
        (vec!["--version"], CliCommand::Version),
        (vec!["doctor"], CliCommand::Doctor { preflight: false }),
        (
            vec!["doctor", "--preflight"],
            CliCommand::Doctor { preflight: true },
        ),
        (
            vec!["service", "restart"],
            CliCommand::Service {
                action: ServiceAction::Restart,
            },
        ),
        (
            vec!["service", "status"],
            CliCommand::Service {
                action: ServiceAction::Status,
            },
        ),
        (vec!["cam", "ls"], CliCommand::CamLs),
        (vec!["cam", "rm", "7"], CliCommand::CamRm { camera_id: 7 }),
        (vec!["storage", "ls"], CliCommand::StorageLs),
        (vec!["storage", "check"], CliCommand::StorageCheck),
        (
            vec!["storage", "set-default", "2"],
            CliCommand::StorageSetDefault {
                target: "2".into(),
                apply_cameras: false,
            },
        ),
        (
            vec!["storage", "grant", "/mnt/rec"],
            CliCommand::StorageGrant {
                path: "/mnt/rec".into(),
            },
        ),
        (vec!["user", "ls"], CliCommand::UserLs),
        (vec!["config", "get"], CliCommand::ConfigGet { key: None }),
        (
            vec!["config", "get", "server_port"],
            CliCommand::ConfigGet {
                key: Some("server_port".into()),
            },
        ),
        (
            vec!["config", "set", "k", "v"],
            CliCommand::ConfigSet {
                key: "k".into(),
                value: "v".into(),
            },
        ),
        (
            vec!["config", "backup"],
            CliCommand::ConfigBackup { output: None },
        ),
        (
            vec!["config", "restore", "/tmp/b.db"],
            CliCommand::ConfigRestore {
                file: PathBuf::from("/tmp/b.db"),
            },
        ),
        (vec!["port", "9090"], CliCommand::Port { port: 9090 }),
        (vec!["set-port", "9090"], CliCommand::Port { port: 9090 }),
        (vec!["update", "status"], CliCommand::UpdateStatus),
        (vec!["update", "check"], CliCommand::UpdateCheck),
        (
            vec!["update", "apply", "--no-restart"],
            CliCommand::UpdateApply { no_restart: true },
        ),
        (vec!["update", "rollback"], CliCommand::UpdateRollback),
        (
            vec!["update", "apply-staged"],
            CliCommand::UpdateApplyStaged,
        ),
        (
            vec!["update", "schedule", "show"],
            CliCommand::UpdateScheduleShow,
        ),
        (
            vec![
                "update",
                "schedule",
                "set",
                "00:00,12:00",
                "--policy",
                "notify_only",
            ],
            CliCommand::UpdateScheduleSet {
                times: "00:00,12:00".into(),
                policy: Some("notify_only".into()),
            },
        ),
        (vec!["repair"], CliCommand::Repair),
        (vec!["migrate"], CliCommand::Migrate),
        (
            vec!["completion", "zsh"],
            CliCommand::Completion {
                shell: CompletionShell::Zsh,
            },
        ),
        (
            vec!["release-sign", "a", "b"],
            CliCommand::ReleaseSign {
                args: vec!["a".into(), "b".into()],
            },
        ),
        (
            vec!["passwd", "admin", "--stdin"],
            CliCommand::Passwd {
                username: "admin".into(),
                password: None,
                from_stdin: true,
            },
        ),
        (
            vec!["reset-password", "Admin", "Secret!234"],
            CliCommand::Passwd {
                username: "Admin".into(),
                password: Some("Secret!234".into()),
                from_stdin: false,
            },
        ),
        (
            vec!["backup", "/tmp/legacy.db"],
            CliCommand::ConfigBackup {
                output: Some(PathBuf::from("/tmp/legacy.db")),
            },
        ),
    ];
    for (args, expected) in tree {
        let mut full = vec!["swatch"];
        full.extend(args.iter().copied());
        assert_eq!(parse(&full).cmd, expected, "{args:?}");
    }

    assert_eq!(parse(&["sw"]).cmd, CliCommand::QuickSummary);
    assert!(matches!(
        parse(&["sw", "--help"]).cmd,
        CliCommand::Help { topic: None }
    ));
    assert!(matches!(
        parse(&["sw", "cam", "ls", "--help"]).cmd,
        CliCommand::Help { topic: Some(ref t) } if t == "cam"
    ));

    let logs = parse(&["sw", "logs", "-n", "20", "-f", "--since", "10m", "--update"]);
    assert_eq!(
        logs.cmd,
        CliCommand::Logs {
            lines: 20,
            follow: true,
            since: Some("10m".into()),
            source: LogSource::Update,
        }
    );
    assert!(matches!(
        parse(&["sw", "logs", "-n", "999999"]).cmd,
        CliCommand::Logs { lines: 5000, .. }
    ));

    let uninstall = parse(&["sw", "uninstall", "--purge-all", "-y", "--dry-run"]);
    assert!(uninstall.assume_yes && uninstall.dry_run);
    assert_eq!(
        uninstall.cmd,
        CliCommand::Uninstall(UninstallOptions {
            purge_videos: true,
            purge_media: true,
            purge_db: true,
            purge_logs: true,
            keep_db: false,
        })
    );
    assert!(matches!(
        parse(&["sw", "uninstall", "--purge-media"]).cmd,
        CliCommand::Uninstall(UninstallOptions {
            purge_videos: false,
            purge_media: true,
            purge_db: false,
            ..
        })
    ));

    let flags = parse(&[
        "sw",
        "--json",
        "status",
        "-q",
        "-v",
        "--data-dir=/tmp/x",
        "-y",
        "--dry-run",
    ]);
    assert!(flags.json && flags.quiet && flags.verbose && flags.assume_yes && flags.dry_run);
    assert_eq!(flags.data_dir, PathBuf::from("/tmp/x"));
    assert_eq!(flags.cmd, CliCommand::Status);

    match parse(&[
        "sw",
        "cam",
        "add",
        "rtsp://10.0.0.2/live",
        "-u",
        "a",
        "-p",
        "-secret",
        "--name",
        "Cổng",
    ])
    .cmd
    {
        CliCommand::CamAdd(args) => {
            assert_eq!(args.target, "rtsp://10.0.0.2/live");
            assert_eq!(args.username, "a");
            assert_eq!(args.password, "-secret");
            assert_eq!(args.name.as_deref(), Some("Cổng"));
            assert_eq!(args.record_stream, "main");
            assert_eq!(args.rtsp_port, 554);
        }
        other => panic!("{other:?}"),
    }
    match parse(&[
        "sw",
        "cam",
        "edit",
        "3",
        "--disable",
        "--record-mode",
        "events_only",
    ])
    .cmd
    {
        CliCommand::CamEdit(args) => {
            assert_eq!(args.camera_id, 3);
            assert_eq!(args.enabled, Some(false));
            assert_eq!(args.record_mode.as_deref(), Some("events_only"));
        }
        other => panic!("{other:?}"),
    }
    match parse(&[
        "sw",
        "install",
        "--port",
        "9000",
        "--no-start",
        "--skip-deps",
        "--recordings-dir",
        "/srv/rec",
    ])
    .cmd
    {
        CliCommand::Install(opts) => {
            assert_eq!(opts.port, Some(9000));
            assert!(opts.no_start && opts.skip_deps);
            assert_eq!(opts.channel, "stable");
            assert_eq!(opts.recordings_dir, Some(PathBuf::from("/srv/rec")));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        parse(&["swatch", "--port", "18090"]).cmd,
        CliCommand::Start {
            port: Some(18090),
            ..
        }
    ));
    assert!(matches!(
        parse(&["swatch", "start", "--strict-port", "--wait-pid", "42", "--host", "127.0.0.1"]).cmd,
        CliCommand::Start { strict_port: true, wait_pid: Some(42), ref host, .. } if host == "127.0.0.1"
    ));

    let legacy = parse_cli_invocation_with_tty(
        &[
            "sw".to_string(),
            "uninstall".to_string(),
            "--delete-videos".to_string(),
            "--keep-db".to_string(),
        ],
        false,
    )
    .unwrap();
    assert!(matches!(
        legacy.cmd,
        CliCommand::Uninstall(UninstallOptions {
            purge_videos: true,
            keep_db: true,
            ..
        })
    ));

    assert!(parse_err(&["sw", "port", "1023"]).contains("1024"));
    assert!(parse_err(&["sw", "bogus"]).contains("bogus"));
    assert!(parse_err(&["sw", "--nope"]).contains("--nope"));
    assert!(parse_err(&["sw", "status", "--json=1"]).contains("không nhận giá trị"));
}

#[test]
fn exit_code_constants_match_contract() {
    assert_eq!(
        [
            EXIT_OK,
            EXIT_GENERAL_ERROR,
            EXIT_USAGE_ERROR,
            EXIT_SERVICE_UNAVAILABLE,
            EXIT_PERMISSION_DENIED,
            EXIT_CANCELLED_OR_NEEDS_CONFIRM,
            EXIT_LOCK_BUSY
        ],
        [0, 1, 2, 3, 4, 5, 6]
    );
}

async fn build_ga_security_app() -> (TempDir, swatch::app_state::AppState, axum::Router, String) {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let hw = swatch::config::hardware_profile::HardwareProfile::detect();
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
        .await
        .unwrap();
    let state = swatch::app_state::AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool,
        writer,
        boot,
        hw,
    )
    .unwrap();
    let jwt =
        swatch::utils::crypto_helper::create_jwt(&state.jwt_secret, 1, "admin", "admin", 3600)
            .unwrap();
    let app = swatch::build_router(state.clone());
    (dir, state, app, jwt)
}

async fn insert_ga_camera(
    state: &swatch::app_state::AppState,
    name: &str,
    record_mode: &str,
    detect_source: &str,
    snapshot_url: Option<&str>,
    enabled: bool,
) -> i64 {
    let name_s = name.to_string();
    let mode_s = record_mode.to_string();
    let detect_s = detect_source.to_string();
    let snap_s = snapshot_url.map(ToOwned::to_owned);
    let now_ms = swatch::utils::time_formatter::unix_now_ms();
    let uuid = format!("ga-cam-{now_ms}-{name}");
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(\
                 uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, \
                 ingest_engine, main_rtsp_url, sub_rtsp_url, snapshot_url, sync_time_onvif, \
                 rtsp_transport, record_mode, record_schedule_json, record_stream, detect_source, \
                 storage_volume_id, enabled, status, created_at) \
                 VALUES(?1, ?2, '10.10.0.10', 80, 554, 'Generic', 'GA', 'admin', '', \
                 'retina', 'rtsp://10.10.0.10:554/main', NULL, ?3, 0, \
                 'tcp', ?4, '{}', 'main', ?5, 1, ?6, 'online', ?7)",
                rusqlite::params![
                    uuid,
                    name_s,
                    snap_s,
                    mode_s,
                    detect_s,
                    i64::from(enabled),
                    now_ms
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn query_token_and_api_key_rejected_401_and_stream_ticket_single_use_scoped_expired_and_capped()
 {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::json;
    use swatch::modules::auth::stream_ticket_service::{
        MAX_PENDING_STREAM_TICKETS, STREAM_TICKET_TTL_MS, StreamTicketService,
    };
    use tower::ServiceExt;

    let (_dir, state, app, admin_jwt) = build_ga_security_app().await;
    let cam1 = insert_ga_camera(&state, "Gate 1", "always", "onvif", None, true).await;
    let cam2 = insert_ga_camera(&state, "Gate 2", "always", "onvif", None, true).await;

    let api_key_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/api-keys")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "name": "ga-client", "role": "admin" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(api_key_resp.status(), StatusCode::OK);
    let api_key_body: Value =
        serde_json::from_slice(&api_key_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let raw_api_key = api_key_body["data"]["raw_token"]
        .as_str()
        .unwrap()
        .to_string();

    for uri in [
        format!("/api/v1/streams/{cam1}/snapshot.jpg?token={admin_jwt}"),
        format!("/api/v1/streams/{cam1}/snapshot.jpg?api_key={raw_api_key}"),
        format!("/api/v1/ws/events?token={admin_jwt}"),
        format!("/api/v1/ws/events?api_key={raw_api_key}"),
    ] {
        let resp = app
            .clone()
            .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "must reject {uri}");
    }

    for (hdr_name, hdr_val) in [
        ("authorization", format!("Bearer {admin_jwt}")),
        ("x-api-key", raw_api_key.clone()),
        ("cookie", format!("swatch_session={admin_jwt}")),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/auth/me")
                    .header(hdr_name, hdr_val)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "header {hdr_name} must remain valid"
        );
    }

    let issue_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/stream-ticket")
                .header("x-api-key", &raw_api_key)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "scope_path_prefix": format!("/api/v1/streams/{cam1}/") }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(issue_resp.status(), StatusCode::OK);
    let issued: Value =
        serde_json::from_slice(&issue_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let ticket = issued["data"]["ticket"].as_str().unwrap().to_string();
    assert_eq!(ticket.len(), 64);
    assert_eq!(issued["data"]["expires_in_secs"], 30);
    assert!(issued["data"]["expires_at_ms"].as_i64().unwrap() > 0);

    let first_use = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam1}/snapshot.jpg?ticket={ticket}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first_use.status(), StatusCode::NOT_FOUND);

    let second_use = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam1}/snapshot.jpg?ticket={ticket}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(second_use.status(), StatusCode::UNAUTHORIZED);

    let scoped_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/stream-ticket")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "scope_path_prefix": format!("/api/v1/streams/{cam1}/") }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let scoped_json: Value =
        serde_json::from_slice(&scoped_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let scoped_ticket = scoped_json["data"]["ticket"].as_str().unwrap().to_string();

    let wrong_scope = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam2}/snapshot.jpg?ticket={scoped_ticket}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_scope.status(), StatusCode::UNAUTHORIZED);

    let non_stream = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/users?ticket={scoped_ticket}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(non_stream.status(), StatusCode::UNAUTHORIZED);

    let svc = StreamTicketService::new();
    let base_ms = 1_750_000_000_000i64;
    let (exp_ticket, exp_at) = svc
        .issue_ticket_at(
            1,
            "admin",
            "admin",
            None,
            Some("/api/v1/streams/1/".into()),
            base_ms,
        )
        .unwrap();
    assert_eq!(exp_at, base_ms + STREAM_TICKET_TTL_MS);
    assert!(
        svc.consume_ticket_at(
            &exp_ticket,
            "/api/v1/streams/1/mse",
            base_ms + STREAM_TICKET_TTL_MS + 1
        )
        .is_none()
    );

    let cap_svc = StreamTicketService::new();
    for _ in 0..MAX_PENDING_STREAM_TICKETS {
        cap_svc
            .issue_ticket_at(1, "admin", "admin", None, None, base_ms)
            .unwrap();
    }
    assert_eq!(cap_svc.pending_count(), MAX_PENDING_STREAM_TICKETS);
    let overflow = cap_svc.issue_ticket_at(1, "admin", "admin", None, None, base_ms);
    assert!(matches!(
        overflow,
        Err(swatch::utils::api_response::AppError::TooManyRequests(_))
    ));
    assert!(
        cap_svc
            .issue_ticket_at(
                1,
                "admin",
                "admin",
                None,
                None,
                base_ms + STREAM_TICKET_TTL_MS + 5,
            )
            .is_ok()
    );
    assert_eq!(cap_svc.pending_count(), 1);

    state.writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whep_returns_503_when_go2rtc_is_disabled() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let (_dir, state, app, admin_jwt) = build_ga_security_app().await;
    let cam_id = insert_ga_camera(&state, "WhepCam", "always", "onvif", None, true).await;

    let offer_sdp = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:0\r\n";
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/streams/{cam_id}/whep?stream=main"))
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/sdp")
                .body(Body::from(offer_sdp))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["success"], false);
    assert!(body["message"].as_str().unwrap().contains("go2rtc"));
    assert!(state.whep_sessions.lock().await.is_empty());

    state.writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storage_unwritable_dir_returns_403_with_grant_command_and_no_sudo() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::json;
    use tower::ServiceExt;

    let storage_grant_src = fs::read_to_string("src/modules/storage/storage_grant.rs").unwrap();
    let storage_ctrl_src = fs::read_to_string("src/modules/storage/storage_controller.rs").unwrap();
    assert!(
        !storage_grant_src.contains("\"sudo\""),
        "storage_grant.rs không được gọi sudo"
    );
    assert!(
        !storage_ctrl_src.contains("\"sudo\""),
        "storage_controller.rs không được gọi sudo"
    );

    if is_root() {
        return;
    }

    let (_dir, state, app, admin_jwt) = build_ga_security_app().await;
    let ro_parent = TempDir::new().unwrap();
    let target_dir = ro_parent.path().join("restricted_recordings");
    fs::set_permissions(ro_parent.path(), fs::Permissions::from_mode(0o555)).unwrap();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/storage/volumes")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "name": "Locked Disk",
                        "mount_path": target_dir.to_string_lossy(),
                        "min_free_percent": 10.0,
                        "is_default": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    fs::set_permissions(ro_parent.path(), fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["success"], false);
    assert_eq!(body["code"], "STORAGE_PERMISSION_REQUIRED");
    let expected_cmd = format!("sudo swatch storage grant '{}'", target_dir.display());
    assert_eq!(body["grant_command"], expected_cmd);

    state.writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stall_tracker_detects_silent_stall_restarts_with_cooldown_and_syncs_doctor_json() {
    use bytes::Bytes;
    use swatch::events::system_event::SystemEvent;
    use swatch::modules::hardware::recording_stall_monitor::{
        DEFAULT_RESTART_COOLDOWN_MS, DEFAULT_STALL_THRESHOLD_MS, StallTracker,
    };
    use swatch::modules::ingest::media_hub::MediaHub;
    use swatch::modules::ingest::media_packet::{
        MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
    };
    use swatch::modules::storage::micro_fmp4_writer::{
        MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig,
    };
    use swatch::modules::storage::recording_io_worker::RecordingIoWorker;

    let (dir, state, _app, _jwt) = build_ga_security_app().await;
    let cam_id = insert_ga_camera(&state, "Sân Trước", "always", "onvif", None, true).await;

    let (vol_id, vol_uuid, vol_path): (i64, String, String) = state
        .pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();
    let fmp4_writer = MicroFmp4Writer::new(
        state.pool.clone(),
        state.writer.clone(),
        state.event_bus.clone(),
        state.db_uuid.clone(),
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: "ga-stall-uuid".into(),
            stream_type: "main".into(),
            record_mode: "always".into(),
            record_schedule_json: "{}".into(),
            rotate_secs: 60,
            rotate_offset_sec: 0,
        },
        WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: vol_uuid,
            mount_path: PathBuf::from(&vol_path),
            min_free_percent: 0.0,
            reserved_free_bytes: 0,
        },
    );
    let mut io_worker = RecordingIoWorker::start(fmp4_writer, 16);
    assert!(io_worker.started_at_ms() > 0);
    assert_eq!(io_worker.last_disk_write_ms(), 0);

    let mut avc1 = Vec::new();
    let body = [0u8; 78];
    avc1.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    avc1.extend_from_slice(b"avc1");
    avc1.extend_from_slice(&body);
    let codec = StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 1280,
        height: 720,
        fps: 25,
        video_sample_entry: avc1,
        pixel_aspect_ratio: None,
        param_fingerprint: b"ga-stall-h264".to_vec(),
        audio_codec: None,
        audio_sample_rate: 0,
        audio_channels: 0,
        audio_sample_entry: None,
    };
    let codec_arc = Arc::new(codec.clone());
    let pkt1 = Arc::new(MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 3_600,
        wall_clock_ms: 1_750_000_000_000,
        is_keyframe: true,
        codec_info: Some(codec_arc.clone()),
        session_epoch: 1,
        rtp_loss: 0,
    });
    let pkt2 = Arc::new(MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x22]),
        pts_90k: 180_000,
        dts_90k: 180_000,
        duration_90k: 3_600,
        wall_clock_ms: 1_750_000_002_000,
        is_keyframe: true,
        codec_info: Some(codec_arc),
        session_epoch: 1,
        rtp_loss: 0,
    });
    assert!(io_worker.try_enqueue_packet(pkt1));
    assert!(io_worker.try_enqueue_packet(pkt2));
    io_worker.flush_and_close().await;
    assert!(
        io_worker.last_disk_write_ms() > 0,
        "MicroFmp4Writer phải cập nhật AtomicI64 last_disk_write_ms khi ghi đĩa"
    );
    io_worker.shutdown().await;

    let t0 = 1_760_000_000_000i64;
    let (hub, _tx) = MediaHub::start_synthetic(cam_id, codec.clone(), Vec::new());
    hub.set_recording_health_for_test(
        t0 - DEFAULT_STALL_THRESHOLD_MS - 60_000,
        t0 - DEFAULT_STALL_THRESHOLD_MS - 30_000,
        false,
    );
    state.media_hubs.lock().await.insert(cam_id, hub);

    let mut ev_rx = state.event_bus.subscribe();
    let mut tracker = StallTracker::new();
    let out1 = tracker.evaluate_and_recover_at(&state, t0).await;
    assert_eq!(out1.stalled_cameras.len(), 1);
    assert_eq!(out1.stalled_cameras[0].camera_id, cam_id);
    assert!(out1.stalled_cameras[0].stalled_secs >= 210);
    assert_eq!(out1.restarted_camera_ids, vec![cam_id]);

    let mut saw_stall_event = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if matches!(
            ev,
            SystemEvent::RecordingStalled { camera_id, restarted: true, .. } if camera_id == cam_id
        ) {
            saw_stall_event = true;
            break;
        }
    }
    assert!(saw_stall_event, "phải phát SystemEvent::RecordingStalled");

    let doctor_out = run_cli(dir.path(), &["doctor", "--json"]);
    assert_code(&doctor_out, EXIT_GENERAL_ERROR);
    let doctor_json = json_of(&doctor_out);
    let stall_check = doctor_json["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "recording_stall")
        .unwrap();
    assert_eq!(stall_check["status"], "FAIL");
    assert!(
        stall_check["message"]
            .as_str()
            .unwrap()
            .contains("Sân Trước")
    );

    let (hub_cooldown, _tx2) = MediaHub::start_synthetic(cam_id, codec.clone(), Vec::new());
    hub_cooldown.set_recording_health_for_test(
        t0 - DEFAULT_STALL_THRESHOLD_MS - 60_000,
        t0 - DEFAULT_STALL_THRESHOLD_MS - 30_000,
        false,
    );
    if let Some(old) = state.media_hubs.lock().await.insert(cam_id, hub_cooldown) {
        old.stop().await;
    }

    let out_cooldown = tracker.evaluate_and_recover_at(&state, t0 + 60_000).await;
    assert_eq!(out_cooldown.stalled_cameras.len(), 1);
    assert!(
        out_cooldown.restarted_camera_ids.is_empty(),
        "phải tôn trọng cooldown 5 phút giữa 2 lần restart cùng camera"
    );

    let out_after_cooldown = tracker
        .evaluate_and_recover_at(&state, t0 + DEFAULT_RESTART_COOLDOWN_MS + 1_000)
        .await;
    assert_eq!(out_after_cooldown.restarted_camera_ids, vec![cam_id]);

    let (hub_ok, _tx3) = MediaHub::start_synthetic(cam_id, codec, Vec::new());
    let t_recover = t0 + DEFAULT_RESTART_COOLDOWN_MS + 10_000;
    hub_ok.set_recording_health_for_test(t_recover - 500_000, t_recover - 2_000, false);
    if let Some(old) = state.media_hubs.lock().await.insert(cam_id, hub_ok) {
        old.stop().await;
    }
    let out_ok = tracker.evaluate_and_recover_at(&state, t_recover).await;
    assert!(out_ok.stalled_cameras.is_empty());

    let doctor_ok = run_cli(dir.path(), &["doctor", "--json"]);
    let doctor_ok_json = json_of(&doctor_ok);
    let stall_ok = doctor_ok_json["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "recording_stall")
        .unwrap();
    assert_eq!(stall_ok["status"], "PASS");

    swatch::modules::cameras::camera_service::stop_all_camera_workers(&state).await;
    state.writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn luma_motion_detector_isolates_slow_camera_timeout_and_prunes_stale_trackers() {
    use bytes::Bytes;
    use jpeg_encoder::{ColorType, Encoder};
    use std::collections::HashMap;
    use std::time::Instant;
    use swatch::modules::ingest::luma_motion_detector::{
        LumaGridTracker, run_luma_cycle_with_fetcher,
    };
    use tokio::sync::Mutex;

    let (_dir, state, _app, _jwt) = build_ga_security_app().await;
    let slow_cam = insert_ga_camera(
        &state,
        "Slow Cam",
        "always",
        "sub_keyframe",
        Some("http://10.10.0.11/snap.jpg"),
        true,
    )
    .await;
    let fast_cam = insert_ga_camera(
        &state,
        "Fast Cam",
        "always",
        "sub_keyframe",
        Some("http://10.10.0.12/snap.jpg"),
        true,
    )
    .await;
    let disabled_cam = insert_ga_camera(
        &state,
        "Disabled Cam",
        "always",
        "sub_keyframe",
        Some("http://10.10.0.13/snap.jpg"),
        false,
    )
    .await;

    let mut jpeg = Vec::new();
    let rgb = vec![120u8; 32 * 32 * 3];
    Encoder::new(&mut jpeg, 80)
        .encode(&rgb, 32, 32, ColorType::Rgb)
        .unwrap();
    let jpeg_bytes = Bytes::from(jpeg);

    let trackers: Arc<Mutex<HashMap<i64, LumaGridTracker>>> = Arc::new(Mutex::new(HashMap::new()));
    {
        let mut map = trackers.lock().await;
        map.insert(999_999, LumaGridTracker::new());
        map.insert(disabled_cam, LumaGridTracker::new());
    }

    let started = Instant::now();
    let succeeded = run_luma_cycle_with_fetcher(
        &state,
        &trackers,
        2,
        Duration::from_millis(250),
        move |_st, cid| {
            let jpg = jpeg_bytes.clone();
            async move {
                if cid == slow_cam {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                Ok(jpg)
            }
        },
    )
    .await;
    let elapsed = started.elapsed();

    assert_eq!(succeeded, 1);
    assert!(
        elapsed < Duration::from_millis(1_200),
        "camera chậm không được làm treo vòng lặp vượt timeout: {elapsed:?}"
    );
    let map = trackers.lock().await;
    assert!(map.contains_key(&fast_cam));
    assert!(!map.contains_key(&999_999));
    assert!(!map.contains_key(&disabled_cam));

    state.writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn systemd_notify_delivers_ready_and_watchdog_and_log_redactor_hides_secrets() {
    use std::os::unix::net::UnixDatagram;
    use swatch::modules::hardware::watchdog_service::send_watchdog_heartbeat;
    use swatch::utils::crypto_helper::redact_url_credentials;
    use swatch::utils::systemd_notify::notify_ready;

    let (_dir, state, _app, _jwt) = build_ga_security_app().await;
    let sock_dir = TempDir::new().unwrap();
    let sock_path = sock_dir.path().join("notify.sock");
    let listener = UnixDatagram::bind(&sock_path).unwrap();
    listener
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    unsafe {
        std::env::set_var("NOTIFY_SOCKET", &sock_path);
    }
    let ready_ok = notify_ready(18080);
    let wd_ok = send_watchdog_heartbeat(&state).await;
    unsafe {
        std::env::remove_var("NOTIFY_SOCKET");
    }

    assert!(ready_ok);
    assert!(wd_ok);

    let mut buf1 = [0u8; 128];
    let n1 = listener.recv(&mut buf1).unwrap();
    assert!(String::from_utf8_lossy(&buf1[..n1]).contains("READY=1"));

    let mut buf2 = [0u8; 128];
    let n2 = listener.recv(&mut buf2).unwrap();
    assert_eq!(&buf2[..n2], b"WATCHDOG=1");

    let sample = "err connecting rtsp://admin:TopSecretPass99!@192.168.1.20:554/stream1?token=eyJabc&api_key=swk_1234";
    let safe = redact_url_credentials(sample);
    assert!(!safe.contains("TopSecretPass99!"));
    assert!(!safe.contains("eyJabc"));
    assert!(!safe.contains("swk_1234"));
    assert!(safe.contains("rtsp://***@192.168.1.20:554/stream1"));

    state.writer.shutdown().await;
}

#[test]
fn doctor_arch_check_supports_arm_and_fails_unsupported_in_preflight() {
    use swatch::cli::cli_doctor::CheckStatus;
    use swatch::cli::cli_doctor_checks::evaluate_arch_check;

    assert_eq!(
        evaluate_arch_check("x86_64", true).status,
        CheckStatus::Pass
    );
    assert_eq!(
        evaluate_arch_check("aarch64", true).status,
        CheckStatus::Pass
    );
    assert_eq!(evaluate_arch_check("arm", true).status, CheckStatus::Pass);
    assert_eq!(
        evaluate_arch_check("riscv64", true).status,
        CheckStatus::Fail
    );
    assert_eq!(
        evaluate_arch_check("riscv64", false).status,
        CheckStatus::Warn
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_guard_rejects_query_token_and_api_key_even_with_valid_cookie_or_bearer() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let (_dir, state, app, admin_jwt) = build_ga_security_app().await;

    let with_bearer_and_query_token = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/cameras?token=leaked_secret")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        with_bearer_and_query_token.status(),
        StatusCode::UNAUTHORIZED
    );

    let with_cookie_and_query_key = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/cameras?api_key=swk_leaked")
                .header("cookie", format!("swatch_session={admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(with_cookie_and_query_key.status(), StatusCode::UNAUTHORIZED);

    let clean_cookie = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/cameras")
                .header("cookie", format!("swatch_session={admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(clean_cookie.status(), StatusCode::OK);

    state.writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_mutating_commands_route_through_running_daemon_even_when_must_change_password() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use swatch::config::auto_config_backup::{
        AutoBackupReason, MIRROR_BACKUP_DIR_NAME, run_auto_config_backup,
        should_run_daily_auto_backup,
    };
    use swatch::utils::time_formatter::unix_now_ms;
    use tower::ServiceExt;

    let (dir, state, app, admin_jwt) = build_ga_security_app().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listen_port = listener.local_addr().unwrap().port();
    let port_str = listen_port.to_string();

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE settings SET value = ?1 WHERE key = 'server_port'",
                [port_str],
            )?;
            conn.execute(
                "UPDATE users SET must_change_password = 1, password_locked = 1 WHERE username = 'admin'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let blocked_web = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/cameras")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blocked_web.status(), StatusCode::FORBIDDEN);

    let first_backup = run_auto_config_backup(&state, AutoBackupReason::DailyIfChanged)
        .await
        .unwrap();
    assert!(first_backup.created);
    let backup_file = first_backup.backup_path.unwrap();
    assert!(
        !dir.path()
            .join("recordings")
            .join(MIRROR_BACKUP_DIR_NAME)
            .exists(),
        "không được mirror cấu hình vào volume mặc định nằm trong data_dir"
    );

    state
        .writer
        .exec_immediate(|conn| {
            conn.execute(
                "UPDATE settings SET value = '1' WHERE key = 'auto_backup_last_at_ms'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(should_run_daily_auto_backup(&state, unix_now_ms()));
    let skipped = run_auto_config_backup(&state, AutoBackupReason::DailyIfChanged)
        .await
        .unwrap();
    assert!(!skipped.created);
    assert!(
        !should_run_daily_auto_backup(&state, unix_now_ms()),
        "DailyIfChanged không đổi hash vẫn phải cập nhật mốc thời gian kiểm tra"
    );

    let _daemon_lock = acquire_daemon_lock(dir.path()).unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    let cfg_out = run_cli(
        dir.path(),
        &["config", "set", "prerecord_secs", "11", "--json"],
    );
    assert_code(&cfg_out, EXIT_OK);
    assert_eq!(json_of(&cfg_out)["value"], "11");

    let pw_out = run_cli_stdin(
        dir.path(),
        &["passwd", "admin", "--stdin", "--json"],
        "DaemonRoutedPass99!\n",
    );
    assert_code(&pw_out, EXIT_OK);
    let users_after = json_of(&run_cli(dir.path(), &["user", "ls", "--json"]));
    assert_eq!(users_after["users"][0]["must_change_password"], false);
    assert_eq!(users_after["users"][0]["password_locked"], false);

    let restore_out = run_cli(
        dir.path(),
        &[
            "config",
            "restore",
            backup_file.to_str().unwrap(),
            "--yes",
            "--json",
        ],
    );
    assert_code(&restore_out, EXIT_OK);

    let port_out = run_cli(dir.path(), &["port", "19455", "--json"]);
    assert_code(&port_out, EXIT_OK);
    assert_eq!(json_of(&port_out)["port"], 19455);

    server.abort();
    state.writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recording_stall_monitor_detects_sub_stream_stall() {
    use swatch::modules::hardware::recording_stall_monitor::{
        DEFAULT_STALL_THRESHOLD_MS, StallTracker,
    };
    use swatch::modules::ingest::media_hub::MediaHub;
    use swatch::modules::ingest::media_packet::{StreamCodecInfo, VideoCodecType};

    let (_dir, state, _app, _jwt) = build_ga_security_app().await;
    let cam_id = insert_ga_camera(&state, "SubCam", "always", "onvif", None, true).await;
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE cameras SET record_stream = 'sub' WHERE id = ?1",
                [cam_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let codec = StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 640,
        height: 360,
        fps: 15,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: Vec::new(),
        audio_codec: None,
        audio_sample_rate: 0,
        audio_channels: 0,
        audio_sample_entry: None,
    };
    let t0 = 1_760_000_000_000i64;
    let (sub_hub, _tx) = MediaHub::start_synthetic(cam_id, codec, Vec::new());
    sub_hub.set_recording_health_for_test(
        t0 - DEFAULT_STALL_THRESHOLD_MS - 60_000,
        t0 - DEFAULT_STALL_THRESHOLD_MS - 45_000,
        false,
    );
    state.sub_media_hubs.lock().await.insert(cam_id, sub_hub);

    let mut tracker = StallTracker::new();
    let outcome = tracker.evaluate_and_recover_at(&state, t0).await;
    assert_eq!(outcome.stalled_cameras.len(), 1);
    assert_eq!(outcome.stalled_cameras[0].camera_id, cam_id);
    assert_eq!(outcome.restarted_camera_ids, vec![cam_id]);

    swatch::modules::cameras::camera_service::stop_all_camera_workers(&state).await;
    state.writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_offline_and_install_reject_when_daemon_lock_is_held() {
    let dir = TempDir::new().unwrap();
    seed_database(dir.path()).await;
    let daemon_guard = acquire_daemon_lock(dir.path()).unwrap();

    let check_out = run_cli(dir.path(), &["update", "check"]);
    assert_code(&check_out, EXIT_LOCK_BUSY);

    let apply_out = run_cli(dir.path(), &["update", "apply", "--yes"]);
    assert_code(&apply_out, EXIT_LOCK_BUSY);
    drop(daemon_guard);

    let sandbox = TempDir::new().unwrap();
    let sandbox_data = sandbox.path().join("var/lib/swatch");
    fs::create_dir_all(&sandbox_data).unwrap();
    let sandbox_daemon = acquire_daemon_lock(&sandbox_data).unwrap();
    let install_out = base_command()
        .env("SWATCH_LIFECYCLE_SANDBOX_DIR", sandbox.path())
        .args([
            "install",
            "--yes",
            "--no-start",
            "--data-dir",
            sandbox_data.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_code(&install_out, EXIT_LOCK_BUSY);
    drop(sandbox_daemon);
}
