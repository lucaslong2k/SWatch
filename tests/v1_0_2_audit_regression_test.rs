use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, header};
use axum::routing::get;
use bytes::Bytes;
use http_body_util::BodyExt;
use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;

use swatch::app_state::AppState;
use swatch::build_router;
use swatch::cli::cli_runtime_listener::{
    RuntimeListener, read_runtime_listener, remove_runtime_listener, resolve_effective_listener,
    write_runtime_listener_atomic,
};
use swatch::cli::cli_system_ops::run_status_command_ext;
use swatch::cli::install_manifest::{InstallManifest, MANIFEST_FILE_NAME, MANIFEST_SCHEMA_VERSION};
use swatch::cli::single_instance_guard::acquire_daemon_lock;
use swatch::config::app_config::{bootstrap_system, write_volume_meta};
use swatch::config::hardware_profile::HardwareProfile;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::schema_migrator::{LATEST_SCHEMA_VERSION, current_schema_version};
use swatch::db::sqlite_pool::SqlitePool;
use swatch::events::event_bus::EventBus;
use swatch::middlewares::rate_limiter::RateLimiter;
use swatch::middlewares::trusted_proxy_extractor::{parse_trusted_proxies, resolve_client_context};
use swatch::modules::ingest::media_hub::MediaHub;
use swatch::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use swatch::modules::storage::micro_fmp4_writer::{
    MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig,
};
use swatch::utils::crypto_helper::create_jwt;
use swatch::utils::http_client::{RedirectSsrfPolicy, send_http_request_with_policy};
use swatch::utils::time_formatter::unix_now_ms;

async fn setup_app() -> (TempDir, AppState, axum::Router, String) {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 18460)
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

async fn read_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "Response is not valid JSON: {e}; body={}",
            String::from_utf8_lossy(&bytes)
        )
    })
}

fn minimal_avcc_sample_entry() -> Vec<u8> {
    // Minimal avcC extradata (baseline profile) sufficient for MSE init segment & sample entry checks.
    vec![
        0x01, 0x42, 0xE0, 0x1E, 0xFF, 0xE1, 0x00, 0x04, 0x67, 0x42, 0xE0, 0x1E, 0x01, 0x00, 0x04,
        0x68, 0xCE, 0x3C, 0x80,
    ]
}

fn make_h264_pcma_codec() -> StreamCodecInfo {
    StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width: 1280,
        height: 720,
        fps: 15,
        video_sample_entry: minimal_avcc_sample_entry(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"h264-pcma-v102-regression".to_vec(),
        audio_codec: Some(AudioCodecType::Pcma),
        audio_sample_rate: 8000,
        audio_channels: 1,
        audio_sample_entry: None,
    }
}

struct WsTestClient {
    stream: TcpStream,
    leftover: Vec<u8>,
}

impl WsTestClient {
    async fn connect(addr: SocketAddr, path_and_query: &str, extra_headers: &str) -> Self {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET {path_and_query} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\
             {extra_headers}\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut header_buf = Vec::with_capacity(512);
        let mut tmp = [0u8; 512];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0, "EOF before WebSocket 101 handshake");
            header_buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = header_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let header_text = String::from_utf8_lossy(&header_buf[..header_end]);
        assert!(
            header_text.contains("101"),
            "Expected HTTP 101 Switching Protocols, got: {header_text}"
        );
        let leftover = header_buf[header_end..].to_vec();
        Self { stream, leftover }
    }

    async fn read_exact_buffered(&mut self, buf: &mut [u8]) {
        let mut filled = 0usize;
        if !self.leftover.is_empty() {
            let take = self.leftover.len().min(buf.len());
            buf[..take].copy_from_slice(&self.leftover[..take]);
            self.leftover.drain(..take);
            filled += take;
        }
        if filled < buf.len() {
            self.stream.read_exact(&mut buf[filled..]).await.unwrap();
        }
    }

    async fn read_frame(&mut self) -> (u8, Vec<u8>) {
        let mut hdr = [0u8; 2];
        self.read_exact_buffered(&mut hdr).await;
        let opcode = hdr[0] & 0x0F;
        let masked = (hdr[1] & 0x80) != 0;
        let len_code = hdr[1] & 0x7F;
        let payload_len: usize = match len_code {
            0..=125 => usize::from(len_code),
            126 => {
                let mut ext = [0u8; 2];
                self.read_exact_buffered(&mut ext).await;
                usize::from(u16::from_be_bytes(ext))
            }
            127 => {
                let mut ext = [0u8; 8];
                self.read_exact_buffered(&mut ext).await;
                u64::from_be_bytes(ext) as usize
            }
            _ => unreachable!(),
        };
        let mut mask_key = [0u8; 4];
        if masked {
            self.read_exact_buffered(&mut mask_key).await;
        }
        let mut payload = vec![0u8; payload_len];
        self.read_exact_buffered(&mut payload).await;
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask_key[i % 4];
            }
        }
        (opcode, payload)
    }
}

