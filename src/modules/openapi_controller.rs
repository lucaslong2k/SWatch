use axum::Json;
use serde_json::{Value, json};

pub async fn get_openapi_spec() -> Json<Value> {
    let mut paths = serde_json::Map::new();
    let auth_paths = json!({
        "/health": { "get": { "summary": "Lightweight unauthenticated health probe for post-update verification" } },
        "/openapi.json": { "get": { "summary": "OpenAPI 3.1 Specification" } },
        "/auth/login": { "post": { "summary": "Login with username/password" } },
        "/auth/refresh": { "post": { "summary": "Refresh authenticated session JWT token" } },
        "/auth/logout": { "post": { "summary": "Logout and clear session cookie" } },
        "/auth/me": { "get": { "summary": "Current user identity and camera permissions" } },
        "/auth/stream-ticket": { "post": { "summary": "Issue short-lived 30s single-use stream/WebSocket access ticket (?ticket=)" } },
        "/auth/change-password": { "post": { "summary": "Change authenticated user's own password and issue fresh JWT" } },
        "/users": {
            "get": { "summary": "List users (Admin)" },
            "post": { "summary": "Create user (Admin)" }
        },
        "/users/{id}": {
            "put": { "summary": "Update user (Admin)" },
            "delete": { "summary": "Delete user (Admin)" }
        },
        "/api-keys": {
            "get": { "summary": "List API keys (Admin)" },
            "post": { "summary": "Create API key (Admin)" }
        },
        "/api-keys/{id}": { "delete": { "summary": "Revoke API key (Admin)" } },
        "/camera-permissions": {
            "get": { "summary": "Get Per-Camera RBAC permissions" },
            "put": { "summary": "Update Per-Camera RBAC permissions" }
        }
    });
    let base_paths = json!({
        "/discovery/scan": { "post": { "summary": "Tier 1 LAN scan (WS-Discovery + TCP ports + ARP OUI)" } },
        "/discovery/probe": { "post": { "summary": "Tier 2 ONVIF SOAP probe & Tier 3 25+ Brand RTSP fallback" } },
        "/discovery/test-onvif-events": { "post": { "summary": "Test ONVIF PullPoint Events availability before adding camera" } },
        "/cameras": {
            "get": { "summary": "List permitted cameras with live ingest stats" },
            "post": { "summary": "Add camera and start single-ingest worker" }
        },
        "/cameras/{id}": {
            "get": { "summary": "Get camera detail" },
            "put": { "summary": "Update camera configuration" },
            "delete": { "summary": "Delete camera and stop worker" }
        },
        "/cameras/{id}/schedule": { "put": { "summary": "Update record_mode and record_schedule_json" } },
        "/cameras/{id}/sync-time": { "post": { "summary": "Trigger ONVIF SetSystemDateAndTime UTC sync" } },
        "/cameras/{id}/test-onvif-events": { "post": { "summary": "Test ONVIF PullPoint Events support on configured camera" } },
        "/recordings/segments": { "get": { "summary": "List recorded Micro-fMP4 segments (completed/recovered/in_progress)" } },
        "/recordings/segments/{id}/download": { "get": { "summary": "Stream .mp4 segment via Async Streaming I/O (HTTP Range)" } },
        "/recordings/segments/{id}/pin": { "post": { "summary": "Pin/unpin segment to protect from FIFO pruning" } },
        "/recordings/segments/{id}": { "delete": { "summary": "Delete segment file and metadata" } },
        "/storage/browse": {
            "get": {
                "summary": "Browse suggested storage disks and folders with path-traversal/system-dir blocklist (Admin)",
                "parameters": [
                    { "name": "path", "in": "query", "schema": { "type": "string" } }
                ]
            }
        },
        "/storage/volumes": {
            "get": { "summary": "List storage volumes with OS Disk Safety Floor metrics" },
            "post": { "summary": "Add storage volume (returns 403 STORAGE_PERMISSION_REQUIRED with grant_command if unwritable) and write .swatch_volume_meta" }
        },
        "/storage/volumes/{id}": {
            "put": { "summary": "Update volume Safety Floor and retention settings" },
            "delete": { "summary": "Remove storage volume" }
        },
        "/storage/volumes/{id}/default": {
            "put": {
                "summary": "Set default storage volume and optionally migrate existing cameras (apply_to_existing_cameras)"
            }
        },
        "/storage/volumes/{id}/prune": { "post": { "summary": "Trigger Safety Floor / retention pruning" } },
        "/system/info": { "get": { "summary": "Version, api_version (v1), runtime environment & host summary" } },
        "/system/overview": { "get": { "summary": "Host hardware profile, version, api_version, camera summary, and storage volumes" } },
        "/system/config-backup": { "get": { "summary": "Export 1-click JSON configuration backup" } },
        "/system/config-restore": { "post": { "summary": "Validate and restore JSON configuration atomically" } },
        "/settings": {
            "get": { "summary": "Get global settings including trusted_proxies and prerecord bounds" },
            "put": { "summary": "Update global settings" }
        },
        "/system/update/status": { "get": { "summary": "Get Auto-Updater version, environment & confirmation status (Admin)" } },
        "/system/update/check": { "post": { "summary": "Trigger immediate manifest check for new SWatch releases (Admin)" } },
        "/system/update/apply": { "post": { "summary": "Confirm and apply pending SWatch binary update with SHA-256 & DB backup (Admin)" } },
        "/system/update/settings": { "put": { "summary": "Configure Auto-Updater policy, interval and maintenance window (Admin)" } },
        "/audit-logs": { "get": { "summary": "Query audit logs with filtering and pagination" } }
    });
    let phase2_paths = json!({
        "/streams/{id}/mse": { "get": { "summary": "WebSocket fMP4 MSE 1-to-N live video stream (G.711 stripped)" } },
        "/streams/{id}/audio-pcm": { "get": { "summary": "WebSocket decoded 8kHz PCM16 audio for G.711 cameras" } },
        "/streams/{id}/hls/index.m3u8": { "get": { "summary": "Low-latency fMP4 HLS playlist" } },
        "/streams/{id}/hls/init.mp4": { "get": { "summary": "Low-latency fMP4 HLS initialization segment" } },
        "/streams/{id}/hls/{segment}": { "get": { "summary": "Low-latency fMP4 HLS media segment (.m4s)" } },
        "/streams/{id}/snapshot.jpg": { "get": { "summary": "Cached single-flight privacy-masked JPEG snapshot proxy" } },
        "/events": { "get": { "summary": "List ONVIF/Motion/AI events with camera/severity filtering" } },
        "/events/{id}/pin": { "post": { "summary": "Pin event and associated recording segment" } },
        "/ws/events": { "get": { "summary": "Real-time RBAC-filtered SystemEvent WebSocket stream" } },
        "/recordings/{id}/timeline": { "get": { "summary": "Query 24h timeline bands and events via covering index" } },
        "/recordings/{id}/play.mp4": { "get": { "summary": "Stream spliced fMP4 playback (remuxes G.711 -> lossless fLaC by default; ?audio=strip|original|flac)" } },
        "/recordings/{id}/audio.wav": { "get": { "summary": "Synchronized RIFF/WAVE PCM16LE fallback audio for G.711 recordings (legacy WebKit/Safari)" } },
        "/recordings/{id}/export.mp4": { "get": { "summary": "Instant zero-transcode clip download (?format=fmp4 default or ?format=mp4 standard unfragmented MP4)" } },
        "/share": {
            "get": { "summary": "List active temporary share links" },
            "post": { "summary": "Create temporary share link" }
        },
        "/share/{id}": { "delete": { "summary": "Revoke temporary share link" } },
        "/public/share/{token}": { "get": { "summary": "Inspect public share link metadata" } },
        "/public/share/{token}/unlock": { "post": { "summary": "Unlock password-protected public share link" } },
        "/public/share/{token}/video.mp4": { "get": { "summary": "Stream shared clip scoped strictly to share window" } },
        "/public/share/{token}/audio.wav": { "get": { "summary": "Synchronized PCM16LE WAV fallback audio for shared G.711 clip" } },
        "/public/share/{token}/download": { "get": { "summary": "Download shared clip (?format=fmp4 or ?format=mp4 standard MP4)" } }
    });
    let phase3_paths = json!({
        "/health/hardware": { "get": { "summary": "Live AC/Battery power, CPU thermal & S.M.A.R.T disk health" } },
        "/health/history": { "get": { "summary": "Time-series system_health telemetry history" } },
        "/health/smart-scan": { "post": { "summary": "Trigger on-demand S.M.A.R.T disk scan (Admin)" } },
        "/cameras/{id}/zones": {
            "get": { "summary": "List detection/motion_mask/privacy_mask zones for camera" },
            "post": { "summary": "Create normalized polygon zone or mask" }
        },
        "/zones/{zone_id}": {
            "put": { "summary": "Update polygon zone or mask" },
            "delete": { "summary": "Delete polygon zone or mask" }
        },
        "/cameras/{id}/ptz/move": { "post": { "summary": "ONVIF PTZ ContinuousMove with server auto-stop failsafe" } },
        "/cameras/{id}/ptz/stop": { "post": { "summary": "ONVIF PTZ Stop" } },
        "/cameras/{id}/ptz/presets": {
            "get": { "summary": "List ONVIF PTZ presets" },
            "post": { "summary": "Save current camera view as ONVIF PTZ preset" }
        },
        "/cameras/{id}/ptz/presets/{token}": { "delete": { "summary": "Remove ONVIF PTZ preset" } },
        "/cameras/{id}/ptz/goto": { "post": { "summary": "Move ONVIF PTZ camera to saved preset" } },
        "/system/alert-mode": {
            "get": { "summary": "Get global Home/Away/Night alert mode and Snooze countdown" },
            "put": { "summary": "Set global alert mode (home|away|night)" }
        },
        "/system/alerts/snooze": { "post": { "summary": "Enable or cancel 1-tap global alert Snooze" } }
    });
    let phase4_paths = json!({
        "/plugins": {
            "get": { "summary": "List configured external AI and S3/R2 plugins (secrets masked)" },
            "post": { "summary": "Register an external AI or S3/R2 offsite plugin (Admin)" }
        },
        "/plugins/{id}": {
            "put": { "summary": "Update external plugin configuration (preserves masked secrets)" },
            "delete": { "summary": "Delete external plugin (Admin)" }
        },
        "/plugins/{id}/test": { "post": { "summary": "1-tap health/HeadBucket connectivity check" } },
        "/notifications/channels": {
            "get": { "summary": "List notification channels (Telegram, Zalo Bot/OA/Bridge, Discord, Webhook)" },
            "post": { "summary": "Create notification channel (Operator/Admin)" }
        },
        "/notifications/channels/{id}": {
            "put": { "summary": "Update notification channel (Operator/Admin)" },
            "delete": { "summary": "Delete notification channel (Operator/Admin)" }
        },
        "/notifications/channels/{id}/test": { "post": { "summary": "Send 1-tap test alert to channel" } },
        "/notifications/rules": {
            "get": { "summary": "List contextual alert rules (Home/Away/Night, zones, AI labels, offsite sync)" },
            "post": { "summary": "Create contextual alert rule (Operator/Admin)" }
        },
        "/notifications/rules/{id}": {
            "put": { "summary": "Update alert rule (Operator/Admin)" },
            "delete": { "summary": "Delete alert rule (Operator/Admin)" }
        },
        "/events/{id}/thumbnail.jpg": { "get": { "summary": "Fetch privacy-masked JPEG thumbnail for AI/camera event" } },
        "/events/{id}/retry-offsite": { "post": { "summary": "Retry S3/R2 offsite upload for event evidence" } }
    });
    let phase5_paths = json!({
        "/streams/{id}/whep": { "post": { "summary": "WebRTC WHEP offer/answer proxied through go2rtc sidecar (201 Created, or 503 when go2rtc is disabled)" } },
        "/streams/{id}/whep/{session_id}": { "delete": { "summary": "Close proxied go2rtc WebRTC WHEP session" } },
        "/streams/{id}/backchannel": { "get": { "summary": "WebSocket two-way audio backchannel (PCM16 -> G.711, 1 speaker lock)" } },
        "/streams/{id}/live.mp4": {
            "get": {
                "summary": "Native client HTTP chunked fMP4 live stream preserving original audio (G.711/AAC/Opus; ?audio=0 disables audio; ?mse=1 strips raw G.711)",
                "parameters": [
                    { "name": "stream", "in": "query", "schema": { "type": "string", "enum": ["sub", "main"], "default": "sub" } },
                    { "name": "audio", "in": "query", "schema": { "type": "string", "enum": ["1", "0"], "default": "1" } },
                    { "name": "mse", "in": "query", "schema": { "type": "integer", "enum": [0, 1], "default": 0 } }
                ],
                "responses": {
                    "200": {
                        "description": "Chunked fMP4 stream",
                        "headers": {
                            "X-SWatch-Stream-Target": { "schema": { "type": "string" }, "description": "native-player" },
                            "X-SWatch-G711-Stripped": { "schema": { "type": "string", "enum": ["0", "1"] }, "description": "1 when ?mse=1 stripped raw G.711 audio" }
                        }
                    }
                }
            }
        }
    });
    if let Value::Object(m) = auth_paths {
        paths.extend(m);
    }
    if let Value::Object(m) = base_paths {
        paths.extend(m);
    }
    if let Value::Object(m) = phase2_paths {
        paths.extend(m);
    }
    if let Value::Object(m) = phase3_paths {
        paths.extend(m);
    }
    if let Value::Object(m) = phase4_paths {
        paths.extend(m);
    }
    if let Value::Object(m) = phase5_paths {
        paths.extend(m);
    }

    Json(json!({
        "openapi": "3.1.0",
        "info": {
            "title": "SWatch NVR Core API",
            "version": env!("CARGO_PKG_VERSION"),
            "x-api-freeze": "v1",
            "x-openapi-revision": "1.8.0",
            "description": concat!("Self-hosted Zero-Transcode NVR/VMS v", env!("CARGO_PKG_VERSION"), " (Phase 1–5: Single-Ingest Micro-fMP4, Lossless G.711->FLAC Playback, Native /live.mp4, Multi-Disk Watchdog, External AI/S3 Offsite with mfra Seek Index, WebRTC WHEP, ONVIF Backchannel & MQTT Home Assistant)")
        },
        "servers": [{ "url": "/api/v1" }],
        "components": {
            "securitySchemes": {
                "bearerAuth": { "type": "http", "scheme": "bearer", "bearerFormat": "JWT" },
                "apiKeyAuth": { "type": "apiKey", "in": "header", "name": "X-API-Key" }
            }
        },
        "paths": Value::Object(paths)
    }))
}
