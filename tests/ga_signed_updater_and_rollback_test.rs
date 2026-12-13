use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use http_body_util::BodyExt;
use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::cli::cli_release_sign::run_release_sign_command;
use swatch::cli::cli_system_ops::run_status_command_ext;
use swatch::cli::cli_update_ops::{
    run_update_schedule_set_command, run_update_schedule_show_command, run_update_status_command,
};
use swatch::cli::install_manifest::InstallManifest;
use swatch::config::app_config::bootstrap_system;
use swatch::config::auto_config_backup::{
    AutoBackupReason, MAX_AUTO_BACKUPS, MIRROR_BACKUP_DIR_NAME, MIRROR_BACKUP_FILE_NAME,
    list_auto_config_backups, run_auto_config_backup,
};
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::schema_migrator::current_schema_version;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::modules::cameras::camera_service::stop_all_camera_workers;
use swatch::modules::ingest::media_hub::MediaHub;
use swatch::modules::ingest::media_packet::{StreamCodecInfo, VideoCodecType};
use swatch::modules::storage::storage_pool::DiskSpaceStats;
use swatch::modules::system::update_binary_swapper::{
    ApplyStagedConfig, ApplyStagedOutcome, RestartAction, apply_staged_update_with_hook,
    rollback_to_previous_with_hook,
};
use swatch::modules::system::updater_service::{
    ActiveTaskGuard, GATE_MAX_DEFER_MS, GATE_RETRY_INTERVAL_MS, MANIFEST_SCHEMA_V2,
    RELEASE_CHANNEL_STABLE, REQUIRED_ARCH_KEYS, SignedAsset, UpdateApplyOptions, UpdateManifestV2,
    UpdateScheduler, UpdaterMachineState, apply_trigger_path, check_for_updates_with_options,
    compute_retry_backoff_secs, compute_sha256_hex, current_arch_key, data_update_log_path,
    detect_local_timezone_label, get_update_status, has_sufficient_disk_space,
    parse_check_times_input, read_update_status_file, release_binary_filename,
    retry_staged_apply_gate, validate_and_verify_manifest,
};
use swatch::utils::ed25519_verifier::{
    ALLOW_TEST_KEYS_ENV, CanonicalManifestFields, TEST_TRUSTED_PUBKEYS_ENV,
    canonical_manifest_payload, canonical_release_payload, derive_public_key_hex, sign_ed25519_hex,
    verify_ed25519_any_trusted,
};
use swatch::utils::http_stream_download::MIN_DOWNLOAD_BYTES;
use swatch::utils::time_formatter::{unix_from_utc_components, unix_now_ms};

const TEST_PRIMARY_SEED_HEX: &str =
    "1111111111111111111111111111111111111111111111111111111111111111";
const TEST_BACKUP_SEED_HEX: &str =
    "2222222222222222222222222222222222222222222222222222222222222222";
const TEST_UNTRUSTED_SEED_HEX: &str =
    "9999999999999999999999999999999999999999999999999999999999999999";

static TEST_KEYS_INIT: Once = Once::new();
static TZ_GUARD: Mutex<()> = Mutex::new(());

fn install_trusted_test_pubkeys() {
    TEST_KEYS_INIT.call_once(|| {
        let primary_pub = derive_public_key_hex(TEST_PRIMARY_SEED_HEX).unwrap();
        let backup_pub = derive_public_key_hex(TEST_BACKUP_SEED_HEX).unwrap();
        unsafe {
            std::env::set_var(ALLOW_TEST_KEYS_ENV, "1");
            std::env::set_var(
                TEST_TRUSTED_PUBKEYS_ENV,
                format!("{primary_pub},{backup_pub}"),
            );
        }
    });
}

fn next_versions() -> (String, String, String) {
    let cur = env!("CARGO_PKG_VERSION");
    let mut parts = cur.split('.');
    let maj: u64 = parts.next().unwrap().parse().unwrap();
    let min: u64 = parts.next().unwrap().parse().unwrap();
    let pat: u64 = parts.next().unwrap().parse().unwrap();
    (
        format!("{maj}.{min}.{}", pat + 1),
        format!("{maj}.{}.0", min + 1),
        format!("{}.0.0", maj + 1),
    )
}

fn build_executable_payload(version: &str, pad_byte: u8) -> Vec<u8> {
    let script = format!("#!/bin/sh\necho '{{\"product_version\":\"{version}\"}}'\nexit 0\n#");
    let mut bytes = script.into_bytes();
    let target_len = (MIN_DOWNLOAD_BYTES as usize) + 64;
    if bytes.len() < target_len {
        bytes.resize(target_len, pad_byte);
    }
    bytes
}