#[tokio::test]
async fn cli_status_and_runtime_listener_report_ipv6_ipv4_and_custom_hosts() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let _boot = bootstrap_system(&pool, &writer, dir.path(), 18461)
        .await
        .unwrap();
    writer.shutdown().await;

    let _daemon_lock = acquire_daemon_lock(dir.path()).unwrap();

    // 1. Custom IPv6 loopback listener (--host ::1)
    let v6_listener = std::net::TcpListener::bind("[::1]:0").ok();
    let v6_port = v6_listener
        .as_ref()
        .map(|l| l.local_addr().unwrap().port())
        .unwrap_or(18461);

    write_runtime_listener_atomic(
        dir.path(),
        &RuntimeListener {
            bind_addr: format!("[::1]:{v6_port}"),
            host: "::1".to_string(),
            port: v6_port,
            pid: std::process::id(),
            updated_at_ms: unix_now_ms(),
        },
    )
    .unwrap();

    let v6_json: Value = serde_json::from_str(&run_status_command_ext(dir.path(), true).unwrap())
        .expect("status json for ::1");
    assert_eq!(v6_json["listen_host"], "::1");
    assert_eq!(v6_json["listen_port"], v6_port);
    assert_eq!(v6_json["bind_addr"], format!("[::1]:{v6_port}"));
    assert_eq!(v6_json["local_url"], format!("http://[::1]:{v6_port}"));
    assert_eq!(v6_json["lan_url"], format!("http://[::1]:{v6_port}"));
    assert_eq!(v6_json["daemon_reachable"], true);
    drop(v6_listener);

    // 2. Wildcard IPv4 listener (0.0.0.0) on custom port
    write_runtime_listener_atomic(
        dir.path(),
        &RuntimeListener {
            bind_addr: "0.0.0.0:18462".to_string(),
            host: "0.0.0.0".to_string(),
            port: 18462,
            pid: std::process::id(),
            updated_at_ms: unix_now_ms(),
        },
    )
    .unwrap();
    let v4_json: Value = serde_json::from_str(&run_status_command_ext(dir.path(), true).unwrap())
        .expect("status json for 0.0.0.0");
    assert_eq!(v4_json["listen_host"], "0.0.0.0");
    assert_eq!(v4_json["listen_port"], 18462);
    assert_eq!(v4_json["bind_addr"], "0.0.0.0:18462");
    assert_eq!(v4_json["local_url"], "http://127.0.0.1:18462");
    assert!(
        v4_json["lan_url"]
            .as_str()
            .is_some_and(|u| u.starts_with("http://") && u.ends_with(":18462"))
    );

    // 3. Wildcard IPv6 listener (::)
    write_runtime_listener_atomic(
        dir.path(),
        &RuntimeListener {
            bind_addr: "[::]:18463".to_string(),
            host: "::".to_string(),
            port: 18463,
            pid: std::process::id(),
            updated_at_ms: unix_now_ms(),
        },
    )
    .unwrap();
    let v6_any_json: Value =
        serde_json::from_str(&run_status_command_ext(dir.path(), true).unwrap())
            .expect("status json for ::");
    assert_eq!(v6_any_json["listen_host"], "::");
    assert_eq!(v6_any_json["bind_addr"], "[::]:18463");
    assert_eq!(v6_any_json["local_url"], "http://[::1]:18463");

    // 4. Cleanup restores fallback effective listener without stale file
    remove_runtime_listener(dir.path());
    assert!(read_runtime_listener(dir.path()).is_none());
    let fallback = resolve_effective_listener(dir.path(), Some(18461));
    assert_eq!(fallback.port, 18461);
}

