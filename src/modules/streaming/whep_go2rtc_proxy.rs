use std::time::Duration;

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::Response,
};
use rusqlite::OptionalExtension;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::modules::ingest::go2rtc_bridge::{
    go2rtc_stream_name_for_kind, inject_rtsp_credentials, load_enabled_go2rtc_config,
    proxy_go2rtc_whep_delete, proxy_go2rtc_whep_offer, register_camera_stream_named,
};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{decrypt_secret, redact_url_credentials};
use crate::utils::time_formatter::unix_now_ms;

use super::mse_ws_handler::StreamQuery;

pub const GO2RTC_WHEP_SESSION_TTL: Duration = Duration::from_secs(3600);

pub struct WhepSessionEntry {
    pub session_id: String,
    pub camera_id: i64,
    pub stream_kind: String,
    pub created_at_ms: i64,
    pub upstream_delete_url: Option<String>,
    pub upstream_timeout_ms: u64,
    stop_tx: watch::Sender<bool>,
    task_handle: Option<JoinHandle<()>>,
}

impl WhepSessionEntry {
    pub async fn terminate(mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(handle) = self.task_handle.take() {
            let _ = handle.await;
        }
        if let Some(ref del_url) = self.upstream_delete_url {
            let _ = proxy_go2rtc_whep_delete(del_url, self.upstream_timeout_ms).await;
        }
    }
}

fn validate_sdp_offer(sdp: &str) -> Result<(), AppError> {
    let trimmed = sdp.trim();
    if trimmed.is_empty() || !trimmed.contains("v=0") {
        return Err(AppError::BadRequest(
            "SDP Offer WebRTC không hợp lệ (thiếu v=0)".into(),
        ));
    }
    let has_video = trimmed
        .lines()
        .any(|line| line.trim().starts_with("m=video"));
    if !has_video {
        return Err(AppError::BadRequest(
            "SDP Offer phải chứa media track video (m=video)".into(),
        ));
    }
    Ok(())
}

pub async fn handle_whep_offer(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<StreamQuery>,
    auth: AuthUser,
    body: String,
) -> Result<Response, AppError> {
    let stream_req = query.stream.as_deref().unwrap_or("sub");
    handle_whep_offer_with_ttl(
        &state,
        camera_id,
        stream_req,
        &auth,
        &body,
        GO2RTC_WHEP_SESSION_TTL,
    )
    .await
}

pub async fn handle_whep_offer_with_ttl(
    state: &AppState,
    camera_id: i64,
    stream_req: &str,
    auth: &AuthUser,
    body: &str,
    session_ttl: Duration,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, auth, camera_id, CameraAction::ViewLive)?;
    validate_sdp_offer(body)?;

    let Some(go2rtc_cfg) = load_enabled_go2rtc_config(&state.pool, &state.master_enc_key)? else {
        return Err(AppError::ServiceUnavailable(
            "WebRTC (WHEP) không khả dụng vì plugin go2rtc chưa được bật. Hãy bật plugin go2rtc trong mục Tiện ích mở rộng hoặc dùng chế độ MSE.".into(),
        ));
    };

    let cam_row: Option<(String, String, String, Option<String>, String, String)> =
        state.pool.read(|conn| {
            conn.query_row(
                "SELECT ingest_engine, record_stream, main_rtsp_url, sub_rtsp_url, username, password_enc \
                 FROM cameras WHERE id = ?1",
                rusqlite::params![camera_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(AppError::from)
        })?;

    let Some((ingest_engine, record_stream, main_rtsp_url, sub_rtsp_url, username, password_enc)) =
        cam_row
    else {
        return Err(AppError::NotFound(format!("Camera #{camera_id} not found")));
    };

    let wants_sub = stream_req.eq_ignore_ascii_case("sub");
    let sub_blocked = state
        .sub_coord(camera_id)
        .sub_unavailable_until_ms
        .load(portable_atomic::Ordering::Relaxed)
        > unix_now_ms();
    let (effective_kind, chosen_url) = if wants_sub
        && !sub_blocked
        && let Some(ref sub_url) = sub_rtsp_url
        && !sub_url.trim().is_empty()
    {
        ("sub", sub_url.as_str())
    } else {
        ("main", main_rtsp_url.as_str())
    };

    let stream_name = go2rtc_stream_name_for_kind(camera_id, effective_kind, &record_stream);
    let password = decrypt_secret(&state.master_enc_key, &password_enc).unwrap_or_default();
    let upstream_src = inject_rtsp_credentials(chosen_url, &username, &password);

    if let Err(err) = register_camera_stream_named(&go2rtc_cfg, &stream_name, &upstream_src).await {
        if ingest_engine == "go2rtc" && effective_kind == record_stream {
            tracing::debug!(
                "Camera #{} go2rtc stream registration warning before WHEP (proceeding): {}",
                camera_id,
                redact_url_credentials(&err.to_string())
            );
        } else {
            return Err(err);
        }
    }

    let (answer_sdp, upstream_delete_url) =
        proxy_go2rtc_whep_offer(&go2rtc_cfg, &stream_name, body).await?;

    let session_id = Uuid::new_v4().to_string();
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let sessions_bg = state.whep_sessions.clone();
    let sid_bg = session_id.clone();
    let ttl_handle = tokio::spawn(async move {
        tokio::select! {
            _ = stop_rx.changed() => {}
            _ = tokio::time::sleep(session_ttl) => {
                sessions_bg.lock().await.remove(&sid_bg);
            }
        }
    });

    let entry = WhepSessionEntry {
        session_id: session_id.clone(),
        camera_id,
        stream_kind: effective_kind.to_string(),
        created_at_ms: unix_now_ms(),
        upstream_delete_url,
        upstream_timeout_ms: go2rtc_cfg.timeout_ms,
        stop_tx,
        task_handle: Some(ttl_handle),
    };
    state
        .whep_sessions
        .lock()
        .await
        .insert(session_id.clone(), entry);

    let location = format!("/api/v1/streams/{camera_id}/whep/{session_id}");
    Response::builder()
        .status(StatusCode::CREATED)
        .header(header::CONTENT_TYPE, "application/sdp")
        .header(header::LOCATION, location)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-SWatch-WHEP-Mode", "go2rtc")
        .body(Body::from(answer_sdp))
        .map_err(|e| AppError::Internal(format!("Lỗi dựng phản hồi WHEP go2rtc: {e}")))
}

pub async fn handle_whep_delete(
    State(state): State<AppState>,
    Path((camera_id, session_id)): Path<(i64, String)>,
    auth: AuthUser,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewLive)?;
    let removed = state.whep_sessions.lock().await.remove(&session_id);
    if let Some(entry) = removed {
        if entry.camera_id != camera_id {
            state
                .whep_sessions
                .lock()
                .await
                .insert(session_id, entry);
            return Err(AppError::Forbidden(
                "Phiên WHEP không thuộc camera được yêu cầu".into(),
            ));
        }
        entry.terminate().await;
    }
    Ok(Response::builder()
        .status(StatusCode::OK)
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty())))
}