fn build_signed_manifest(
    version: &str,
    base_url: &str,
    seed_hex: &str,
    payloads: &BTreeMap<String, Vec<u8>>,
) -> UpdateManifestV2 {
    let published_at_ms = unix_now_ms();
    let mut assets = BTreeMap::new();
    let mut rows: Vec<(String, String, u64, String)> = Vec::new();
    for arch in REQUIRED_ARCH_KEYS {
        let data = &payloads[arch];
        let sha = compute_sha256_hex(data);
        let url = format!("{base_url}/{}", release_binary_filename(arch));
        let release_msg = canonical_release_payload(version, arch, &sha);
        let sig_ed25519 = sign_ed25519_hex(seed_hex, release_msg.as_bytes()).unwrap();
        let size_bytes = data.len() as u64;
        rows.push((arch.to_string(), url.clone(), size_bytes, sha.clone()));
        assets.insert(
            arch.to_string(),
            SignedAsset {
                url,
                size_bytes,
                sha256: sha,
                sig_ed25519,
            },
        );
    }
    let borrowed: Vec<(&str, &str, u64, &str)> = rows
        .iter()
        .map(|(a, u, s, h)| (a.as_str(), u.as_str(), *s, h.as_str()))
        .collect();
    let manifest_payload = canonical_manifest_payload(&CanonicalManifestFields {
        version,
        published_at_ms,
        min_compatible_schema_version: 3,
        assets: &borrowed,
    });
    let manifest_sig_ed25519 = sign_ed25519_hex(seed_hex, manifest_payload.as_bytes()).unwrap();
    UpdateManifestV2 {
        manifest_schema: MANIFEST_SCHEMA_V2,
        version: version.to_string(),
        channel: RELEASE_CHANNEL_STABLE.to_string(),
        published_at_ms,
        published_at: None,
        min_compatible_schema_version: 3,
        has_db_migration: false,
        changelog_vi: "Bản vá ký số thử nghiệm".to_string(),
        changelog_en: "Signed test release".to_string(),
        assets,
        manifest_sig_ed25519,
    }
}

fn three_arch_payloads(version: &str) -> BTreeMap<String, Vec<u8>> {
    let mut map = BTreeMap::new();
    for (idx, arch) in REQUIRED_ARCH_KEYS.iter().enumerate() {
        map.insert(
            (*arch).to_string(),
            build_executable_payload(version, b'A' + idx as u8),
        );
    }
    map
}

#[derive(Clone)]
struct MockReleaseState {
    manifest_bytes: Arc<Mutex<Vec<u8>>>,
    binaries: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    manifest_status: Arc<Mutex<(StatusCode, Option<u64>)>>,
}

async fn serve_manifest(AxumState(st): AxumState<MockReleaseState>) -> Response {
    let (status, retry_after) = *st.manifest_status.lock().unwrap();
    if !status.is_success() {
        let mut resp = (status, "rate limited").into_response();
        if let Some(secs) = retry_after {
            resp.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from_str(&secs.to_string()).unwrap(),
            );
        }
        return resp;
    }
    let body = st.manifest_bytes.lock().unwrap().clone();
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