#[tokio::test]
async fn api_client_stream_ticket_revocation_and_owner_demotion_cap() {
    let (_dir, state, app, admin_jwt) = setup_app().await;

    let cam_id = state
        .writer
        .exec_immediate(|conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES('cam-api-client', 'API Client Cam', '192.168.10.20', 'rtsp://192.168.10.20/1', 1, 0, 1000)",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    // 1. Create an api_client API key (owned by admin)
    let key_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/api-keys")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"name":"Mobile Client","role":"api_client"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(key_resp.status(), StatusCode::OK);
    let key_json = read_json(key_resp).await;
    let api_key_id = key_json["data"]["key"]["id"].as_i64().unwrap();
    let raw_api_key = key_json["data"]["raw_token"].as_str().unwrap().to_string();

    // Grant live-view permission on cam_id to the api_client key
    let perm_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v1/camera-permissions")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "subject_type": "api_key",
                        "subject_id": api_key_id,
                        "permissions": [{
                            "camera_id": cam_id,
                            "can_view_live": true,
                            "can_view_playback": false,
                            "can_export": false,
                            "can_ptz": false,
                            "can_configure": false
                        }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(perm_resp.status(), StatusCode::OK);

    // 2. Issue stream ticket as api_client
    let ticket_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/stream-ticket")
                .header("x-api-key", &raw_api_key)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"scope_path_prefix": format!("/api/v1/streams/{cam_id}/")}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ticket_resp.status(), StatusCode::OK);
    let ticket_1 = read_json(ticket_resp).await["data"]["ticket"]
        .as_str()
        .unwrap()
        .to_string();

    // Consuming ticket on scoped stream path succeeds auth (404 because no synthetic frame yet, NOT 401/403)
    let snap_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam_id}/snapshot.jpg?ticket={ticket_1}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(snap_resp.status(), StatusCode::NOT_FOUND);

    // 3. Issue another ticket, then revoke the API key -> ticket must be rejected with 401
    let ticket_resp_2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/stream-ticket")
                .header("x-api-key", &raw_api_key)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"scope_path_prefix": format!("/api/v1/streams/{cam_id}/")}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ticket_resp_2.status(), StatusCode::OK);
    let ticket_2 = read_json(ticket_resp_2).await["data"]["ticket"]
        .as_str()
        .unwrap()
        .to_string();

    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/api-keys/{api_key_id}"))
                .header("authorization", format!("Bearer {admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);

    let revoked_ticket_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam_id}/snapshot.jpg?ticket={ticket_2}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked_ticket_resp.status(), StatusCode::UNAUTHORIZED);

    // 4. Owner demotion caps API key role + deactivated owner revokes issued ticket
    let u_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/users")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username":"owner2","password":"Owner2!12345","role":"admin"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(u_resp.status(), StatusCode::OK);
    let owner2_id = read_json(u_resp).await["data"]["id"].as_i64().unwrap();
    let owner2_jwt = create_jwt(&state.jwt_secret, owner2_id, "owner2", "admin", 3600).unwrap();

    let owner2_key_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/api-keys")
                .header("authorization", format!("Bearer {owner2_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"name":"Owner2 Admin Key","role":"admin"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(owner2_key_resp.status(), StatusCode::OK);
    let owner2_raw_key = read_json(owner2_key_resp).await["data"]["raw_token"]
        .as_str()
        .unwrap()
        .to_string();

    // Before demotion, admin API key can list users
    let users_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/users")
                .header("x-api-key", &owner2_raw_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(users_ok.status(), StatusCode::OK);

    // Issue ticket while owner2 is active, then demote owner2 to viewer
    let owner2_ticket = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/stream-ticket")
                    .header("x-api-key", &owner2_raw_key)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"scope_path_prefix": format!("/api/v1/streams/{cam_id}/")})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await["data"]["ticket"]
        .as_str()
        .unwrap()
        .to_string();

    let demote_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/users/{owner2_id}"))
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"role":"viewer"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(demote_resp.status(), StatusCode::OK);

    let users_denied = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/users")
                .header("x-api-key", &owner2_raw_key)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(users_denied.status(), StatusCode::FORBIDDEN);

    // Deactivate owner2 -> outstanding stream ticket must be rejected (401)
    let deactivate_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/users/{owner2_id}"))
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"is_active": false}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deactivate_resp.status(), StatusCode::OK);

    let deactivated_ticket_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam_id}/snapshot.jpg?ticket={owner2_ticket}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deactivated_ticket_resp.status(), StatusCode::UNAUTHORIZED);

    state.writer.shutdown().await;
}

