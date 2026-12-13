use std::collections::BTreeSet;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use swatch::app_state::AppState;
use swatch::build_router;
use swatch::cli::cli_runner::run_reset_password_command;
use swatch::cli::cli_uninstall::run_uninstall_with_prompter;
use swatch::cli::install_database_initializer::{DatabaseInitRequest, initialize_database};
use swatch::cli::install_manifest::InstallManifest;
use swatch::cli::install_port_picker::{install_port_candidates, pick_port_with};
use swatch::cli::uninstall_artifact_detector::detect_undeclared_artifacts;
use swatch::cli::uninstall_choices::PurgeSelection;
use swatch::cli::uninstall_paths::UninstallPaths;
use swatch::cli::uninstall_prompter::UninstallPrompter;
use swatch::config::admin_init_mode::AdminInitMode;
use swatch::config::app_config::bootstrap_system_with_mode;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::utils::crypto_helper::{sha256_file_hex, verify_password};
use swatch::utils::ed25519_verifier::{derive_public_key_hex, sign_ed25519_hex};
use tempfile::TempDir;
use tower::ServiceExt;

const BIN: &str = env!("CARGO_BIN_EXE_swatch");
const SIGNING_SEED: &str = "0707070707070707070707070707070707070707070707070707070707070707";

fn lifecycle_command(sandbox: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.env("SWATCH_LIFECYCLE_SANDBOX_DIR", sandbox)
        .env_remove("SWATCH_UNINSTALL_SANDBOX_DIR")
        .env_remove("SWATCH_DATA_DIR")
        .env_remove("SWATCH_PORT")
        .env_remove("SWATCH_HOST")
        .env_remove("SWATCH_LIFECYCLE_SIM_MISSING_PACKAGES")
        .env_remove("NO_COLOR")
        .stdin(Stdio::null());
    cmd
}

fn run(sandbox: &Path, args: &[&str]) -> Output {
    lifecycle_command(sandbox).args(args).output().unwrap()
}

fn data_dir(sandbox: &Path) -> PathBuf {
    sandbox.join("var/lib/swatch")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn json_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stdout_of(out)))
}

fn code_of(out: &Output) -> i32 {
    out.status.code().unwrap()
}

fn install(sandbox: &Path, extra: &[&str]) -> Output {
    let data = data_dir(sandbox);
    let mut args = vec![
        "install",
        "--yes",
        "--no-start",
        "--skip-deps",
        "--data-dir",
        data.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    run(sandbox, &args)
}

fn assert_ok(out: &Output) {
    assert_eq!(
        code_of(out),
        0,
        "stdout: {}\nstderr: {}",
        stdout_of(out),
        stderr_of(out)
    );
}

fn walk(dir: &Path, root: &Path, out: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        out.insert(path.strip_prefix(root).unwrap().display().to_string());
        if entry.file_type().unwrap().is_dir() {
            walk(&path, root, out);
        }
    }
}