async fn serve_binary(
    AxumState(st): AxumState<MockReleaseState>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    let found = st.binaries.lock().unwrap().get(&name).cloned();
    match found {
        Some(bytes) => (StatusCode::OK, bytes).into_response(),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn spawn_release_server(
    manifest_bytes: Vec<u8>,
    binaries: BTreeMap<String, Vec<u8>>,
) -> (String, MockReleaseState, tokio::task::JoinHandle<()>) {
    let state = MockReleaseState {
        manifest_bytes: Arc::new(Mutex::new(manifest_bytes)),
        binaries: Arc::new(Mutex::new(binaries)),
        manifest_status: Arc::new(Mutex::new((StatusCode::OK, None))),
    };
    let app = Router::new()
        .route("/latest-manifest.json", get(serve_manifest))
        .route("/{name}", get(serve_binary))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{port}"), state, handle)
}

async fn setup_app_state() -> (TempDir, AppState) {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18080)
        .await
        .unwrap();
    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool,
        writer,
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();
    (dir, state)
}

#[derive(Clone)]
struct MockHealthState {
    healthy: Arc<Mutex<bool>>,
    version: Arc<Mutex<String>>,
}

async fn serve_mock_health(AxumState(st): AxumState<MockHealthState>) -> Response {
    let ok = *st.healthy.lock().unwrap();
    if !ok {
        return (StatusCode::SERVICE_UNAVAILABLE, "unhealthy").into_response();
    }
    let ver = st.version.lock().unwrap().clone();
    axum::Json(json!({
        "status": "ok",
        "version": ver,
        "uptime_secs": 3,
        "schema_version": 3
    }))
    .into_response()
}

async fn spawn_mock_health_server(
    initial_version: &str,
) -> (String, MockHealthState, tokio::task::JoinHandle<()>) {
    let st = MockHealthState {
        healthy: Arc::new(Mutex::new(true)),
        version: Arc::new(Mutex::new(initial_version.to_string())),
    };
    let app = Router::new()
        .route("/api/v1/health", get(serve_mock_health))
        .with_state(st.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{port}/api/v1/health"), st, handle)
}

#[test]
fn release_sign_generates_valid_sums_sig_and_manifest_for_both_primary_and_backup_keys() {
    install_trusted_test_pubkeys();

    let dir = TempDir::new().unwrap();
    let bins_dir = dir.path().join("bins");
    let out_dir = dir.path().join("out");
    fs::create_dir_all(&bins_dir).unwrap();
    let (next_patch, _, _) = next_versions();

    for arch in REQUIRED_ARCH_KEYS {
        let path = bins_dir.join(release_binary_filename(arch));
        fs::write(&path, build_executable_payload(&next_patch, b'Z')).unwrap();
    }

    let key_file = dir.path().join("release.key");
    fs::write(&key_file, TEST_PRIMARY_SEED_HEX).unwrap();

    let pub_out = run_release_sign_command(
        &[
            "--key-file".to_string(),
            key_file.display().to_string(),
            "--print-pubkey".to_string(),
        ],
        false,
    )
    .unwrap();
    assert_eq!(
        pub_out.trim(),
        derive_public_key_hex(TEST_PRIMARY_SEED_HEX).unwrap()
    );

    run_release_sign_command(
        &[
            "--key-file".to_string(),
            key_file.display().to_string(),
            "--version".to_string(),
            next_patch.clone(),
            "--base-url".to_string(),
            "https://releases.example.com/v1.0.1".to_string(),
            "--min-schema".to_string(),
            "3".to_string(),
            "--changelog-vi".to_string(),
            "Sua loi bao mat".to_string(),
            "--changelog-en".to_string(),
            "Security fix".to_string(),
            "--binaries-dir".to_string(),
            bins_dir.display().to_string(),
            "--output-dir".to_string(),
            out_dir.display().to_string(),
        ],
        true,
    )
    .unwrap();

    let sums = fs::read(out_dir.join("SHA256SUMS")).unwrap();
    let sums_sig = fs::read_to_string(out_dir.join("SHA256SUMS.sig")).unwrap();
    assert!(verify_ed25519_any_trusted(&sums, sums_sig.trim()));

    let manifest_raw = fs::read_to_string(out_dir.join("latest-manifest.json")).unwrap();
    let manifest: UpdateManifestV2 = serde_json::from_str(&manifest_raw).unwrap();
    assert_eq!(manifest.assets.len(), 3);
    validate_and_verify_manifest(&manifest, false).unwrap();

    let backup_key_file = dir.path().join("backup.key");
    fs::write(&backup_key_file, TEST_BACKUP_SEED_HEX).unwrap();
    let out_backup = dir.path().join("out-backup");
    run_release_sign_command(
        &[
            "--key-file".to_string(),
            backup_key_file.display().to_string(),
            "--version".to_string(),
            next_patch,
            "--base-url".to_string(),
            "https://releases.example.com/v1.0.1".to_string(),
            "--binaries-dir".to_string(),
            bins_dir.display().to_string(),
            "--output-dir".to_string(),
            out_backup.display().to_string(),
        ],
        false,
    )
    .unwrap();
    let backup_manifest: UpdateManifestV2 =
        serde_json::from_str(&fs::read_to_string(out_backup.join("latest-manifest.json")).unwrap())
            .unwrap();
    validate_and_verify_manifest(&backup_manifest, false).unwrap();
}

#[tokio::test]
async fn updater_rejects_bad_signature_and_sha256_blocks_major_and_honors_backoff_retry_after() {
    install_trusted_test_pubkeys();

    let (dir, state) = setup_app_state().await;
    let (next_patch, _, next_major) = next_versions();

    assert_eq!(compute_retry_backoff_secs(1, None), 60);
    assert_eq!(compute_retry_backoff_secs(2, None), 300);
    assert_eq!(compute_retry_backoff_secs(3, None), 900);
    assert_eq!(compute_retry_backoff_secs(4, None), 3600);
    assert_eq!(compute_retry_backoff_secs(6, None), 3600);
    assert_eq!(compute_retry_backoff_secs(1, Some(420)), 420);

    let tight_disk = DiskSpaceStats {
        total_bytes: 100 * 1024 * 1024,
        free_bytes: 20 * 1024 * 1024,
        used_bytes: 80 * 1024 * 1024,
        free_percent: 20.0,
    };
    assert!(has_sufficient_disk_space(&tight_disk, 8 * 1024 * 1024, 10.0, 0).is_err());

    let payloads = three_arch_payloads(&next_patch);
    let mut bin_map = BTreeMap::new();
    for (arch, bytes) in &payloads {
        bin_map.insert(release_binary_filename(arch), bytes.clone());
    }
    let (base_url, srv_state, srv_handle) = spawn_release_server(Vec::new(), bin_map).await;
    let manifest_url = format!("{base_url}/latest-manifest.json");

    let untrusted =
        build_signed_manifest(&next_patch, &base_url, TEST_UNTRUSTED_SEED_HEX, &payloads);
    *srv_state.manifest_bytes.lock().unwrap() = serde_json::to_vec(&untrusted).unwrap();
    let err = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(manifest_url.clone()),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: None,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("ed25519"));
    assert_eq!(
        read_update_status_file(dir.path()).unwrap().status,
        UpdaterMachineState::Rejected
    );
    assert!(!apply_trigger_path(dir.path()).exists());
    let log_text = fs::read_to_string(data_update_log_path(dir.path())).unwrap();
    assert!(log_text.contains("[SECURITY]"));

    let trusted = build_signed_manifest(&next_patch, &base_url, TEST_PRIMARY_SEED_HEX, &payloads);
    *srv_state.manifest_bytes.lock().unwrap() = serde_json::to_vec(&trusted).unwrap();
    let cur_file = release_binary_filename(current_arch_key());
    let mut corrupted = payloads[current_arch_key()].clone();
    let last_idx = corrupted.len() - 1;
    corrupted[last_idx] ^= 0xFF;
    srv_state
        .binaries
        .lock()
        .unwrap()
        .insert(cur_file, corrupted);

    let sha_err = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(manifest_url.clone()),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: None,
        },
        false,
    )
    .await
    .unwrap_err();
    assert!(sha_err.to_string().contains("SHA-256"));
    assert_eq!(
        read_update_status_file(dir.path()).unwrap().status,
        UpdaterMachineState::Rejected
    );
    assert!(!apply_trigger_path(dir.path()).exists());

    let major_payloads = three_arch_payloads(&next_major);
    let major_manifest = build_signed_manifest(
        &next_major,
        &base_url,
        TEST_PRIMARY_SEED_HEX,
        &major_payloads,
    );
    *srv_state.manifest_bytes.lock().unwrap() = serde_json::to_vec(&major_manifest).unwrap();
    let major_status = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(manifest_url.clone()),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: None,
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(major_status.status, "MajorAvailableManualOnly");
    assert!(major_status.require_confirm);
    assert!(!apply_trigger_path(dir.path()).exists());

    let t_retry = 1_750_000_000_000i64;
    *srv_state.manifest_status.lock().unwrap() = (StatusCode::TOO_MANY_REQUESTS, Some(180));
    let retry_status = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(manifest_url),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: Some(t_retry),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(retry_status.status, "Failed");
    assert_eq!(retry_status.next_check_at_ms, Some(t_retry + 180_000));

    srv_handle.abort();
    state.writer.shutdown().await;
}