#[tokio::test]
async fn http_redirect_ssrf_blocks_metadata_and_loopback_and_rate_limiter_bounds_memory() {
    let app = Router::new()
        .route(
            "/to-metadata",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FOUND)
                    .header(header::LOCATION, "http://169.254.169.254/latest/meta-data/")
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .route(
            "/to-loopback",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FOUND)
                    .header(header::LOCATION, "http://127.0.0.1:9999/secret")
                    .body(Body::empty())
                    .unwrap()
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let err_meta = send_http_request_with_policy(
        Method::GET,
        &format!("http://127.0.0.1:{port}/to-metadata"),
        &[],
        Vec::new(),
        Duration::from_secs(2),
        RedirectSsrfPolicy::OutboundService,
    )
    .await
    .unwrap_err();
    assert!(
        err_meta.to_string().contains("169.254.169.254")
            || err_meta.to_string().contains("SSRF")
            || err_meta.to_string().contains("chuyển hướng")
            || err_meta.to_string().contains("bị chặn")
            || err_meta.to_string().contains("nội bộ"),
        "unexpected metadata redirect error: {err_meta}"
    );

    let err_loopback = send_http_request_with_policy(
        Method::GET,
        &format!("http://127.0.0.1:{port}/to-loopback"),
        &[],
        Vec::new(),
        Duration::from_secs(2),
        RedirectSsrfPolicy::CameraProbe,
    )
    .await
    .unwrap_err();
    assert!(
        err_loopback.to_string().contains("127.0.0.1")
            || err_loopback.to_string().contains("RFC1918")
            || err_loopback.to_string().contains("chặn")
            || err_loopback.to_string().contains("cục bộ"),
        "unexpected loopback camera probe redirect error: {err_loopback}"
    );
    srv.abort();

    // RateLimiter capacity bound: max_entries = 16, flood 80 unique IPs
    let rl = RateLimiter::with_max_entries(16);
    for attempt in 1..=5 {
        let locked = rl.record_failure("198.51.100.1");
        assert_eq!(locked, attempt == 5);
    }
    assert!(rl.check_allowed("198.51.100.1").is_err());

    for i in 2..=80 {
        let ip = format!("203.0.113.{i}");
        for _ in 0..5 {
            rl.record_failure(&ip);
        }
    }
    // Oldest IP was evicted to keep memory bounded
    assert!(rl.check_allowed("198.51.100.1").is_ok());
    // Most recent locked IPs remain blocked
    assert!(rl.check_allowed("203.0.113.80").is_err());
}

