use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use rusqlite::params;
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::cli::cli_runner::{run_info_command, run_reset_password_command};
use swatch::config::app_config::bootstrap_system;
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::middlewares::rate_limiter::RateLimiter;
use swatch::middlewares::trusted_proxy_extractor::{parse_trusted_proxies, resolve_client_context};
use swatch::utils::crypto_helper::{
    decrypt_secret, encrypt_secret, hash_password, verify_password,
};

#[tokio::test]
async fn crypto_and_trusted_proxy_rate_limiter_work() {
    let key = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    let enc = encrypt_secret(key, "camera-secret-pass").unwrap();
    assert_ne!(enc, "camera-secret-pass");
    assert_eq!(decrypt_secret(key, &enc).unwrap(), "camera-secret-pass");

    let hash = hash_password("MyStrongPass!123").await.unwrap();
    assert!(verify_password("MyStrongPass!123", &hash).await);
    assert!(!verify_password("WrongPass", &hash).await);

    let proxies = parse_trusted_proxies(&["127.0.0.1/32".into(), "100.64.0.0/10".into()]);
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-forwarded-for",
        "203.0.113.42, 100.64.1.5".parse().unwrap(),
    );
    headers.insert("x-forwarded-proto", "https".parse().unwrap());

    // Trusted proxy resolves real client IP
    let ctx_trusted = resolve_client_context(IpAddr::V4(Ipv4Addr::LOCALHOST), &headers, &proxies);
    assert_eq!(ctx_trusted.client_ip, "203.0.113.42");
    assert_eq!(ctx_trusted.proto, "https");

    // Untrusted peer cannot spoof X-Forwarded-For
    let ctx_untrusted = resolve_client_context(
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)),
        &headers,
        &proxies,
    );
    assert_eq!(ctx_untrusted.client_ip, "198.51.100.9");
    assert_eq!(ctx_untrusted.proto, "http");

    // Rate limiter locks real IP after 5 failures
    let rl = RateLimiter::new();
    for _ in 0..4 {
        assert!(!rl.record_failure("203.0.113.42"));
    }
    assert!(rl.record_failure("203.0.113.42"));
    assert!(rl.check_allowed("203.0.113.42").is_err());
}