#[tokio::test]
async fn apply_gate_defers_when_busy_and_bypasses_after_24h() {
    install_trusted_test_pubkeys();

    let (dir, state) = setup_app_state().await;
    let (next_patch, _, _) = next_versions();
    let payloads = three_arch_payloads(&next_patch);
    let mut bin_map = BTreeMap::new();
    for (arch, bytes) in &payloads {
        bin_map.insert(release_binary_filename(arch), bytes.clone());
    }
    let (base_url, srv_state, srv_handle) = spawn_release_server(Vec::new(), bin_map).await;
    let manifest = build_signed_manifest(&next_patch, &base_url, TEST_PRIMARY_SEED_HEX, &payloads);
    *srv_state.manifest_bytes.lock().unwrap() = serde_json::to_vec(&manifest).unwrap();

    let busy_guard = ActiveTaskGuard::acquire(state.active_export_or_upload_tasks.clone());
    let t0 = 1_760_000_000_000i64;

    let deferred1 = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(format!("{base_url}/latest-manifest.json")),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: Some(t0),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(deferred1.status, "StagedPendingGate");
    assert_eq!(deferred1.deferred_count, 1);
    assert_eq!(deferred1.first_deferred_at_ms, Some(t0));
    assert_eq!(
        deferred1.next_check_at_ms,
        Some(t0 + GATE_RETRY_INTERVAL_MS)
    );
    assert!(!apply_trigger_path(dir.path()).exists());

    let deferred2 = retry_staged_apply_gate(&state, t0 + GATE_RETRY_INTERVAL_MS)
        .await
        .unwrap();
    assert_eq!(deferred2.status, "StagedPendingGate");
    assert_eq!(deferred2.deferred_count, 2);
    assert!(!apply_trigger_path(dir.path()).exists());

    let bypassed = retry_staged_apply_gate(&state, t0 + GATE_MAX_DEFER_MS + 60_000)
        .await
        .unwrap();
    assert_eq!(bypassed.status, "TriggeredRootApply");
    assert!(apply_trigger_path(dir.path()).exists());
    let log_text = fs::read_to_string(data_update_log_path(dir.path())).unwrap();
    assert!(log_text.contains("24 giờ"));

    drop(busy_guard);
    srv_handle.abort();
    state.writer.shutdown().await;
}

