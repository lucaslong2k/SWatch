use axum::{
    body::Body,
    extract::{Path, Query, State, WebSocketUpgrade},
    http::{StatusCode, header},
    response::Response,
};

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::utils::api_response::AppError;

use super::backchannel_ws_handler::handle_backchannel_ws;
use super::live_fmp4_http_handler::{LiveMp4Query, handle_live_fmp4_http};
use super::ll_hls_service::{
    build_playlist_from_buffer, get_or_start_hls_buffer, read_hls_init, read_hls_segment,
};
use super::mse_ws_handler::{StreamQuery, handle_mse_websocket};
use super::pcm_audio_ws::handle_audio_pcm_websocket;
use super::snapshot_service::fetch_camera_snapshot;
use super::whep_go2rtc_proxy::{handle_whep_delete, handle_whep_offer};

pub async fn route_mse_ws(
    state: State<AppState>,
    path: Path<i64>,
    query: Query<StreamQuery>,
    auth: AuthUser,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    handle_mse_websocket(state, path, query, auth, ws).await
}

pub async fn route_audio_pcm_ws(
    state: State<AppState>,
    path: Path<i64>,
    query: Query<StreamQuery>,
    auth: AuthUser,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    handle_audio_pcm_websocket(state, path, query, auth, ws).await
}

pub async fn route_whep_offer(
    state: State<AppState>,
    path: Path<i64>,
    query: Query<StreamQuery>,
    auth: AuthUser,
    body: String,
) -> Result<Response, AppError> {
    handle_whep_offer(state, path, query, auth, body).await
}

pub async fn route_whep_delete(
    state: State<AppState>,
    path: Path<(i64, String)>,
    auth: AuthUser,
) -> Result<Response, AppError> {
    handle_whep_delete(state, path, auth).await
}

pub async fn route_backchannel_ws(
    state: State<AppState>,
    path: Path<i64>,
    auth: AuthUser,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    handle_backchannel_ws(state, path, auth, ws).await
}

pub async fn route_live_fmp4_mp4(
    state: State<AppState>,
    path: Path<i64>,
    query: Query<LiveMp4Query>,
    auth: AuthUser,
) -> Result<Response, AppError> {
    handle_live_fmp4_http(state, path, query, auth).await
}

pub async fn handle_hls_playlist(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<StreamQuery>,
    auth: AuthUser,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewLive)?;
    let stream_req = query.stream.as_deref().unwrap_or("main");
    let (buf, kind) = get_or_start_hls_buffer(&state, camera_id, stream_req).await?;
    let m3u8 = build_playlist_from_buffer(&buf, &kind)?;
    Ok(binary_response(
        m3u8.into_bytes(),
        "application/vnd.apple.mpegurl",
        "no-store",
    ))
}

pub async fn handle_hls_init_segment(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<StreamQuery>,
    auth: AuthUser,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewLive)?;
    let stream_req = query.stream.as_deref().unwrap_or("main");
    let (buf, _) = get_or_start_hls_buffer(&state, camera_id, stream_req).await?;
    let init = read_hls_init(&buf)?;
    Ok(binary_response(init.to_vec(), "video/mp4", "no-store"))
}

pub async fn handle_hls_media_segment(
    State(state): State<AppState>,
    Path((camera_id, segment_name)): Path<(i64, String)>,
    Query(query): Query<StreamQuery>,
    auth: AuthUser,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewLive)?;
    if !segment_name.starts_with("seg_")
        || !segment_name.ends_with(".m4s")
        || segment_name.contains('/')
        || segment_name.contains("..")
    {
        return Err(AppError::BadRequest(
            "Tên phân đoạn HLS không hợp lệ".into(),
        ));
    }
    let stream_req = query.stream.as_deref().unwrap_or("main");
    let (buf, _) = get_or_start_hls_buffer(&state, camera_id, stream_req).await?;
    let bytes = read_hls_segment(&buf, &segment_name)?;
    Ok(binary_response(
        bytes.to_vec(),
        "video/iso.segment",
        "no-store",
    ))
}

pub async fn handle_camera_snapshot(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    auth: AuthUser,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewLive)?;
    let jpeg = fetch_camera_snapshot(&state, camera_id).await?;
    Ok(binary_response(
        jpeg.to_vec(),
        "image/jpeg",
        "public, max-age=1",
    ))
}

fn binary_response(bytes: Vec<u8>, content_type: &str, cache_control: &str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}