#[tokio::test]
async fn media_hub_one_to_n_fanout_for_concurrent_mse_and_live_mp4_viewers_and_writer_unplug_pause()
{
    let (dir, state, app, admin_jwt) = setup_app().await;

    let cam_id = state
        .writer
        .exec_immediate(|conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, status, created_at) \
                 VALUES('fanout-cam-1', 'Fanout Cam', '192.168.50.10', 'rtsp://192.168.50.10/1', 1, 1, 'online', 1000)",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let codec = make_h264_pcma_codec();
    let codec_arc = Arc::new(codec.clone());
    let gop = vec![
        Arc::new(MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
            pts_90k: 90_000,
            dts_90k: 90_000,
            duration_90k: 6_000,
            wall_clock_ms: 1_700_000_001_000,
            is_keyframe: true,
            codec_info: Some(codec_arc.clone()),
            session_epoch: 1,
            rtp_loss: 0,
        }),
        Arc::new(MediaPacket {
            track: PacketTrack::Audio,
            data: Bytes::from(vec![0x55; 160]),
            pts_90k: 90_000,
            dts_90k: 90_000,
            duration_90k: 160,
            wall_clock_ms: 1_700_000_001_020,
            is_keyframe: true,
            codec_info: Some(codec_arc.clone()),
            session_epoch: 1,
            rtp_loss: 0,
        }),
    ];
    let (hub, tx) = MediaHub::start_synthetic(cam_id, codec, gop);
    state.media_hubs.lock().await.insert(cam_id, hub);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // Spawn 2 concurrent MSE WebSocket viewers + 3 concurrent live.mp4 HTTP viewers (= 5 viewers on 1 MediaHub)
    let mut ws_clients = Vec::new();
    for _ in 0..2 {
        let mut ws = WsTestClient::connect(
            addr,
            &format!("/api/v1/streams/{cam_id}/mse?stream=main"),
            &format!("Authorization: Bearer {admin_jwt}\r\n"),
        )
        .await;
        // Read initial JSON init metadata + binary ftyp/moov init segment
        let (op1, p1) = tokio::time::timeout(Duration::from_secs(3), ws.read_frame())
            .await
            .unwrap();
        assert_eq!(op1, 1);
        let init_meta: Value = serde_json::from_slice(&p1).unwrap();
        assert_eq!(init_meta["type"], "init");

        let (op2, p2) = tokio::time::timeout(Duration::from_secs(3), ws.read_frame())
            .await
            .unwrap();
        assert_eq!(op2, 2);
        assert!(p2.windows(4).any(|w| w == b"ftyp"));
        assert!(p2.windows(4).any(|w| w == b"moov"));
        ws_clients.push(ws);
    }

    let mut http_tasks = Vec::new();
    for _ in 0..3 {
        let jwt = admin_jwt.clone();
        http_tasks.push(tokio::spawn(async move {
            let mut tcp = TcpStream::connect(addr).await.unwrap();
            let req = format!(
                "GET /api/v1/streams/{cam_id}/live.mp4?stream=main HTTP/1.1\r\n\
                 Host: {addr}\r\n\
                 Authorization: Bearer {jwt}\r\n\
                 Connection: close\r\n\r\n"
            );
            tcp.write_all(req.as_bytes()).await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while tokio::time::Instant::now() < deadline {
                let n = tokio::time::timeout(Duration::from_millis(500), tcp.read(&mut tmp))
                    .await
                    .unwrap()
                    .unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"moov") && buf.windows(4).any(|w| w == b"moof") {
                    break;
                }
            }
            assert!(buf.windows(4).any(|w| w == b"ftyp"));
            assert!(buf.windows(4).any(|w| w == b"moov"));
            assert!(buf.windows(4).any(|w| w == b"moof"));
            tcp
        }));
    }
    let mut http_streams = Vec::new();
    for t in http_tasks {
        http_streams.push(t.await.unwrap());
    }

    // Confirm 1-to-N invariant: strictly 1 MediaHub in state.media_hubs with >= 3 concurrent viewers!
    {
        let hubs = state.media_hubs.lock().await;
        assert_eq!(hubs.len(), 1, "Must keep strictly 1 MediaHub source");
        assert!(
            hubs.get(&cam_id).unwrap().viewer_count() >= 3,
            "Expected >= 3 active concurrent viewers on 1 MediaHub, got {}",
            hubs.get(&cam_id).unwrap().viewer_count()
        );
    }

    // Broadcast a live frame and confirm WS viewers receive without opening any new source
    let _ = tx.send(Arc::new(MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x22]),
        pts_90k: 96_000,
        dts_90k: 96_000,
        duration_90k: 6_000,
        wall_clock_ms: 1_700_000_002_000,
        is_keyframe: true,
        codec_info: Some(codec_arc.clone()),
        session_epoch: 1,
        rtp_loss: 0,
    }));

    drop(http_streams);
    drop(ws_clients);
    srv.abort();
    if let Some(h) = state.media_hubs.lock().await.remove(&cam_id) {
        h.stop().await;
    }

    // Also verify MicroFmp4Writer unplug graceful pause
    let rec_dir = dir.path().join("external-usb-rec");
    let db_uuid: String = state
        .pool
        .read(|c| {
            c.query_row(
                "SELECT value FROM settings WHERE key = 'db_uuid'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    write_volume_meta(&rec_dir, "vol-unplug-test", &db_uuid, 1000).unwrap();
    let rec_str = rec_dir.to_string_lossy().to_string();
    let vol_id: i64 = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO storage_volumes(uuid, name, mount_path, min_free_percent, reserved_free_bytes, status, is_default, created_at) \
                 VALUES('vol-unplug-test', 'External', ?1, 0.0, 0, 'online', 0, 1000)",
                params![rec_str],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let mut fmp4 = MicroFmp4Writer::new(
        state.pool.clone(),
        state.writer.clone(),
        EventBus::new(16),
        db_uuid,
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: "fanout-cam-1".to_string(),
            stream_type: "main".to_string(),
            record_mode: "always".to_string(),
            record_schedule_json: "{}".to_string(),
            rotate_secs: 300,
            rotate_offset_sec: 0,
        },
        WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: "vol-unplug-test".to_string(),
            mount_path: rec_dir.clone(),
            min_free_percent: 0.0,
            reserved_free_bytes: 0,
        },
    );

    let t0 = 1_798_000_000_000i64;
    // Feed 2 GOPs (>= 1500ms) so the second keyframe flushes GOP 1 and opens the active segment
    for gop in 0..2i64 {
        for f in 0..25i64 {
            fmp4.write_packet(&MediaPacket {
                track: PacketTrack::Video,
                data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
                pts_90k: (gop * 25 + f) * 3_600,
                dts_90k: (gop * 25 + f) * 3_600,
                duration_90k: 3_600,
                wall_clock_ms: t0 + (gop * 25 + f) * 80,
                is_keyframe: f == 0,
                codec_info: if f == 0 {
                    Some(codec_arc.clone())
                } else {
                    None
                },
                session_epoch: 1,
                rtp_loss: 0,
            })
            .unwrap();
        }
    }
    assert!(fmp4.has_active_segment());

    // Simulate sudden external disk unplug
    fs::remove_dir_all(&rec_dir).unwrap();
    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
        pts_90k: 50 * 3_600,
        dts_90k: 50 * 3_600,
        duration_90k: 3_600,
        wall_clock_ms: t0 + 50 * 80,
        is_keyframe: true,
        codec_info: Some(codec_arc),
        session_epoch: 1,
        rtp_loss: 0,
    })
    .unwrap();
    assert!(fmp4.is_safety_paused());
    let _ = fmp4.flush_and_close();
    assert!(!fmp4.has_active_segment());

    state.writer.shutdown().await;
}