#[tokio::test]
async fn apply_staged_succeeds_rolls_back_on_health_failure_within_60s_and_supports_manual_rollback()
 {
    install_trusted_test_pubkeys();

    let (dir, state) = setup_app_state().await;
    let cur_ver = env!("CARGO_PKG_VERSION").to_string();
    let (next_patch, next_minor, _) = next_versions();

    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let target_bin = bin_dir.join("swatch");
    let prev_bin = bin_dir.join("swatch.prev");
    let orig_bytes = build_executable_payload(&cur_ver, b'0');
    fs::write(&target_bin, &orig_bytes).unwrap();
    fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let mut manifest = InstallManifest::new(&cur_ver, 18080, dir.path());
    manifest.paths.binary_path = target_bin.clone();
    manifest.paths.prev_binary_path = prev_bin.clone();
    manifest.save_atomic().unwrap();

    let payloads = three_arch_payloads(&next_patch);
    let mut bin_map = BTreeMap::new();
    for (arch, bytes) in &payloads {
        bin_map.insert(release_binary_filename(arch), bytes.clone());
    }
    let (rel_url, srv_state, rel_srv) = spawn_release_server(Vec::new(), bin_map).await;
    let rel_manifest =
        build_signed_manifest(&next_patch, &rel_url, TEST_PRIMARY_SEED_HEX, &payloads);
    *srv_state.manifest_bytes.lock().unwrap() = serde_json::to_vec(&rel_manifest).unwrap();

    let staged_status = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(format!("{rel_url}/latest-manifest.json")),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: None,
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(staged_status.status, "TriggeredRootApply");
    assert!(apply_trigger_path(dir.path()).exists());

    let (health_url, health_state, health_srv) = spawn_mock_health_server(&cur_ver).await;
    let cfg = ApplyStagedConfig {
        data_dir: dir.path().to_path_buf(),
        target_binary: target_bin.clone(),
        prev_binary: prev_bin.clone(),
        health_url: health_url.clone(),
        post_verify_timeout: Duration::from_secs(2),
        total_budget: Duration::from_secs(10),
        poll_interval: Duration::from_millis(50),
        sandbox_mode: true,
    };

    let hs_apply = health_state.clone();
    let patch_ver_c = next_patch.clone();
    let ok_outcome = apply_staged_update_with_hook(&cfg, move |action, _bin| {
        let hs = hs_apply.clone();
        let ver = patch_ver_c.clone();
        async move {
            if action == RestartAction::Apply {
                *hs.version.lock().unwrap() = ver;
                *hs.healthy.lock().unwrap() = true;
            }
            Ok(())
        }
    })
    .await
    .unwrap();
    assert!(matches!(ok_outcome, ApplyStagedOutcome::Succeeded { .. }));
    assert!(!apply_trigger_path(dir.path()).exists());
    assert_eq!(fs::read(&target_bin).unwrap(), payloads[current_arch_key()]);
    assert_eq!(fs::read(&prev_bin).unwrap(), orig_bytes);
    assert_eq!(
        read_update_status_file(dir.path()).unwrap().status,
        UpdaterMachineState::Succeeded
    );

    let minor_payloads = three_arch_payloads(&next_minor);
    for (arch, bytes) in &minor_payloads {
        srv_state
            .binaries
            .lock()
            .unwrap()
            .insert(release_binary_filename(arch), bytes.clone());
    }
    let minor_manifest =
        build_signed_manifest(&next_minor, &rel_url, TEST_BACKUP_SEED_HEX, &minor_payloads);
    *srv_state.manifest_bytes.lock().unwrap() = serde_json::to_vec(&minor_manifest).unwrap();
    let _ = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(format!("{rel_url}/latest-manifest.json")),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: None,
        },
        false,
    )
    .await
    .unwrap();

    let hs_fail = health_state.clone();
    let prev_ver_for_rb = next_patch.clone();
    let rb_started = Instant::now();
    let rb_outcome = apply_staged_update_with_hook(&cfg, move |action, _bin| {
        let hs = hs_fail.clone();
        let old_ver = prev_ver_for_rb.clone();
        async move {
            match action {
                RestartAction::Apply => {
                    *hs.healthy.lock().unwrap() = false;
                }
                RestartAction::Rollback | RestartAction::ManualRollback => {
                    *hs.version.lock().unwrap() = old_ver;
                    *hs.healthy.lock().unwrap() = true;
                }
            }
            Ok(())
        }
    })
    .await
    .unwrap();
    assert!(rb_started.elapsed() <= Duration::from_secs(60));
    match rb_outcome {
        ApplyStagedOutcome::RolledBack {
            recovered,
            elapsed_ms,
            ..
        } => {
            assert!(recovered);
            assert!(elapsed_ms <= 60_000);
        }
        other => panic!("expected RolledBack, got {other:?}"),
    }
    assert_eq!(fs::read(&target_bin).unwrap(), payloads[current_arch_key()]);
    let rb_status = get_update_status(&state).unwrap();
    assert_eq!(rb_status.status, "RolledBack");
    assert!(rb_status.last_error.is_some());

    fs::write(&prev_bin, &orig_bytes).unwrap();
    fs::set_permissions(&prev_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let hs_manual = health_state.clone();
    let cur_ver_c = cur_ver.clone();
    let manual_rb = rollback_to_previous_with_hook(&cfg, move |_action, _bin| {
        let hs = hs_manual.clone();
        let old = cur_ver_c.clone();
        async move {
            *hs.version.lock().unwrap() = old;
            *hs.healthy.lock().unwrap() = true;
            Ok(())
        }
    })
    .await
    .unwrap();
    assert_eq!(manual_rb.restored_version, cur_ver);
    assert!(manual_rb.healthy);
    assert_eq!(fs::read(&target_bin).unwrap(), orig_bytes);

    let ro_pool = SqlitePool::open_readonly(dir.path()).unwrap();
    let schema_ver = ro_pool.read(current_schema_version).unwrap();
    assert!(schema_ver >= 3);

    health_srv.abort();
    rel_srv.abort();
    state.writer.shutdown().await;
}

