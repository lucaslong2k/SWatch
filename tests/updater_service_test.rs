use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::cli::cli_runner::{
    CliCommand, bind_listener_with_fallback, fallback_port_candidates, parse_cli_args_with_tty,
    parse_cli_invocation,
};
use swatch::config::app_config::{bootstrap_system, read_system_settings};
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::events::system_event::SystemEvent;
use swatch::modules::system::updater_service::{
    MANIFEST_SCHEMA_V2, PRE_UPDATE_DB_BACKUP, RELEASE_CHANNEL_STABLE, REQUIRED_ARCH_KEYS,
    SignedAsset, UPDATE_PENDING_MARKER, UpdateApplyOptions, UpdateManifestV2,
    apply_pending_update_with_options, apply_trigger_path, check_for_updates_with_options,
    classify_version_bump, complete_post_update_verification, compute_sha256_hex, current_arch_key,
    detect_runtime_environment_with, get_update_status, map_update_permission_error,
    release_binary_filename,
};
use swatch::utils::api_response::AppError;
use swatch::utils::crypto_helper::create_jwt;
use swatch::utils::ed25519_verifier::{
    ALLOW_TEST_KEYS_ENV, CanonicalManifestFields, TEST_TRUSTED_PUBKEYS_ENV,
    canonical_manifest_payload, canonical_release_payload, derive_public_key_hex, sign_ed25519_hex,
};
use swatch::utils::http_stream_download::MIN_DOWNLOAD_BYTES;
use swatch::utils::time_formatter::unix_now_ms;

const TEST_SEED_HEX: &str = "3333333333333333333333333333333333333333333333333333333333333333";
static TEST_KEY_INIT: Once = Once::new();

fn setup_test_pubkey() {
    TEST_KEY_INIT.call_once(|| {
        let pubkey = derive_public_key_hex(TEST_SEED_HEX).unwrap();
        unsafe {
            std::env::set_var(ALLOW_TEST_KEYS_ENV, "1");
            std::env::set_var(TEST_TRUSTED_PUBKEYS_ENV, pubkey);
        }
    });
}

fn make_fake_binary(version: &str) -> Vec<u8> {
    let mut bytes =
        format!("#!/bin/sh\necho '{{\"product_version\":\"{version}\"}}'\n#").into_bytes();
    bytes.resize((MIN_DOWNLOAD_BYTES as usize) + 32, b'X');
    bytes
}