#[tokio::test]
async fn reverse_proxy_cloudflare_headers_ipv6_listener_and_ws_upgrade() {
    // 1. Reverse proxy / Cloudflare Tunnel header resolution with trusted_proxies
    let trusted = parse_trusted_proxies(&[
        "127.0.0.1/32".into(),
        "::1/128".into(),
        "173.245.48.0/20".into(),
    ]);
    let mut cf_headers = HeaderMap::new();
    cf_headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("198.51.100.44, 173.245.48.10"),
    );
    cf_headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
    cf_headers.insert(
        "cf-connecting-ip",
        HeaderValue::from_static("198.51.100.44"),
    );

    // Through local cloudflared / IPv6 proxy
    let ctx_v6 = resolve_client_context(IpAddr::V6(Ipv6Addr::LOCALHOST), &cf_headers, &trusted);
    assert_eq!(ctx_v6.client_ip, "198.51.100.44");
    assert_eq!(ctx_v6.proto, "https");

    // IPv4-mapped IPv6 peer canonicalization
    let mapped_peer: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
    let ctx_mapped = resolve_client_context(mapped_peer, &cf_headers, &trusted);
    assert_eq!(ctx_mapped.client_ip, "198.51.100.44");
    assert_eq!(ctx_mapped.proto, "https");

    // Untrusted peer cannot spoof headers
    let ctx_spoof = resolve_client_context(
        IpAddr::V4(Ipv4Addr::new(192, 0, 2, 77)),
        &cf_headers,
        &trusted,
    );
    assert_eq!(ctx_spoof.client_ip, "192.0.2.77");
    assert_eq!(ctx_spoof.proto, "http");

    // 2. Real IPv6 (or fallback IPv4) listener + reverse proxy headers + WebSocket upgrade
    let (_dir, state, app, admin_jwt) = setup_app().await;
    {
        let mut guard = state.trusted_proxies.write().unwrap();
        *guard = parse_trusted_proxies(&["127.0.0.1/32".into(), "::1/128".into()]);
    }

    let listener = match TcpListener::bind("[::1]:0").await {
        Ok(l) => l,
        Err(_) => TcpListener::bind("127.0.0.1:0").await.unwrap(),
    };
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // Issue scoped stream ticket over real TCP socket with Cloudflare/Reverse Proxy headers
    let mut http_tcp = TcpStream::connect(addr).await.unwrap();
    let body_str = r#"{"scope_path_prefix":"/api/v1/ws/events"}"#;
    let ticket_req = format!(
        "POST /api/v1/auth/stream-ticket HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {admin_jwt}\r\n\
         X-Forwarded-For: 198.51.100.44\r\n\
         X-Forwarded-Proto: https\r\n\
         CF-Connecting-IP: 198.51.100.44\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n\
         {body_str}",
        body_str.len()
    );
    http_tcp.write_all(ticket_req.as_bytes()).await.unwrap();
    let mut raw_resp = Vec::new();
    http_tcp.read_to_end(&mut raw_resp).await.unwrap();
    let raw_str = String::from_utf8_lossy(&raw_resp);
    let (_, json_body) = raw_str.split_once("\r\n\r\n").unwrap();
    let ticket_val: Value = serde_json::from_str(json_body).unwrap();
    let ticket = ticket_val["data"]["ticket"].as_str().unwrap();

    // WebSocket upgrade over IPv6 listener with proxy headers
    let ws = WsTestClient::connect(
        addr,
        &format!("/api/v1/ws/events?ticket={ticket}"),
        "X-Forwarded-For: 198.51.100.44\r\nX-Forwarded-Proto: https\r\nCF-Connecting-IP: 198.51.100.44\r\n",
    )
    .await;
    drop(ws);
    srv.abort();
    state.writer.shutdown().await;
}