#[test]
fn scheduler_localtime_r_dst_tz_dedup_and_validation() {
    let _guard = TZ_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let prev_tz = std::env::var("TZ").ok();

    assert!(parse_check_times_input("00:00,12:00").is_ok());
    assert!(parse_check_times_input("01:30,06:00,12:00,23:59").is_ok());
    assert!(parse_check_times_input("00:00,06:00,12:00,18:00,23:00").is_err());
    assert!(parse_check_times_input("").is_err());
    assert!(parse_check_times_input("24:00").is_err());
    assert!(parse_check_times_input("12:60").is_err());
    assert!(parse_check_times_input("00:00,00:00").is_err());
    assert!(parse_check_times_input("9:00").is_err());

    unsafe {
        std::env::set_var("TZ", "Asia/Ho_Chi_Minh");
    }
    let label = detect_local_timezone_label();
    assert!(label.contains("Asia/Ho_Chi_Minh"));
    assert!(label.contains("+07:00"));

    let times = vec!["00:00".to_string(), "12:00".to_string()];
    let sched = UpdateScheduler::with_jitter(120);
    let slot_noon_utc_secs = unix_from_utc_components(2026, 6, 15, 5, 0, 0);
    let slot_noon_ms = slot_noon_utc_secs * 1_000;
    let last_checked_before = (slot_noon_utc_secs - 3_600) * 1_000;

    assert!(!sched.is_check_due(slot_noon_ms + 60_000, last_checked_before, &times));
    assert!(sched.is_check_due(slot_noon_ms + 120_000, last_checked_before, &times));
    assert!(!sched.is_check_due(slot_noon_ms + 180_000, slot_noon_ms + 125_000, &times));

    let next_ms = sched
        .next_check_at_ms(slot_noon_ms + 180_000, slot_noon_ms + 125_000, &times)
        .unwrap();
    let expected_midnight_utc = unix_from_utc_components(2026, 6, 15, 17, 0, 0) * 1_000 + 120_000;
    assert_eq!(next_ms, expected_midnight_utc);

    match prev_tz {
        Some(v) => unsafe { std::env::set_var("TZ", v) },
        None => unsafe { std::env::remove_var("TZ") },
    }
}