#[tokio::test]
async fn per_camera_rbac_api_key_and_cli_rescue_work() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let admin_pwd = boot.initial_admin_password.clone().unwrap();

    let state = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool.clone(),
        writer.clone(),
        boot,
        HardwareProfile::detect(),
    )
    .unwrap();

    // Seed 2 cameras directly
    let vol_id: i64 = pool
        .read(|conn| {
            conn.query_row("SELECT id FROM storage_volumes LIMIT 1", [], |r| r.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    let (cam1_id, cam2_id) = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES('cam-1', 'Gate 1', '192.168.1.11', 'rtsp://192.168.1.11/1', ?1, 0, 1000)",
                params![vol_id],
            )?;
            let c1 = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES('cam-2', 'Gate 2', '192.168.1.12', 'rtsp://192.168.1.12/1', ?1, 0, 1000)",
                params![vol_id],
            )?;
            let c2 = conn.last_insert_rowid();
            Ok((c1, c2))
        })
        .await
        .unwrap();

    let app = build_router(state.clone());

    // 1. Admin login
    let login_req = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"username":"admin","password":admin_pwd}).to_string(),
        ))
        .unwrap();
    let login_resp = app.clone().oneshot(login_req).await.unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let login_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(login_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let admin_token = login_json["data"]["token"].as_str().unwrap().to_string();

    // 2. Admin creates a viewer user and grants playback ONLY on cam1
    let create_user_req = Request::builder()
        .method("POST")
        .uri("/api/v1/users")
        .header("authorization", format!("Bearer {admin_token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"username":"guard1","password":"GuardPass!123","role":"viewer"}).to_string(),
        ))
        .unwrap();
    let u_resp = app.clone().oneshot(create_user_req).await.unwrap();
    assert_eq!(u_resp.status(), StatusCode::OK);
    let u_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(u_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let viewer_id = u_json["data"]["id"].as_i64().unwrap();

    let perm_req = Request::builder()
        .method("PUT")
        .uri("/api/v1/camera-permissions")
        .header("authorization", format!("Bearer {admin_token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "subject_type": "user",
                "subject_id": viewer_id,
                "permissions": [{
                    "camera_id": cam1_id,
                    "can_view_live": true,
                    "can_view_playback": true,
                    "can_export": false,
                    "can_ptz": false,
                    "can_configure": false
                }]
            })
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(perm_req).await.unwrap().status(),
        StatusCode::OK
    );

    // 3. Viewer logs in -> allowed on cam1, 403 Forbidden on cam2
    let v_login_req = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"username":"guard1","password":"GuardPass!123"}).to_string(),
        ))
        .unwrap();
    let v_resp = app.clone().oneshot(v_login_req).await.unwrap();
    let v_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(v_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let viewer_token = v_json["data"]["token"].as_str().unwrap();

    let ok_cam1 = Request::builder()
        .uri(format!("/api/v1/cameras/{cam1_id}"))
        .header("authorization", format!("Bearer {viewer_token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(ok_cam1).await.unwrap().status(),
        StatusCode::OK
    );

    let deny_cam2 = Request::builder()
        .uri(format!("/api/v1/cameras/{cam2_id}"))
        .header("authorization", format!("Bearer {viewer_token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(deny_cam2).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    // 4. API key RBAC check
    let key_req = Request::builder()
        .method("POST")
        .uri("/api/v1/api-keys")
        .header("authorization", format!("Bearer {admin_token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"name":"Mobile App","role":"api_client"}).to_string(),
        ))
        .unwrap();
    let key_resp = app.clone().oneshot(key_req).await.unwrap();
    let key_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(key_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let raw_api_key = key_json["data"]["raw_token"].as_str().unwrap();

    let key_deny_cam1 = Request::builder()
        .uri(format!("/api/v1/cameras/{cam1_id}"))
        .header("x-api-key", raw_api_key)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(key_deny_cam1).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    // 4.5. Flutter Client contract: /auth/change-password, /auth/refresh, /system/info, /system/overview, /recordings/{id}/timeline?from_ms=&to_ms=
    let info_req = Request::builder()
        .uri("/api/v1/system/info")
        .header("authorization", format!("Bearer {viewer_token}"))
        .body(Body::empty())
        .unwrap();
    let info_resp = app.clone().oneshot(info_req).await.unwrap();
    assert_eq!(info_resp.status(), StatusCode::OK);
    let info_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(info_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(info_json["data"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(info_json["data"]["api_version"], "v1");

    let ov_req = Request::builder()
        .uri("/api/v1/system/overview")
        .header("authorization", format!("Bearer {admin_token}"))
        .body(Body::empty())
        .unwrap();
    let ov_resp = app.clone().oneshot(ov_req).await.unwrap();
    assert_eq!(ov_resp.status(), StatusCode::OK);
    let ov_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(ov_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ov_json["data"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(ov_json["data"]["api_version"], "v1");

    let tl_alias_req = Request::builder()
        .uri(format!(
            "/api/v1/recordings/{cam1_id}/timeline?from_ms=1000&to_ms=2000"
        ))
        .header("authorization", format!("Bearer {viewer_token}"))
        .body(Body::empty())
        .unwrap();
    let tl_alias_resp = app.clone().oneshot(tl_alias_req).await.unwrap();
    assert_eq!(tl_alias_resp.status(), StatusCode::OK);

    let wrong_chg = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/change-password")
        .header("authorization", format!("Bearer {viewer_token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"current_password":"WrongOldPass","new_password":"NewGuardPass!99"}).to_string(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(wrong_chg).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    let ok_chg = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/change-password")
        .header("authorization", format!("Bearer {viewer_token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"current_password":"GuardPass!123","new_password":"NewGuardPass!99"})
                .to_string(),
        ))
        .unwrap();
    let chg_resp = app.clone().oneshot(ok_chg).await.unwrap();
    assert_eq!(chg_resp.status(), StatusCode::OK);

    let new_login_req = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"username":"guard1","password":"NewGuardPass!99"}).to_string(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(new_login_req).await.unwrap().status(),
        StatusCode::OK
    );

    writer.shutdown().await;

    // 5. CLI info & reset-password verification
    let info_out = run_info_command(dir.path()).unwrap();
    assert!(info_out.contains("SWatch NVR System Info"));
    assert!(info_out.contains("Cameras       : 2"));

    let reset = run_reset_password_command(dir.path(), "admin", Some("ResetPass!999".into()))
        .await
        .unwrap();
    assert_eq!(reset, "ResetPass!999");
}