fn snapshot(root: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

fn undeclared_files(sandbox: &Path, manifest: &InstallManifest) -> Vec<PathBuf> {
    let p = &manifest.paths;
    let mut declared: Vec<PathBuf> = vec![
        p.binary_path.clone(),
        p.prev_binary_path.clone(),
        p.symlink_path.clone(),
    ];
    declared.extend(p.systemd_units.iter().cloned());
    declared.extend(p.legacy_cleanup_paths.iter().cloned());
    declared.extend(p.lock_files.iter().cloned());
    let mut dirs = vec![p.data_dir.clone(), p.log_dir.clone()];
    dirs.extend(
        manifest
            .storage_volumes
            .iter()
            .map(|v| v.mount_path.clone()),
    );
    let mut all = BTreeSet::new();
    walk(sandbox, sandbox, &mut all);
    all.into_iter()
        .map(|rel| sandbox.join(rel))
        .filter(|path| !path.is_dir() || path.is_symlink())
        .filter(|path| !declared.contains(path) && !dirs.iter().any(|d| path.starts_with(d)))
        .collect()
}

fn load_manifest(sandbox: &Path) -> InstallManifest {
    InstallManifest::load_or_none(&data_dir(sandbox))
        .unwrap()
        .expect("install-manifest.json phải tồn tại")
}

fn open_db(sandbox: &Path) -> Connection {
    Connection::open_with_flags(
        data_dir(sandbox).join("swatch.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
}

fn setting(conn: &Connection, key: &str) -> String {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .unwrap()
}

fn admin_flags(conn: &Connection) -> (i64, i64) {
    conn.query_row(
        "SELECT must_change_password, password_locked FROM users WHERE username = 'admin'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn seed_user_data(sandbox: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let data = data_dir(sandbox);
    let ext_parent = sandbox.join("mnt/ext_hdd");
    fs::create_dir_all(&ext_parent).unwrap();
    let ext_vol = ext_parent.join("swatch");
    let added = run(
        sandbox,
        &[
            "storage",
            "add",
            ext_vol.to_str().unwrap(),
            "--name",
            "External",
            "--data-dir",
            data.to_str().unwrap(),
        ],
    );
    assert_ok(&added);
    let ext_clip = ext_vol.join("cam_2/2026-12-05/seg.mp4");
    let int_clip = data.join("recordings/cam_1/clip.mp4");
    let media = data.join("exports/evidence_clip.mp4");
    for file in [&ext_clip, &int_clip, &media] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, b"swatch-bytes").unwrap();
    }
    (ext_clip, int_clip, media)
}

struct ScriptedPrompter {
    questions: Vec<String>,
    answer_all: bool,
}

impl UninstallPrompter for ScriptedPrompter {
    fn confirm(&mut self, question: &str) -> bool {
        self.questions.push(question.to_string());
        self.answer_all || question.starts_with("Xác nhận gỡ phần mềm")
    }
}

#[test]
fn dry_run_prints_plan_without_touching_disk() {
    let sandbox = TempDir::new().unwrap();
    let before = snapshot(sandbox.path());
    let out = install(sandbox.path(), &["--dry-run"]);
    assert_ok(&out);
    assert!(stdout_of(&out).contains("[dry-run]"));
    assert!(stdout_of(&out).contains("install-manifest.json"));
    assert_eq!(snapshot(sandbox.path()), before);

    let json_out = install(sandbox.path(), &["--dry-run", "--json"]);
    assert_ok(&json_out);
    let plan = json_of(&json_out);
    assert_eq!(plan["dry_run"], true);
    assert_eq!(plan["performed"], false);
    assert!(plan["plan"].as_array().unwrap().len() >= 8);
    assert_eq!(snapshot(sandbox.path()), before);
}

#[test]
fn install_declares_every_artifact_and_is_idempotent() {
    let sandbox = TempDir::new().unwrap();
    let out = install(sandbox.path(), &[]);
    assert_ok(&out);
    assert!(stdout_of(&out).contains("sudo swatch passwd admin"));

    let manifest = load_manifest(sandbox.path());
    let p = &manifest.paths;
    assert!(p.binary_path.is_file());
    assert_eq!(fs::read_link(&p.symlink_path).unwrap(), Path::new("swatch"));
    for unit in &p.systemd_units {
        let body = fs::read_to_string(unit).unwrap();
        assert!(
            !body.contains('#'),
            "{} không được chứa comment",
            unit.display()
        );
    }
    let service = fs::read_to_string(&p.systemd_units[0]).unwrap();
    assert!(service.contains(&format!("--port {}", manifest.server_port)));
    assert!(service.contains("Type=notify"));
    assert!(!service.contains("ReadWritePaths"));
    assert!(
        fs::read_to_string(&p.systemd_units[1])
            .unwrap()
            .contains("PathExists=/var/lib/swatch/staged/apply-trigger.json")
    );

    let conn = open_db(sandbox.path());
    assert_eq!(
        setting(&conn, "server_port"),
        manifest.server_port.to_string()
    );
    assert_eq!(admin_flags(&conn), (0, 1));
    assert!(manifest.user_created_by_installer && manifest.group_created_by_installer);
    assert_eq!(manifest.install_logs.len(), 1);
    assert!(undeclared_files(sandbox.path(), &manifest).is_empty());

    let logs = run(
        sandbox.path(),
        &[
            "logs",
            "--install",
            "--data-dir",
            data_dir(sandbox.path()).to_str().unwrap(),
        ],
    );
    assert_ok(&logs);
    assert!(stdout_of(&logs).contains("[PASS]"));

    let db_uuid = setting(&conn, "db_uuid");
    let hash_before: String = conn
        .query_row(
            "SELECT password_hash FROM users WHERE username='admin'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let unit_before = fs::read(&p.systemd_units[0]).unwrap();
    drop(conn);

    let again = install(sandbox.path(), &[]);
    assert_ok(&again);
    let manifest_again = load_manifest(sandbox.path());
    assert_eq!(manifest_again.installed_at_ms, manifest.installed_at_ms);
    assert_eq!(manifest_again.server_port, manifest.server_port);
    assert_eq!(
        manifest_again.storage_volumes.len(),
        manifest.storage_volumes.len()
    );
    assert!(!manifest_again.paths.prev_binary_path.exists());
    assert_eq!(fs::read(&p.systemd_units[0]).unwrap(), unit_before);
    let conn = open_db(sandbox.path());
    assert_eq!(setting(&conn, "db_uuid"), db_uuid);
    let users: i64 = conn
        .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
        .unwrap();
    assert_eq!(users, 1);
    let hash_after: String = conn
        .query_row(
            "SELECT password_hash FROM users WHERE username='admin'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hash_after, hash_before);
    assert!(undeclared_files(sandbox.path(), &manifest_again).is_empty());
}

#[test]
fn port_selection_is_synced_across_db_unit_and_manifest() {
    assert_eq!(
        pick_port_with(&install_port_candidates(8080), |p| p != 8080 && p != 8081),
        Some(8082)
    );
    assert_eq!(
        pick_port_with(&install_port_candidates(8080), |p| p >= 18080),
        Some(18080)
    );

    let default_busy = TcpListener::bind("0.0.0.0:8080").is_err();
    let sandbox = TempDir::new().unwrap();
    assert_ok(&install(sandbox.path(), &[]));
    let manifest = load_manifest(sandbox.path());
    let port = manifest.server_port;
    assert!(install_port_candidates(8080).contains(&port));
    if default_busy {
        assert_ne!(port, 8080);
    }

    let wanted = free_port();
    assert_ok(&install(sandbox.path(), &["--port", &wanted.to_string()]));
    let manifest = load_manifest(sandbox.path());
    assert_eq!(manifest.server_port, wanted);
    assert_eq!(
        setting(&open_db(sandbox.path()), "server_port"),
        wanted.to_string()
    );
    assert!(
        fs::read_to_string(&manifest.paths.systemd_units[0])
            .unwrap()
            .contains(&format!("--port {wanted}"))
    );

    let blocker = TcpListener::bind("0.0.0.0:0").unwrap();
    let busy = blocker.local_addr().unwrap().port();
    let fresh = TempDir::new().unwrap();
    let refused = install(fresh.path(), &["--port", &busy.to_string()]);
    assert_eq!(code_of(&refused), 1);
    assert!(stderr_of(&refused).contains(&busy.to_string()));
    assert!(snapshot(fresh.path()).is_empty());
}

#[test]
fn preflight_failure_stops_before_any_write() {
    let sandbox = TempDir::new().unwrap();
    fs::write(sandbox.path().join("blocked"), b"file").unwrap();
    let before = snapshot(sandbox.path());
    let blocked_data = sandbox.path().join("blocked/data");
    let out = run(
        sandbox.path(),
        &[
            "install",
            "--yes",
            "--skip-deps",
            "--data-dir",
            blocked_data.to_str().unwrap(),
        ],
    );
    assert_eq!(code_of(&out), 1);
    assert!(stderr_of(&out).contains("preflight"), "{}", stderr_of(&out));
    assert!(stderr_of(&out).contains("data_dir_writable"));
    assert_eq!(snapshot(sandbox.path()), before);
}

#[test]
fn mid_install_failure_rolls_back_every_session_change() {
    let sandbox = TempDir::new().unwrap();
    fs::create_dir_all(sandbox.path().join("etc")).unwrap();
    fs::write(sandbox.path().join("etc/systemd"), b"not a directory").unwrap();
    let before = snapshot(sandbox.path());
    let out = install(sandbox.path(), &[]);
    assert_eq!(code_of(&out), 1);
    assert!(
        stderr_of(&out).contains("Đã hoàn tác"),
        "{}",
        stderr_of(&out)
    );

    let after = snapshot(sandbox.path());
    let leftovers: Vec<&String> = after.difference(&before).collect();
    assert!(
        leftovers
            .iter()
            .all(|p| p.starts_with("var") && (p.as_str() == "var" || p.starts_with("var/log"))),
        "chỉ nhật ký cài đặt được giữ lại: {leftovers:?}"
    );
    let log_dir = sandbox.path().join("var/log/swatch");
    let log = fs::read_dir(&log_dir)
        .unwrap()
        .flatten()
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .collect::<String>();
    assert!(log.contains("[FAIL]"));
    assert!(log.contains("[rollback]"));
    assert!(!data_dir(sandbox.path()).exists());
    assert!(!sandbox.path().join("usr/local/bin/swatch").exists());
}

#[test]
fn skip_deps_and_simulated_package_install_are_recorded() {
    let sandbox = TempDir::new().unwrap();
    let data = data_dir(sandbox.path());
    let with_deps = lifecycle_command(sandbox.path())
        .env(
            "SWATCH_LIFECYCLE_SIM_MISSING_PACKAGES",
            "ca-certificates,tzdata",
        )
        .args([
            "install",
            "--yes",
            "--no-start",
            "--data-dir",
            data.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_ok(&with_deps);
    let manifest = load_manifest(sandbox.path());
    let packages: Vec<&str> = manifest
        .auto_installed_packages
        .iter()
        .map(|p| p.package.as_str())
        .collect();
    assert_eq!(packages, vec!["ca-certificates", "tzdata"]);
    let deps = fs::read_to_string(data.join("SYSTEM_DEPS.md")).unwrap();
    assert_eq!(deps.lines().filter(|l| l.starts_with("- ")).count(), 2);

    let skipped = TempDir::new().unwrap();
    let skipped_data = data_dir(skipped.path());
    let out = lifecycle_command(skipped.path())
        .env(
            "SWATCH_LIFECYCLE_SIM_MISSING_PACKAGES",
            "ca-certificates,tzdata",
        )
        .args([
            "install",
            "--yes",
            "--no-start",
            "--skip-deps",
            "--data-dir",
            skipped_data.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_ok(&out);
    assert!(
        load_manifest(skipped.path())
            .auto_installed_packages
            .is_empty()
    );
    assert!(!skipped_data.join("SYSTEM_DEPS.md").exists());
}

#[test]
fn custom_recordings_dir_becomes_default_volume() {
    let sandbox = TempDir::new().unwrap();
    let recordings = sandbox.path().join("srv/rec");
    assert_ok(&install(
        sandbox.path(),
        &["--recordings-dir", recordings.to_str().unwrap()],
    ));
    let manifest = load_manifest(sandbox.path());
    assert!(recordings.join(".swatch_volume_meta").is_file());
    assert!(!data_dir(sandbox.path()).join("recordings").exists());
    let default_volume = manifest
        .storage_volumes
        .iter()
        .find(|v| v.is_default)
        .unwrap();
    assert_eq!(
        fs::canonicalize(&default_volume.mount_path).unwrap(),
        fs::canonicalize(&recordings).unwrap()
    );
    let conn = open_db(sandbox.path());
    let mount: String = conn
        .query_row(
            "SELECT mount_path FROM storage_volumes WHERE is_default = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(Path::new(&mount), default_volume.mount_path);
}

#[test]
fn bootstrap_signature_is_verified_before_any_write() {
    let sandbox = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let digest = sha256_file_hex(Path::new(BIN)).unwrap();
    let sums = format!("{digest}  swatch-linux-x86_64\n");
    let sums_path = work.path().join("SHA256SUMS");
    let sig_path = work.path().join("SHA256SUMS.sig");
    fs::write(&sums_path, &sums).unwrap();
    fs::write(
        &sig_path,
        sign_ed25519_hex(SIGNING_SEED, sums.as_bytes()).unwrap(),
    )
    .unwrap();
    let pubkey = derive_public_key_hex(SIGNING_SEED).unwrap();
    let data = data_dir(sandbox.path());

    let verify = |sig: &Path, sums: &Path| {
        lifecycle_command(sandbox.path())
            .env("SWATCH_TEST_TRUSTED_PUBKEYS_HEX", &pubkey)
            .args([
                "install",
                "--verify-bootstrap",
                sums.to_str().unwrap(),
                sig.to_str().unwrap(),
                "--yes",
                "--dry-run",
                "--skip-deps",
                "--data-dir",
                data.to_str().unwrap(),
            ])
            .output()
            .unwrap()
    };
    assert_ok(&verify(&sig_path, &sums_path));

    let forged_sig = work.path().join("forged.sig");
    fs::write(&forged_sig, "00".repeat(64)).unwrap();
    let forged = verify(&forged_sig, &sums_path);
    assert_eq!(code_of(&forged), 1);
    assert!(stderr_of(&forged).contains("Chữ ký"));

    let other_sums = work.path().join("OTHER");
    fs::write(&other_sums, format!("{}  swatch\n", "ab".repeat(32))).unwrap();
    let other_sig = work.path().join("OTHER.sig");
    fs::write(
        &other_sig,
        sign_ed25519_hex(SIGNING_SEED, fs::read(&other_sums).unwrap().as_slice()).unwrap(),
    )
    .unwrap();
    let mismatch = verify(&other_sig, &other_sums);
    assert_eq!(code_of(&mismatch), 1);
    assert!(stderr_of(&mismatch).contains("SHA-256"));
    assert!(snapshot(sandbox.path()).is_empty());
}

#[tokio::test]
async fn admin_password_branches_follow_tty_detection() {
    let tty_dir = TempDir::new().unwrap();
    let tty = initialize_database(&DatabaseInitRequest {
        data_dir: tty_dir.path(),
        port: 8080,
        channel: "stable",
        recordings_dir: None,
        admin_mode: AdminInitMode::InteractiveTty,
    })
    .await
    .unwrap();
    let password = tty.admin_password.clone().expect("TTY phải sinh mật khẩu");
    assert_eq!(password.len(), 16);
    assert!(password.chars().all(|c| c.is_ascii_alphanumeric()));
    assert!(!tty.admin_locked);
    let conn = Connection::open(tty_dir.path().join("swatch.db")).unwrap();
    assert_eq!(admin_flags(&conn), (1, 0));
    let hash: String = conn
        .query_row(
            "SELECT password_hash FROM users WHERE username='admin'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(verify_password(&password, &hash).await);
    drop(conn);
    for entry in fs::read_dir(tty_dir.path()).unwrap().flatten() {
        if entry.path().is_file()
            && entry
                .path()
                .extension()
                .is_none_or(|e| e != "db" && e != "db-wal" && e != "db-shm")
        {
            let text = String::from_utf8_lossy(&fs::read(entry.path()).unwrap()).into_owned();
            assert!(
                !text.contains(&password),
                "mật khẩu không được lộ ở {}",
                entry.path().display()
            );
        }
    }

    let headless_dir = TempDir::new().unwrap();
    let headless = initialize_database(&DatabaseInitRequest {
        data_dir: headless_dir.path(),
        port: 8080,
        channel: "stable",
        recordings_dir: None,
        admin_mode: AdminInitMode::HeadlessLocked,
    })
    .await
    .unwrap();
    assert!(headless.admin_password.is_none());
    assert!(headless.admin_locked);
    let conn = Connection::open(headless_dir.path().join("swatch.db")).unwrap();
    assert_eq!(admin_flags(&conn), (0, 1));
}

async fn json_response(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), 256 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn post_json(uri: &str, token: Option<&str>, body: Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

fn get_json(uri: &str, token: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

async fn app_with_mode(
    dir: &Path,
    mode: AdminInitMode,
) -> (axum::Router, Option<String>, Arc<SqlitePool>) {
    let pool = Arc::new(SqlitePool::open(dir).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system_with_mode(&pool, &writer, dir, 8080, mode)
        .await
        .unwrap();
    let password = boot.initial_admin_password.clone();
    let state = AppState::from_bootstrap(
        dir.to_path_buf(),
        pool.clone(),
        writer,
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();
    (build_router(state), password, pool)
}

#[tokio::test]
async fn locked_admin_cannot_login_until_passwd_unlocks() {
    let dir = TempDir::new().unwrap();
    let (app, password, _pool) = app_with_mode(dir.path(), AdminInitMode::HeadlessLocked).await;
    assert!(password.is_none());
    let (status, body) = json_response(
        &app,
        post_json(
            "/api/v1/auth/login",
            None,
            json!({"username":"admin","password":"AnyGuess123"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body["message"].as_str().unwrap().contains("swatch passwd"));

    let fresh = run_reset_password_command(dir.path(), "admin", Some("UnlockedPass99".into()))
        .await
        .unwrap();
    assert_eq!(fresh, "UnlockedPass99");
    let (status, body) = json_response(
        &app,
        post_json(
            "/api/v1/auth/login",
            None,
            json!({"username":"admin","password":"UnlockedPass99"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["user"]["must_change_password"], false);
}

#[tokio::test]
async fn must_change_password_blocks_api_until_changed() {
    let dir = TempDir::new().unwrap();
    let (app, password, _pool) = app_with_mode(dir.path(), AdminInitMode::InteractiveTty).await;
    let password = password.unwrap();
    let (status, body) = json_response(
        &app,
        post_json(
            "/api/v1/auth/login",
            None,
            json!({"username":"admin","password":password}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["user"]["must_change_password"], true);
    let token = body["data"]["token"].as_str().unwrap().to_string();

    let (status, body) = json_response(&app, get_json("/api/v1/cameras", &token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "MUST_CHANGE_PASSWORD");
    let (status, _) = json_response(&app, get_json("/api/v1/storage/volumes", &token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = json_response(&app, get_json("/api/v1/auth/me", &token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["user"]["must_change_password"], true);

    let (status, body) = json_response(
        &app,
        post_json(
            "/api/v1/auth/change-password",
            Some(&token),
            json!({"current_password": password, "new_password": "BrandNewPass42"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["user"]["must_change_password"], false);
    let new_token = body["data"]["token"].as_str().unwrap().to_string();

    let (status, _) = json_response(&app, get_json("/api/v1/cameras", &new_token)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = json_response(&app, get_json("/api/v1/cameras", &token)).await;
    assert_eq!(status, StatusCode::OK);
    let (_, me) = json_response(&app, get_json("/api/v1/auth/me", &new_token)).await;
    assert_eq!(me["data"]["user"]["must_change_password"], false);
}

#[test]
fn repair_rebuilds_units_symlink_and_legacy_cleanup_idempotently() {
    let sandbox = TempDir::new().unwrap();
    assert_ok(&install(sandbox.path(), &[]));
    let manifest = load_manifest(sandbox.path());
    let data = data_dir(sandbox.path());
    let unit = manifest.paths.systemd_units[0].clone();
    let apply_path = manifest.paths.systemd_units[1].clone();
    fs::remove_file(&unit).unwrap();
    fs::write(&apply_path, "[Path]\n").unwrap();
    fs::remove_file(&manifest.paths.symlink_path).unwrap();
    let sudoers = manifest.paths.legacy_cleanup_paths[0].clone();
    fs::create_dir_all(sudoers.parent().unwrap()).unwrap();
    fs::write(&sudoers, "swatch ALL=(root) NOPASSWD: ALL\n").unwrap();

    let dry = run(
        sandbox.path(),
        &[
            "repair",
            "--dry-run",
            "--json",
            "--data-dir",
            data.to_str().unwrap(),
        ],
    );
    assert_ok(&dry);
    let plan = json_of(&dry);
    assert!(
        plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["status"] == "would_repair")
    );
    assert!(!unit.exists() && sudoers.exists());

    let fixed = run(
        sandbox.path(),
        &["repair", "--json", "--data-dir", data.to_str().unwrap()],
    );
    assert_ok(&fixed);
    assert!(unit.is_file() && apply_path.is_file());
    assert!(
        fs::read_to_string(&apply_path)
            .unwrap()
            .contains("PathExists=")
    );
    assert_eq!(
        fs::read_link(&manifest.paths.symlink_path).unwrap(),
        Path::new("swatch")
    );
    assert!(!sudoers.exists());

    let again = run(
        sandbox.path(),
        &["repair", "--json", "--data-dir", data.to_str().unwrap()],
    );
    assert_ok(&again);
    let report = json_of(&again);
    assert!(
        report["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["status"] != "repaired")
    );
    assert!(undeclared_files(sandbox.path(), &load_manifest(sandbox.path())).is_empty());
}

#[test]
fn repair_without_manifest_reports_clear_error() {
    let sandbox = TempDir::new().unwrap();
    let out = run(sandbox.path(), &["repair"]);
    assert_eq!(code_of(&out), 1);
    assert!(stderr_of(&out).contains("swatch install"));
}

#[test]
fn uninstall_without_yes_or_tty_exits_five_and_keeps_everything() {
    let sandbox = TempDir::new().unwrap();
    assert_ok(&install(sandbox.path(), &[]));
    let before = snapshot(sandbox.path());
    let out = run(sandbox.path(), &["uninstall"]);
    assert_eq!(code_of(&out), 5);
    assert!(stderr_of(&out).contains("--yes"));
    assert_eq!(snapshot(sandbox.path()), before);
}

#[test]
fn uninstall_yes_keeps_user_data_until_explicit_purge_all_leaves_zero_artifacts() {
    let sandbox = TempDir::new().unwrap();
    let ext_parent = sandbox.path().join("mnt/ext_hdd");
    fs::create_dir_all(&ext_parent).unwrap();
    let before = snapshot(sandbox.path());
    assert_ok(&install(sandbox.path(), &[]));
    let (ext_clip, int_clip, media) = seed_user_data(sandbox.path());
    let manifest = load_manifest(sandbox.path());
    assert_eq!(manifest.storage_volumes.len(), 2);
    assert!(undeclared_files(sandbox.path(), &manifest).is_empty());

    let kept = run(
        sandbox.path(),
        &[
            "uninstall",
            "--yes",
            "--json",
            "--data-dir",
            data_dir(sandbox.path()).to_str().unwrap(),
        ],
    );
    assert_ok(&kept);
    let outcome = json_of(&kept);
    assert_eq!(outcome["db_deleted"], false);
    assert!(!manifest.paths.binary_path.exists());
    assert!(!manifest.paths.symlink_path.exists());
    assert!(manifest.paths.systemd_units.iter().all(|u| !u.exists()));
    assert!(manifest.paths.lock_files.iter().all(|l| !l.exists()));
    for survivor in [&ext_clip, &int_clip, &media] {
        assert!(
            survivor.exists(),
            "{} phải được giữ nguyên",
            survivor.display()
        );
    }
    assert!(data_dir(sandbox.path()).join("swatch.db").exists());
    assert!(
        data_dir(sandbox.path())
            .join("install-manifest.json")
            .exists()
    );
    assert!(manifest.paths.log_dir.exists());
    assert!(
        outcome["kept_groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g == "video")
    );
    assert!(
        outcome["kept_groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g == "user")
    );

    let wiped = run(
        sandbox.path(),
        &[
            "uninstall",
            "--yes",
            "--purge-all",
            "--json",
            "--data-dir",
            data_dir(sandbox.path()).to_str().unwrap(),
        ],
    );
    assert_ok(&wiped);
    let outcome = json_of(&wiped);
    assert_eq!(outcome["videos_deleted"], true);
    assert!(outcome["removed_accounts"].as_array().unwrap().len() == 2);
    assert_eq!(snapshot(sandbox.path()), before, "phải còn 0 artifact");
}

#[test]
fn purge_flags_remove_only_their_own_group() {
    let sandbox = TempDir::new().unwrap();
    assert_ok(&install(sandbox.path(), &[]));
    let (ext_clip, int_clip, media) = seed_user_data(sandbox.path());
    let data = data_dir(sandbox.path());
    let data_arg = data.to_str().unwrap();
    let db_file = data.join("swatch.db");
    let log_file = load_manifest(sandbox.path()).install_logs[0].clone();

    assert_ok(&run(
        sandbox.path(),
        &["uninstall", "--yes", "--data-dir", data_arg],
    ));
    assert!(db_file.exists() && log_file.exists() && int_clip.exists());

    assert_ok(&run(
        sandbox.path(),
        &[
            "uninstall",
            "--yes",
            "--purge-media",
            "--data-dir",
            data_arg,
        ],
    ));
    assert!(!media.exists());
    assert!(db_file.exists() && log_file.exists() && int_clip.exists() && ext_clip.exists());

    assert_ok(&run(
        sandbox.path(),
        &["uninstall", "--yes", "--purge-logs", "--data-dir", data_arg],
    ));
    assert!(!log_file.exists());
    assert!(db_file.exists() && int_clip.exists() && ext_clip.exists());

    assert_ok(&run(
        sandbox.path(),
        &[
            "uninstall",
            "--yes",
            "--purge-videos",
            "--data-dir",
            data_arg,
        ],
    ));
    assert!(!int_clip.exists() && !ext_clip.exists());
    assert!(db_file.exists());

    let last = run(
        sandbox.path(),
        &[
            "uninstall",
            "--yes",
            "--purge-db",
            "--json",
            "--data-dir",
            data_arg,
        ],
    );
    assert_ok(&last);
    assert!(!db_file.exists());
    assert!(!data.exists());
    assert_eq!(
        json_of(&last)["removed_accounts"].as_array().unwrap().len(),
        2
    );
}

#[test]
fn absent_external_volume_is_skipped_without_touching_root() {
    let sandbox = TempDir::new().unwrap();
    assert_ok(&install(sandbox.path(), &[]));
    let (ext_clip, _, _) = seed_user_data(sandbox.path());
    let ext_vol = ext_clip
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let unplugged = sandbox.path().join("mnt/ext_hdd_unplugged");
    fs::rename(ext_vol.parent().unwrap(), &unplugged).unwrap();
    assert!(!ext_vol.exists());

    let out = run(
        sandbox.path(),
        &[
            "uninstall",
            "--yes",
            "--purge-all",
            "--json",
            "--data-dir",
            data_dir(sandbox.path()).to_str().unwrap(),
        ],
    );
    assert_ok(&out);
    let outcome = json_of(&out);
    assert!(
        outcome["skipped_volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(ext_vol.to_str().unwrap()))
    );
    assert!(!ext_vol.exists());
    assert!(unplugged.join("swatch/cam_2/2026-12-05/seg.mp4").exists());
    assert!(!data_dir(sandbox.path()).exists());
}

#[test]
fn undeclared_artifacts_are_detected_and_cleaned() {
    let sandbox = TempDir::new().unwrap();
    let before = snapshot(sandbox.path());
    assert_ok(&install(sandbox.path(), &[]));
    let manifest = load_manifest(sandbox.path());
    assert!(undeclared_files(sandbox.path(), &manifest).is_empty());

    let stray_bin = sandbox.path().join("usr/local/bin/swatch.new");
    let stray_unit = sandbox
        .path()
        .join("etc/systemd/system/swatch-extra.service");
    let stray_conf = sandbox
        .path()
        .join("etc/systemd/system/swatch.service.d/override.conf");
    fs::write(&stray_bin, "x").unwrap();
    fs::write(&stray_unit, "x").unwrap();
    fs::create_dir_all(stray_conf.parent().unwrap()).unwrap();
    fs::write(&stray_conf, "x").unwrap();

    let leaked = undeclared_files(sandbox.path(), &manifest);
    assert!(
        leaked.contains(&stray_bin) && leaked.contains(&stray_unit) && leaked.contains(&stray_conf)
    );

    let paths = UninstallPaths::from_manifest(manifest, true, true);
    let detected = detect_undeclared_artifacts(&paths);
    assert!(detected.contains(&stray_bin));
    assert!(detected.contains(&stray_unit));
    assert!(detected.contains(&stray_conf.parent().unwrap().to_path_buf()));

    let out = run(
        sandbox.path(),
        &[
            "uninstall",
            "--yes",
            "--purge-all",
            "--json",
            "--data-dir",
            data_dir(sandbox.path()).to_str().unwrap(),
        ],
    );
    assert_ok(&out);
    assert!(
        json_of(&out)["undeclared_removed"]
            .as_array()
            .unwrap()
            .len()
            >= 3
    );
    assert_eq!(snapshot(sandbox.path()), before);
}

#[test]
fn uninstall_dry_run_lists_plan_and_changes_nothing() {
    let sandbox = TempDir::new().unwrap();
    assert_ok(&install(sandbox.path(), &[]));
    let before = snapshot(sandbox.path());
    let out = run(
        sandbox.path(),
        &[
            "uninstall",
            "--dry-run",
            "--purge-all",
            "--data-dir",
            data_dir(sandbox.path()).to_str().unwrap(),
        ],
    );
    assert_ok(&out);
    assert!(stdout_of(&out).contains("[dry-run]"));
    assert!(stdout_of(&out).contains("XÓA"));
    assert_eq!(snapshot(sandbox.path()), before);
}

#[test]
fn interactive_prompts_cover_five_groups_default_no_and_show_stats() {
    let sandbox = TempDir::new().unwrap();
    assert_ok(&install(sandbox.path(), &[]));
    let (ext_clip, int_clip, media) = seed_user_data(sandbox.path());
    let manifest = load_manifest(sandbox.path());
    let paths = UninstallPaths::from_manifest(manifest.clone(), true, true);

    let mut prompter = ScriptedPrompter {
        questions: Vec::new(),
        answer_all: false,
    };
    let outcome = run_uninstall_with_prompter(
        &paths,
        PurgeSelection::default(),
        false,
        true,
        &mut prompter,
    )
    .unwrap();
    assert_eq!(prompter.questions.len(), 7, "{:#?}", prompter.questions);
    assert!(
        prompter.questions[1..]
            .iter()
            .all(|q| q.contains("tệp") || q.contains("swatch"))
    );
    assert!(
        prompter
            .questions
            .iter()
            .any(|q| q.contains("swatch config backup") && q.contains("tệp"))
    );
    assert!(
        prompter
            .questions
            .iter()
            .filter(|q| q.starts_with("Video SWatch"))
            .count()
            == 2
    );
    assert!(outcome.removed_accounts.is_empty());
    assert!(!manifest.paths.binary_path.exists());
    for survivor in [
        &ext_clip,
        &int_clip,
        &media,
        &data_dir(sandbox.path()).join("swatch.db"),
    ] {
        assert!(survivor.exists());
    }

    let mut yes_all = ScriptedPrompter {
        questions: Vec::new(),
        answer_all: true,
    };
    let purged =
        run_uninstall_with_prompter(&paths, PurgeSelection::default(), false, true, &mut yes_all)
            .unwrap();
    assert!(
        purged.videos_deleted && purged.media_deleted && purged.db_deleted && purged.logs_deleted
    );
    assert_eq!(purged.removed_accounts.len(), 2);
    for gone in [&ext_clip, &int_clip, &media] {
        assert!(!gone.exists());
    }
    assert!(!data_dir(sandbox.path()).exists());

    let mut declined = ScriptedPrompter {
        questions: Vec::new(),
        answer_all: false,
    };
    let cancelled = run_uninstall_with_prompter(
        &UninstallPaths::from_manifest(manifest, true, true),
        PurgeSelection::default(),
        false,
        false,
        &mut declined,
    );
    assert_eq!(cancelled.unwrap_err().code, 5);
    assert!(declined.questions.is_empty());
}

#[test]
fn install_skip_deps_prints_manual_hint_lock_avoids_stray_log_and_repair_syncs_volumes() {
    use swatch::cli::single_instance_guard::acquire_named_lock;

    let sandbox = TempDir::new().unwrap();
    let data = data_dir(sandbox.path());
    let skipped_out = lifecycle_command(sandbox.path())
        .env("SWATCH_LIFECYCLE_SIM_MISSING_PACKAGES", "tzdata")
        .args([
            "install",
            "--yes",
            "--no-start",
            "--skip-deps",
            "--json",
            "--data-dir",
            data.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_ok(&skipped_out);
    let report = json_of(&skipped_out);
    assert!(report["notes"].as_array().unwrap().iter().any(|n| {
        n.as_str()
            .is_some_and(|s| s.contains("tzdata") && s.contains("sudo"))
    }));

    let (ext_clip, _, _) = seed_user_data(sandbox.path());
    let ext_vol = ext_clip
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let repair_out = run(
        sandbox.path(),
        &["repair", "--json", "--data-dir", data.to_str().unwrap()],
    );
    assert_ok(&repair_out);
    let repair_json = json_of(&repair_out);
    assert!(repair_json["items"].as_array().unwrap().iter().any(|item| {
        item["item"]
            .as_str()
            .is_some_and(|s| s.contains(&ext_vol.display().to_string()))
    }));

    let log_dir = sandbox.path().join("var/log/swatch");
    let logs_before = fs::read_dir(&log_dir).unwrap().count();
    let lock_file = sandbox.path().join("var/lock/swatch-lifecycle.lock");
    let _guard = acquire_named_lock(&lock_file, "vòng đời thử nghiệm").unwrap();
    let busy = install(sandbox.path(), &[]);
    assert_eq!(code_of(&busy), 6);
    let logs_after = fs::read_dir(&log_dir).unwrap().count();
    assert_eq!(
        logs_after, logs_before,
        "cài đặt bị chặn bởi khóa vòng đời không được tạo tệp install-*.log thừa"
    );
}