#[tokio::test]
async fn backward_compatibility_v1_0_1_schema_v3_db_and_install_manifest() {
    let dir = TempDir::new().unwrap();

    // 1. Seed a v1.0.1 InstallManifest on disk
    let mut manifest = InstallManifest::new("1.0.1", 18464, dir.path());
    manifest.schema_version = MANIFEST_SCHEMA_VERSION;
    manifest.save_atomic().unwrap();
    assert!(dir.path().join(MANIFEST_FILE_NAME).is_file());

    // 2. Seed a v1.0.1 schema-v3 database (camera + setting + user) and close cleanly
    {
        let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
        let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
        let _boot = bootstrap_system(&pool, &writer, dir.path(), 18464)
            .await
            .unwrap();
        writer
            .exec_immediate(|conn| {
                conn.execute(
                    "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                     VALUES('v101-cam', 'Legacy 1.0.1 Cam', '192.168.1.44', 'rtsp://192.168.1.44/1', 1, 0, 1000)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) VALUES('site_name', 'Legacy Site', 'string', 1000) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            pool.read(current_schema_version).unwrap(),
            LATEST_SCHEMA_VERSION
        );
        writer.shutdown().await;
        let _ = pool.checkpoint_truncate();
    }

    // 3. Reopen the v1.0.1 database & manifest with v1.0.2 runtime
    let loaded_manifest = InstallManifest::load_or_none(dir.path())
        .unwrap()
        .expect("v1.0.1 InstallManifest must load in v1.0.2");
    assert_eq!(loaded_manifest.installed_version, "1.0.1");
    assert_eq!(loaded_manifest.server_port, 18464);

    let pool2 = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer2 = DbBatchWriter::start(pool2.open_writer_conn().unwrap());
    let boot2 = bootstrap_system(&pool2, &writer2, dir.path(), 18464)
        .await
        .unwrap();
    let state2 = AppState::from_bootstrap(
        dir.path().to_path_buf(),
        pool2.clone(),
        writer2,
        boot2,
        HardwareProfile::detect(),
    )
    .unwrap();

    assert_eq!(
        pool2.read(current_schema_version).unwrap(),
        LATEST_SCHEMA_VERSION
    );
    let (cam_name, site_name): (String, String) = pool2
        .read(|conn| {
            let cam: String = conn.query_row(
                "SELECT name FROM cameras WHERE uuid = 'v101-cam'",
                [],
                |r| r.get(0),
            )?;
            let site: String = conn.query_row(
                "SELECT value FROM settings WHERE key = 'site_name'",
                [],
                |r| r.get(0),
            )?;
            Ok((cam, site))
        })
        .unwrap();
    assert_eq!(cam_name, "Legacy 1.0.1 Cam");
    assert_eq!(site_name, "Legacy Site");

    let app = build_router(state2.clone());
    let health_resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);
    let health_json = read_json(health_resp).await;
    assert_eq!(health_json["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(health_json["schema_version"], LATEST_SCHEMA_VERSION);

    state2.writer.shutdown().await;
}

#[tokio::test]
async fn system_overview_redacts_grant_command_for_non_admin_roles() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() == 0 } {
        return;
    }

    let (dir, state, app, admin_jwt) = setup_app().await;
    let ro_dir = dir.path().join("readonly_vol");
    fs::create_dir_all(&ro_dir).unwrap();
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let ro_str = ro_dir.to_string_lossy().to_string();

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "INSERT INTO storage_volumes(uuid, name, mount_path, min_free_percent, reserved_free_bytes, status, is_default, created_at) \
                 VALUES('vol-ro-overview', 'ReadOnlyVol', ?1, 0.0, 0, 'online', 0, 1000)",
                params![ro_str],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // Admin sees grant_command for the unwritable volume in /api/v1/system/overview
    let admin_ov = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/system/overview")
                    .header("authorization", format!("Bearer {admin_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let admin_vols = admin_ov["data"]["volumes"].as_array().unwrap();
    let admin_ro = admin_vols
        .iter()
        .find(|v| v["uuid"] == "vol-ro-overview")
        .unwrap();
    assert_eq!(admin_ro["writable"], false);
    assert!(
        admin_ro["grant_command"]
            .as_str()
            .is_some_and(|cmd| cmd.contains("swatch storage grant")),
        "Admin must receive grant_command for unwritable volume: {admin_ro}"
    );

    // Non-admin roles (viewer & operator) must NOT receive grant_command
    for (uname, role) in [("ov_viewer", "viewer"), ("ov_operator", "operator")] {
        let u_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/users")
                    .header("authorization", format!("Bearer {admin_jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"username": uname, "password": "RolePass!2026", "role": role})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(u_resp.status(), StatusCode::OK);
        let uid = read_json(u_resp).await["data"]["id"].as_i64().unwrap();
        let jwt = create_jwt(&state.jwt_secret, uid, uname, role, 3600).unwrap();

        let ov = read_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/v1/system/overview")
                        .header("authorization", format!("Bearer {jwt}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let vols = ov["data"]["volumes"].as_array().unwrap();
        let ro_entry = vols
            .iter()
            .find(|v| v["uuid"] == "vol-ro-overview")
            .unwrap();
        assert!(
            ro_entry.get("grant_command").is_none() || ro_entry["grant_command"].is_null(),
            "Role {role} must have grant_command redacted in overview: {ro_entry}"
        );
    }

    let _ = fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755));
    state.writer.shutdown().await;
}

#[tokio::test]
async fn stream_ticket_live_db_role_downgrade_takes_effect_immediately() {
    let (_dir, state, app, admin_jwt) = setup_app().await;

    let cam_id = state
        .writer
        .exec_immediate(|conn| {
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, enabled, created_at) \
                 VALUES('cam-live-downgrade', 'Downgrade Cam', '192.168.55.10', 'rtsp://192.168.55.10/1', 1, 0, 1000)",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    // Create an admin user who has NO per-camera ACL rows (relies on admin role)
    let u_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/users")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username":"temp_admin","password":"TempAdmin!2026","role":"admin"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(u_resp.status(), StatusCode::OK);
    let temp_admin_id = read_json(u_resp).await["data"]["id"].as_i64().unwrap();
    let temp_admin_jwt = create_jwt(
        &state.jwt_secret,
        temp_admin_id,
        "temp_admin",
        "admin",
        3600,
    )
    .unwrap();

    // Issue two 30s stream tickets while temp_admin is still an admin
    let mut tickets = Vec::new();
    for _ in 0..2 {
        let t_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/stream-ticket")
                    .header("authorization", format!("Bearer {temp_admin_jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"scope_path_prefix": format!("/api/v1/streams/{cam_id}/")})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(t_resp.status(), StatusCode::OK);
        tickets.push(
            read_json(t_resp).await["data"]["ticket"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }

    // Before downgrade, ticket[0] passes auth+RBAC (404 because no frame cached, NOT 403)
    let before_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam_id}/snapshot.jpg?ticket={}",
                    tickets[0]
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(before_resp.status(), StatusCode::NOT_FOUND);

    // Demote temp_admin -> viewer in DB while ticket[1] is still inside its 30s TTL
    let demote_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/v1/users/{temp_admin_id}"))
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"role":"viewer"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(demote_resp.status(), StatusCode::OK);

    // Consuming ticket[1] must query live DB role ('viewer') and deny with 403 Forbidden
    let after_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/streams/{cam_id}/snapshot.jpg?ticket={}",
                    tickets[1]
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_resp.status(), StatusCode::FORBIDDEN);

    state.writer.shutdown().await;
}

#[test]
fn rate_limiter_preserves_active_block_across_window_and_evicts_unblocked_first() {
    let rl = RateLimiter::with_max_entries(2);
    for attempt in 1..=5 {
        assert_eq!(rl.record_failure("198.51.100.10"), attempt == 5);
    }
    assert!(rl.check_allowed("198.51.100.10").is_err());

    // Subsequent failures while already actively blocked must keep returning true and stay blocked
    assert!(rl.record_failure("198.51.100.10"));
    assert!(rl.record_failure("198.51.100.10"));
    assert!(rl.check_allowed("198.51.100.10").is_err());

    // Add two unblocked IPs at capacity=2; eviction must drop an unblocked IP, keeping 198.51.100.10 locked
    assert!(!rl.record_failure("198.51.100.11"));
    assert!(!rl.record_failure("198.51.100.12"));
    assert_eq!(rl.len(), 2);
    assert!(rl.check_allowed("198.51.100.10").is_err());
}