fn make_signed_manifest(version: &str, base_url: &str, bin_bytes: &[u8]) -> UpdateManifestV2 {
    let sha = compute_sha256_hex(bin_bytes);
    let published_at_ms = unix_now_ms();
    let mut assets = BTreeMap::new();
    let mut rows = Vec::new();
    for arch in REQUIRED_ARCH_KEYS {
        let url = format!("{base_url}/{}", release_binary_filename(arch));
        let msg = canonical_release_payload(version, arch, &sha);
        let sig = sign_ed25519_hex(TEST_SEED_HEX, msg.as_bytes()).unwrap();
        let size = bin_bytes.len() as u64;
        rows.push((arch.to_string(), url.clone(), size, sha.clone()));
        assets.insert(
            arch.to_string(),
            SignedAsset {
                url,
                size_bytes: size,
                sha256: sha.clone(),
                sig_ed25519: sig,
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
    let manifest_sig_ed25519 =
        sign_ed25519_hex(TEST_SEED_HEX, manifest_payload.as_bytes()).unwrap();
    UpdateManifestV2 {
        manifest_schema: MANIFEST_SCHEMA_V2,
        version: version.to_string(),
        channel: RELEASE_CHANNEL_STABLE.to_string(),
        published_at_ms,
        published_at: None,
        min_compatible_schema_version: 3,
        has_db_migration: false,
        changelog_vi: "Va bao mat".to_string(),
        changelog_en: "Security patch".to_string(),
        assets,
        manifest_sig_ed25519,
    }
}

async fn setup_test_app() -> (TempDir, AppState, Router, String) {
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
    let admin_jwt = create_jwt(&state.jwt_secret, 1, "admin", "admin", 3600).unwrap();
    let app = build_router(state.clone());
    (dir, state, app, admin_jwt)
}

async fn spawn_signed_release_mock(
    version: &str,
    binary_bytes: Vec<u8>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");
    let manifest = make_signed_manifest(version, &base_url, &binary_bytes);
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    let asset_path = format!("/{}", release_binary_filename(current_arch_key()));

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let man = manifest_bytes.clone();
            let bin = binary_bytes.clone();
            let apath = asset_path.clone();
            tokio::spawn(async move {
                let mut req_buf = [0u8; 4096];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let path = req_str
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");

                let (status_line, ctype, body): (&str, &str, Vec<u8>) =
                    if path == "/latest-manifest.json" {
                        ("HTTP/1.1 200 OK", "application/json", man)
                    } else if path == apath {
                        ("HTTP/1.1 200 OK", "application/octet-stream", bin)
                    } else {
                        (
                            "HTTP/1.1 404 Not Found",
                            "text/plain",
                            b"not found".to_vec(),
                        )
                    };

                let hdr = format!(
                    "{status_line}\r\nContent-Type: {ctype}\r\nETag: \"v-test-etag\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    (port, handle)
}

#[test]
fn updater_classifies_patch_minor_major_and_environments_strictly() {
    let cur = env!("CARGO_PKG_VERSION");
    let mut parts = cur.split('.');
    let maj: u64 = parts.next().unwrap().parse().unwrap();
    let min: u64 = parts.next().unwrap().parse().unwrap();
    let pat: u64 = parts.next().unwrap().parse().unwrap();

    let next_patch = format!("{maj}.{min}.{}", pat + 1);
    let next_minor = format!("{maj}.{}.0", min + 1);
    let next_major = format!("{}.0.0", maj + 1);

    let c_patch = classify_version_bump(cur, &next_patch, false, false).unwrap();
    assert!(c_patch.is_newer);
    assert_eq!(c_patch.update_type, "patch");
    assert!(!c_patch.require_confirm);

    let c_minor = classify_version_bump(cur, &next_minor, false, false).unwrap();
    assert_eq!(c_minor.update_type, "minor");
    assert!(!c_minor.require_confirm);

    let c_major = classify_version_bump(cur, &next_major, false, false).unwrap();
    assert_eq!(c_major.update_type, "major");
    assert!(c_major.require_confirm);

    let c_same = classify_version_bump(cur, cur, false, false).unwrap();
    assert!(!c_same.is_newer);

    assert_eq!(detect_runtime_environment_with(Some("1"), false), "docker");
    assert_eq!(detect_runtime_environment_with(None, true), "docker");
}

#[tokio::test]
async fn updater_signed_auto_apply_notify_disabled_and_rbac_work() {
    setup_test_pubkey();

    let (dir, state, app, admin_jwt) = setup_test_app().await;
    let cur = env!("CARGO_PKG_VERSION");
    let mut parts = cur.split('.');
    let maj: u64 = parts.next().unwrap().parse().unwrap();
    let min: u64 = parts.next().unwrap().parse().unwrap();
    let pat: u64 = parts.next().unwrap().parse().unwrap();
    let next_patch = format!("{maj}.{min}.{}", pat + 1);
    let next_major = format!("{}.0.0", maj + 1);

    let good_payload = make_fake_binary(&next_patch);
    let (srv_port, ok_srv) = spawn_signed_release_mock(&next_patch, good_payload).await;
    let ok_url = format!("http://127.0.0.1:{srv_port}/latest-manifest.json");

    let applied = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(ok_url.clone()),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: None,
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(applied.status, "TriggeredRootApply");
    assert_eq!(applied.state, "applying");
    assert!(apply_trigger_path(dir.path()).exists());
    assert!(dir.path().join(PRE_UPDATE_DB_BACKUP).exists());

    std::fs::write(dir.path().join(UPDATE_PENDING_MARKER), "1\n").unwrap();
    complete_post_update_verification(dir.path(), None);
    assert!(!dir.path().join(UPDATE_PENDING_MARKER).exists());

    let mut rx = state.event_bus.subscribe();
    let maj_bin = make_fake_binary(&next_major);
    let (maj_port, maj_srv) = spawn_signed_release_mock(&next_major, maj_bin).await;
    let maj_status = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(format!(
                "http://127.0.0.1:{maj_port}/latest-manifest.json"
            )),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: None,
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(maj_status.status, "MajorAvailableManualOnly");
    assert_eq!(maj_status.state, "awaiting_confirmation");
    assert!(maj_status.require_confirm);
    let ev = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(ev, SystemEvent::UpdateStatusChanged { state, .. } if state == "awaiting_confirmation")
    );
    maj_srv.abort();

    let put_notify = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v1/system/update/settings")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "policy": "notify_only", "check_times": ["01:00", "13:00"] })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_notify.status(), StatusCode::OK);

    let _ = std::fs::remove_file(apply_trigger_path(dir.path()));
    let notify_status = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(ok_url.clone()),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: None,
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(notify_status.state, "awaiting_confirmation");
    assert_eq!(notify_status.policy, "notify_only");
    assert!(!apply_trigger_path(dir.path()).exists());

    let applied_manual = apply_pending_update_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some(ok_url),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: false,
            now_ms_override: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(applied_manual.status, "TriggeredRootApply");
    assert!(apply_trigger_path(dir.path()).exists());
    ok_srv.abort();

    let create_viewer_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/users")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "username": "viewer1",
                        "password": "Viewer!1234",
                        "role": "viewer"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(create_viewer_resp.status().is_success());
    let viewer_body: Value = serde_json::from_slice(
        &create_viewer_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    let viewer_id = viewer_body["data"]["id"].as_i64().unwrap();
    let viewer_jwt = create_jwt(&state.jwt_secret, viewer_id, "viewer1", "viewer", 3600).unwrap();
    for (method, uri, body) in [
        ("GET", "/api/v1/system/update/status", None),
        ("POST", "/api/v1/system/update/check", None),
        ("POST", "/api/v1/system/update/apply", None),
        (
            "PUT",
            "/api/v1/system/update/settings",
            Some(json!({ "policy": "disabled" }).to_string()),
        ),
    ] {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {viewer_jwt}"));
        let b = if let Some(s) = body {
            req = req.header("content-type", "application/json");
            Body::from(s)
        } else {
            Body::empty()
        };
        let resp = app.clone().oneshot(req.body(b).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    let admin_status = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/system/update/status")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(admin_status.status(), StatusCode::OK);
    let body_bytes = admin_status.into_body().collect().await.unwrap().to_bytes();
    let parsed: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(parsed["data"]["current_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(parsed["data"]["policy"], "notify_only");
    assert_eq!(
        parsed["data"]["check_times_local"],
        json!(["01:00", "13:00"])
    );

    let put_dis = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v1/system/update/settings")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({ "policy": "disabled" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_dis.status(), StatusCode::OK);
    let dis_res = check_for_updates_with_options(
        &state,
        UpdateApplyOptions {
            manifest_url_override: Some("http://127.0.0.1:1/unreachable.json".to_string()),
            target_bin_override: None,
            restart_process: false,
            respect_apply_gate: true,
            now_ms_override: None,
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(dis_res.policy, "disabled");
    assert_eq!(get_update_status(&state).unwrap().policy, "disabled");

    state.writer.shutdown().await;
}

#[test]
fn updater_cli_update_command_and_flags_parse_cleanly() {
    let c1 = parse_cli_invocation(&[
        "sw".into(),
        "update".into(),
        "--check".into(),
        "--data-dir".into(),
        "/tmp/sw-upd-test".into(),
    ])
    .unwrap();
    assert_eq!(c1.cmd, CliCommand::UpdateCheck);
    assert_eq!(c1.data_dir, PathBuf::from("/tmp/sw-upd-test"));

    let c2 = parse_cli_args_with_tty(&["swatch".into(), "update".into()], true).unwrap();
    assert_eq!(c2, CliCommand::UpdateStatus);

    let c2b =
        parse_cli_args_with_tty(&["swatch".into(), "update".into(), "check".into()], true).unwrap();
    assert_eq!(c2b, CliCommand::UpdateCheck);

    let c3 = parse_cli_args_with_tty(
        &[
            "swatch".into(),
            "update".into(),
            "apply".into(),
            "--no-restart".into(),
        ],
        false,
    )
    .unwrap();
    assert_eq!(c3, CliCommand::UpdateApply { no_restart: true });

    let c_sched = parse_cli_args_with_tty(
        &[
            "swatch".into(),
            "update".into(),
            "schedule".into(),
            "set".into(),
            "--times".into(),
            "00:00,12:00".into(),
            "--policy".into(),
            "auto_apply".into(),
        ],
        false,
    )
    .unwrap();
    assert_eq!(
        c_sched,
        CliCommand::UpdateScheduleSet {
            times: "00:00,12:00".to_string(),
            policy: Some("auto_apply".to_string()),
        }
    );

    let c_sign = parse_cli_invocation(&[
        "swatch".into(),
        "release-sign".into(),
        "--print-pubkey".into(),
        "--version".into(),
        "1.0.1".into(),
    ])
    .unwrap();
    assert!(matches!(c_sign.cmd, CliCommand::ReleaseSign { .. }));
}

#[tokio::test]
async fn port_conflict_fallback_hops_to_free_port_and_honors_strict_port() {
    let cands_8080 = fallback_port_candidates(8080);
    assert_eq!(cands_8080.first().copied(), Some(8081));
    assert_eq!(cands_8080.get(18).copied(), Some(8099));
    assert_eq!(cands_8080.get(19).copied(), Some(18080));
    assert_eq!(cands_8080.last().copied(), Some(18099));
    assert!(!fallback_port_candidates(8081).contains(&8081));

    let (_dir, state, _app, _jwt) = setup_test_app().await;

    let blocker = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let occupied_port = blocker.local_addr().unwrap().port();

    let strict_err = bind_listener_with_fallback("127.0.0.1", occupied_port, true, &state.writer)
        .await
        .unwrap_err();
    assert!(strict_err.to_string().contains(&occupied_port.to_string()));

    let (listener, actual_port, fell_back) =
        bind_listener_with_fallback("127.0.0.1", occupied_port, false, &state.writer)
            .await
            .unwrap();
    assert!(fell_back);
    assert_ne!(actual_port, occupied_port);
    assert!(fallback_port_candidates(occupied_port).contains(&actual_port));
    assert_eq!(listener.local_addr().unwrap().port(), actual_port);

    let persisted_port = state.pool.read(read_system_settings).unwrap().server_port as u16;
    assert_eq!(persisted_port, actual_port);

    drop(listener);
    drop(blocker);
    state.writer.shutdown().await;
}

#[test]
fn updater_permission_error_maps_to_403_forbidden() {
    use axum::response::IntoResponse;

    let err = map_update_permission_error(
        Path::new("/usr/local/bin/swatch"),
        "Permission denied (os error 13)",
    );
    assert!(matches!(err, AppError::Forbidden(_)));
    let msg = err.to_string();
    assert!(msg.contains("swatch-apply.service"));
    assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
}