#[tokio::test]
async fn auto_config_backup_rotates_7_files_0600_mirrors_volumes_and_skips_unchanged_daily() {
    let (dir, state) = setup_app_state().await;
    let extra_vol = TempDir::new().unwrap();
    let extra_path = extra_vol.path().to_string_lossy().to_string();
    let now_ms = unix_now_ms();

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO storage_volumes(uuid, name, mount_path, max_quota_bytes, \
                 reserved_free_bytes, min_free_percent, retention_continuous_days, \
                 retention_event_days, status, is_default, created_at) \
                 VALUES('vol-extra-1', 'USB Backup', ?1, 0, 0, 10.0, 30, 60, 'online', 0, ?2)",
                params![extra_path, now_ms],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let first = run_auto_config_backup(&state, AutoBackupReason::DailyIfChanged)
        .await
        .unwrap();
    assert!(first.created);
    let first_path = first.backup_path.unwrap();
    let mode = fs::metadata(&first_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let mirror = extra_vol
        .path()
        .join(MIRROR_BACKUP_DIR_NAME)
        .join(MIRROR_BACKUP_FILE_NAME);
    assert!(mirror.is_file());
    assert_eq!(
        fs::metadata(&mirror).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let unchanged = run_auto_config_backup(&state, AutoBackupReason::DailyIfChanged)
        .await
        .unwrap();
    assert!(!unchanged.created);

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO settings(key, value, value_type, updated_at) VALUES('prerecord_secs', '12', 'int', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![now_ms + 1],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let changed = run_auto_config_backup(&state, AutoBackupReason::DailyIfChanged)
        .await
        .unwrap();
    assert!(changed.created);

    for _ in 0..9 {
        let res = run_auto_config_backup(&state, AutoBackupReason::PreUpdate)
            .await
            .unwrap();
        assert!(res.created);
    }

    let kept = list_auto_config_backups(dir.path());
    assert_eq!(kept.len(), MAX_AUTO_BACKUPS);
    for path in &kept {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    state.writer.shutdown().await;
}

#[tokio::test]
async fn parallel_camera_shutdown_health_endpoint_and_cli_schedule_work() {
    let (dir, state) = setup_app_state().await;

    let app = build_router(state.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let health_json: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(health_json["status"], "ok");
    assert_eq!(health_json["version"], env!("CARGO_PKG_VERSION"));
    assert!(health_json["schema_version"].as_i64().unwrap() >= 3);

    let codec = StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 1920,
        height: 1080,
        fps: 15,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: Vec::new(),
        audio_codec: None,
        audio_sample_rate: 0,
        audio_channels: 0,
        audio_sample_entry: None,
    };
    for cid in 1..=4i64 {
        let (hub, _tx) = MediaHub::start_synthetic(cid, codec.clone(), Vec::new());
        state.media_hubs.lock().await.insert(cid, hub);
    }
    for cid in 1..=2i64 {
        let (sub_hub, _tx) = MediaHub::start_synthetic(cid, codec.clone(), Vec::new());
        state.sub_media_hubs.lock().await.insert(cid, sub_hub);
        let ev_handle = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        state
            .onvif_event_workers
            .lock()
            .await
            .insert(cid, ev_handle);
    }

    let stop_started = Instant::now();
    let stopped_count = stop_all_camera_workers(&state).await;
    assert_eq!(stopped_count, 4);
    assert!(stop_started.elapsed() < Duration::from_secs(2));
    assert!(state.media_hubs.lock().await.is_empty());
    assert!(state.sub_media_hubs.lock().await.is_empty());
    assert!(state.onvif_event_workers.lock().await.is_empty());

    state.writer.shutdown().await;

    let set_json_raw =
        run_update_schedule_set_command(dir.path(), "01:30,13:45", Some("notify_only"), true)
            .await
            .unwrap();
    let set_json: Value = serde_json::from_str(&set_json_raw).unwrap();
    assert_eq!(set_json["policy"], "notify_only");
    assert_eq!(set_json["check_times_local"], json!(["01:30", "13:45"]));

    let show_json_raw = run_update_schedule_show_command(dir.path(), true).unwrap();
    let show_json: Value = serde_json::from_str(&show_json_raw).unwrap();
    assert_eq!(show_json["policy"], "notify_only");
    assert_eq!(show_json["check_times_local"], json!(["01:30", "13:45"]));
    assert!(
        show_json["local_timezone"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    let upd_status_raw = run_update_status_command(dir.path(), true).unwrap();
    let upd_status: Value = serde_json::from_str(&upd_status_raw).unwrap();
    assert_eq!(upd_status["status"], "Idle");
    assert_eq!(upd_status["check_times_local"], json!(["01:30", "13:45"]));

    let sys_status_raw = run_status_command_ext(dir.path(), true).unwrap();
    let sys_status: Value = serde_json::from_str(&sys_status_raw).unwrap();
    assert_eq!(sys_status["updater"]["status"], "Idle");
    assert_eq!(
        sys_status["updater"]["check_times_local"],
        json!(["01:30", "13:45"])
    );
    assert!(
        sys_status["updater"]["local_timezone"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
}

#[test]
fn release_packaging_public_root_docs_ci_and_three_arch_signed_bundle() {
    install_trusted_test_pubkeys();
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    for doc in ["README.md", "LICENSE", "SECURITY.md", "CHANGELOG.md"] {
        let path = root.join(doc);
        let content = fs::read_to_string(&path).unwrap_or_else(|e| panic!("missing {doc}: {e}"));
        assert!(
            !content.trim().is_empty(),
            "public root documentation file must be non-empty: {doc}"
        );
    }

    let security = fs::read_to_string(root.join("SECURITY.md")).unwrap();
    let security_low = security.to_ascii_lowercase();
    assert!(
        !security_low.contains("beta"),
        "SECURITY.md must not reference beta"
    );
    assert!(
        !security.contains("< 1.0.0"),
        "SECURITY.md must not reference < 1.0.0"
    );

    let readme = fs::read_to_string(root.join("README.md")).unwrap();
    assert!(!readme.contains("ratatui"));
    assert!(!readme.contains("swatch-windows-x86_64.exe"));
    assert!(readme.contains("1.0.2"));

    let changelog = fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
    assert!(changelog.contains("## [1.0.2]"));

    let workflow = fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
    assert!(!workflow.contains("build-windows"));
    assert!(!workflow.contains("windows-latest"));
    assert!(workflow.contains("x86_64-unknown-linux-gnu.2.31"));
    assert!(workflow.contains("aarch64-unknown-linux-gnu.2.31"));
    assert!(workflow.contains("armv7-unknown-linux-gnueabihf.2.31"));
    assert!(workflow.contains("release-sign"));
    assert!(workflow.contains("SWATCH_RELEASE_SIGNING_KEY_HEX"));

    assert_eq!(env!("CARGO_PKG_VERSION"), "1.0.2");
    let pkg_json: Value =
        serde_json::from_str(&fs::read_to_string(root.join("web/package.json")).unwrap()).unwrap();
    assert_eq!(pkg_json["version"], "1.0.2");

    let bundle = TempDir::new().unwrap();
    for arch in REQUIRED_ARCH_KEYS {
        let mut bytes = vec![0x7fu8, b'E', b'L', b'F'];
        bytes.resize(MIN_DOWNLOAD_BYTES as usize + 512, arch.as_bytes()[6]);
        fs::write(bundle.path().join(release_binary_filename(arch)), bytes).unwrap();
    }

    let key_file = bundle.path().join("primary.key");
    fs::write(&key_file, TEST_PRIMARY_SEED_HEX).unwrap();
    let args = vec![
        "--key-file".to_string(),
        key_file.to_string_lossy().to_string(),
        "--binaries-dir".to_string(),
        bundle.path().to_string_lossy().to_string(),
        "--version".to_string(),
        "1.0.2".to_string(),
        "--base-url".to_string(),
        "https://github.com/lucaslong24/SWatch/releases/download/v1.0.2".to_string(),
        "--changelog-vi".to_string(),
        "SWatch 1.0.2".to_string(),
        "--changelog-en".to_string(),
        "SWatch 1.0.2".to_string(),
        "--output-dir".to_string(),
        bundle.path().to_string_lossy().to_string(),
    ];
    let out_raw = run_release_sign_command(&args, true).unwrap();
    let out_json: Value = serde_json::from_str(&out_raw).unwrap();
    assert_eq!(out_json["version"], "1.0.2");
    assert_eq!(out_json["assets_count"], 3);

    for expected in [
        "swatch-linux-x86_64",
        "swatch-linux-aarch64",
        "swatch-linux-armv7",
        "SHA256SUMS",
        "SHA256SUMS.sig",
        "latest-manifest.json",
    ] {
        let p = bundle.path().join(expected);
        assert!(p.is_file(), "missing release bundle file: {expected}");
        assert!(fs::metadata(&p).unwrap().len() > 0);
    }

    let sums_bytes = fs::read(bundle.path().join("SHA256SUMS")).unwrap();
    let sums_sig = fs::read_to_string(bundle.path().join("SHA256SUMS.sig")).unwrap();
    assert!(verify_ed25519_any_trusted(&sums_bytes, sums_sig.trim()));

    let install_sh = fs::read_to_string(root.join("deploy/install.sh")).unwrap();
    assert!(!install_sh.contains("-inform DER"));
    assert!(install_sh.contains("openssl pkeyutl -verify -pubin -keyform DER"));
    if std::process::Command::new("openssl")
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let pub_hex = derive_public_key_hex(TEST_PRIMARY_SEED_HEX).unwrap();
        let pub_der = hex::decode(format!("302a300506032b6570032100{pub_hex}")).unwrap();
        let sig_raw = hex::decode(sums_sig.trim()).unwrap();
        let pub_path = bundle.path().join("pub.der");
        let sig_bin_path = bundle.path().join("sig.bin");
        fs::write(&pub_path, pub_der).unwrap();
        fs::write(&sig_bin_path, sig_raw).unwrap();
        let verify_out = std::process::Command::new("openssl")
            .args([
                "pkeyutl",
                "-verify",
                "-pubin",
                "-keyform",
                "DER",
                "-inkey",
                pub_path.to_str().unwrap(),
                "-rawin",
                "-in",
                bundle.path().join("SHA256SUMS").to_str().unwrap(),
                "-sigfile",
                sig_bin_path.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            verify_out.status.success(),
            "openssl pkeyutl failed: {}",
            String::from_utf8_lossy(&verify_out.stderr)
        );
    }

    let manifest: UpdateManifestV2 = serde_json::from_str(
        &fs::read_to_string(bundle.path().join("latest-manifest.json")).unwrap(),
    )
    .unwrap();
    validate_and_verify_manifest(&manifest, false).unwrap();
    assert_eq!(manifest.assets.len(), 3);
}

#[tokio::test]
async fn updater_rehydrates_staged_pending_gate_across_restart_and_applies_when_gate_clears() {
    install_trusted_test_pubkeys();

    let (dir, state) = setup_app_state().await;
    let (next_patch, _, _) = next_versions();
    let payloads = three_arch_payloads(&next_patch);
    let mut bin_map = BTreeMap::new();
    for (arch, bytes) in &payloads {
        bin_map.insert(release_binary_filename(arch), bytes.clone());
    }
    let (base_url, srv_state, srv_handle) = spawn_release_server(Vec::new(), bin_map).await;
    let manifest = build_signed_manifest(&next_patch, &base_url, TEST_PRIMARY_SEED_HEX, &payloads);
    *srv_state.manifest_bytes.lock().unwrap() = serde_json::to_vec(&manifest).unwrap();

    let busy_guard = ActiveTaskGuard::acquire(state.active_export_or_upload_tasks.clone());
    let t0 = 1_770_000_000_000i64;
    let deferred = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(format!("{base_url}/latest-manifest.json")),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: Some(t0),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(deferred.status, "StagedPendingGate");
    assert_eq!(deferred.deferred_count, 1);
    assert!(!apply_trigger_path(dir.path()).exists());

    drop(busy_guard);
    state.writer.shutdown().await;
    let _ = state.pool.checkpoint_truncate();

    let pool2 = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer2 = DbBatchWriter::start(pool2.open_writer_conn().unwrap());
    let boot2 = bootstrap_system(&pool2, &writer2, dir.path(), 18080)
        .await
        .unwrap();
    let restarted_state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool2,
        writer2,
        boot2,
        HardwareProfile::detect(),
    )
    .unwrap();

    let reloaded =
        swatch::modules::system::updater_service::get_update_status(&restarted_state).unwrap();
    assert_eq!(reloaded.status, "StagedPendingGate");
    assert_eq!(reloaded.deferred_count, 1);
    assert_eq!(
        reloaded.latest_version.as_deref(),
        Some(next_patch.as_str())
    );

    let applied = retry_staged_apply_gate(&restarted_state, t0 + GATE_RETRY_INTERVAL_MS)
        .await
        .unwrap();
    assert_eq!(applied.status, "TriggeredRootApply");
    assert!(apply_trigger_path(dir.path()).exists());

    srv_handle.abort();
    restarted_state.writer.shutdown().await;
}
