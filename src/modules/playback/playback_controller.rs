use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::middlewares::trusted_proxy_extractor::ClientContext;
use crate::utils::api_response::AppError;

use super::fragment_stream_splicer::PlaybackAudioPolicy;
use super::pcm_wav_splicer::build_pcm_wav_audio_response;
use super::share_service::{
    CreateShareLinkRequest, PublicShareMetadata, create_share_link, increment_share_view_count,
    list_share_links, resolve_active_share_link, resolve_share_link_with_mode, revoke_share_link,
    share_cookie_name, unlock_share_link_with_password, verify_share_unlocked,
};
use super::standard_mp4_muxer::build_standard_mp4_response;
use super::timeline_service::{TimelineQuery, get_camera_timeline};
use super::virtual_mp4_splicer::build_playback_or_export_response_with_options;

#[derive(Debug, Deserialize)]
pub struct PlaybackRangeQuery {
    #[serde(alias = "from_ms")]
    pub from: i64,
    #[serde(alias = "to_ms")]
    pub to: i64,
    pub stream: Option<String>,
    pub mse: Option<u8>,
    pub audio: Option<String>,
    pub format: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PublicShareMediaQuery {
    pub unlock: Option<String>,
    pub mse: Option<u8>,
    pub audio: Option<String>,
    pub format: Option<String>,
}

fn wants_standard_mp4(format: Option<&str>) -> bool {
    matches!(
        format.map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("mp4") | Some("standard")
    )
}

fn resolve_audio_policy(
    mse: Option<u8>,
    audio: Option<&str>,
    default_mse: u8,
) -> PlaybackAudioPolicy {
    match audio.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("strip") | Some("none") | Some("0") => return PlaybackAudioPolicy::StripAudio,
        Some("original") | Some("raw") => return PlaybackAudioPolicy::Original,
        Some("flac") | Some("compat") => return PlaybackAudioPolicy::BrowserFlac,
        _ => {}
    }
    match mse.unwrap_or(default_mse) {
        0 => PlaybackAudioPolicy::Original,
        2 => PlaybackAudioPolicy::StripAudio,
        _ => PlaybackAudioPolicy::BrowserFlac,
    }
}

fn is_initial_range_request(headers: &HeaderMap) -> bool {
    match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        None => true,
        Some(raw) => raw.trim().starts_with("bytes=0-"),
    }
}

#[derive(Debug, Deserialize)]
pub struct UnlockShareBody {
    pub password: String,
}

pub async fn handle_get_timeline(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<TimelineQuery>,
    auth: AuthUser,
) -> Result<Json<Value>, AppError> {
    let data = get_camera_timeline(&state, &auth, camera_id, &query).await?;
    Ok(Json(serde_json::to_value(data).unwrap_or_default()))
}

pub async fn handle_stream_playback_mp4(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<PlaybackRangeQuery>,
    headers: HeaderMap,
    auth: AuthUser,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewPlayback)?;
    let audio_policy = resolve_audio_policy(query.mse, query.audio.as_deref(), 1);
    build_playback_or_export_response_with_options(
        &state,
        camera_id,
        query.from,
        query.to,
        query.stream.as_deref(),
        audio_policy,
        false,
        Some(&headers),
    )
    .await
}

pub async fn handle_stream_playback_audio_wav(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<PlaybackRangeQuery>,
    headers: HeaderMap,
    auth: AuthUser,
) -> Result<Response, AppError> {
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::ViewPlayback)?;
    build_pcm_wav_audio_response(
        &state,
        camera_id,
        query.from,
        query.to,
        query.stream.as_deref(),
        Some(&headers),
    )
    .await
}

pub async fn handle_export_mp4(
    State(state): State<AppState>,
    Path(camera_id): Path<i64>,
    Query(query): Query<PlaybackRangeQuery>,
    headers: HeaderMap,
    auth: AuthUser,
) -> Result<Response, AppError> {
    let _export_guard = crate::modules::system::update_apply_gate::ActiveTaskGuard::acquire(
        state.active_export_or_upload_tasks.clone(),
    );
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::Export)?;
    if wants_standard_mp4(query.format.as_deref()) {
        let audio_policy = resolve_audio_policy(query.mse, query.audio.as_deref(), 1);
        return build_standard_mp4_response(
            &state,
            camera_id,
            query.from,
            query.to,
            query.stream.as_deref(),
            audio_policy,
            true,
            Some(&headers),
        )
        .await;
    }
    let audio_policy = resolve_audio_policy(query.mse, query.audio.as_deref(), 0);
    build_playback_or_export_response_with_options(
        &state,
        camera_id,
        query.from,
        query.to,
        query.stream.as_deref(),
        audio_policy,
        true,
        Some(&headers),
    )
    .await
}

pub async fn handle_create_share_link(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<CreateShareLinkRequest>,
) -> Result<Json<Value>, AppError> {
    let ip = auth.client_ip.clone();
    let created = create_share_link(&state, &auth, &body, &ip).await?;
    Ok(Json(serde_json::to_value(created).unwrap_or_default()))
}

pub async fn handle_list_share_links(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Value>, AppError> {
    let items = list_share_links(&state, &auth)?;
    Ok(Json(json!({ "items": items })))
}

pub async fn handle_revoke_share_link(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let ip = auth.client_ip.clone();
    revoke_share_link(&state, &auth, id, &ip).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn handle_public_share_info(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<PublicShareMediaQuery>,
    headers: HeaderMap,
) -> Result<Json<PublicShareMetadata>, AppError> {
    let link = resolve_active_share_link(&state, &token)?;
    let unlocked = verify_share_unlocked(&state, &link, &headers, query.unlock.as_deref());
    Ok(Json(PublicShareMetadata {
        camera_id: link.camera_id,
        camera_name: link.camera_name,
        start_time_ms: link.start_time_ms,
        end_time_ms: link.end_time_ms,
        expires_at: link.expires_at,
        requires_password: link.password_hash.is_some(),
        unlocked,
        view_count: link.view_count,
        max_views: link.max_views,
    }))
}

pub async fn handle_public_share_unlock(
    State(state): State<AppState>,
    Path(token): Path<String>,
    ctx: ClientContext,
    Json(body): Json<UnlockShareBody>,
) -> Result<(HeaderMap, Json<Value>), AppError> {
    let (link, jwt) =
        unlock_share_link_with_password(&state, &token, &body.password, &ctx.client_ip).await?;
    let secure_flag = if ctx.proto == "https" { "; Secure" } else { "" };
    let cookie_val = format!(
        "{}={}; Path=/api/v1/public/share; HttpOnly; SameSite=Lax; Max-Age=3600{secure_flag}",
        share_cookie_name(link.id),
        jwt
    );
    let mut resp_headers = HeaderMap::new();
    if let Ok(hv) = HeaderValue::from_str(&cookie_val) {
        resp_headers.insert(header::SET_COOKIE, hv);
    }
    Ok((
        resp_headers,
        Json(json!({
            "ok": true,
            "unlock_token": jwt,
        })),
    ))
}

pub async fn handle_public_share_video(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<PublicShareMediaQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let is_initial = is_initial_range_request(&headers);
    let link = resolve_share_link_with_mode(&state, &token, !is_initial)?;
    if !verify_share_unlocked(&state, &link, &headers, query.unlock.as_deref()) {
        return Err(AppError::Unauthorized(
            "Liên kết chia sẻ yêu cầu mật khẩu hợp lệ".into(),
        ));
    }
    if is_initial {
        increment_share_view_count(&state, link.id).await?;
    }
    let audio_policy = resolve_audio_policy(query.mse, query.audio.as_deref(), 1);
    build_playback_or_export_response_with_options(
        &state,
        link.camera_id,
        link.start_time_ms,
        link.end_time_ms,
        None,
        audio_policy,
        false,
        Some(&headers),
    )
    .await
}

pub async fn handle_public_share_audio_wav(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<PublicShareMediaQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let link = resolve_share_link_with_mode(&state, &token, true)?;
    if !verify_share_unlocked(&state, &link, &headers, query.unlock.as_deref()) {
        return Err(AppError::Unauthorized(
            "Liên kết chia sẻ yêu cầu mật khẩu hợp lệ".into(),
        ));
    }
    build_pcm_wav_audio_response(
        &state,
        link.camera_id,
        link.start_time_ms,
        link.end_time_ms,
        None,
        Some(&headers),
    )
    .await
}

pub async fn handle_public_share_download(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<PublicShareMediaQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let is_initial = is_initial_range_request(&headers);
    let link = resolve_share_link_with_mode(&state, &token, !is_initial)?;
    if !verify_share_unlocked(&state, &link, &headers, query.unlock.as_deref()) {
        return Err(AppError::Unauthorized(
            "Liên kết chia sẻ yêu cầu mật khẩu hợp lệ".into(),
        ));
    }
    if is_initial {
        increment_share_view_count(&state, link.id).await?;
    }
    if wants_standard_mp4(query.format.as_deref()) {
        let audio_policy = resolve_audio_policy(query.mse, query.audio.as_deref(), 1);
        return build_standard_mp4_response(
            &state,
            link.camera_id,
            link.start_time_ms,
            link.end_time_ms,
            None,
            audio_policy,
            true,
            Some(&headers),
        )
        .await;
    }
    let audio_policy = resolve_audio_policy(query.mse, query.audio.as_deref(), 0);
    build_playback_or_export_response_with_options(
        &state,
        link.camera_id,
        link.start_time_ms,
        link.end_time_ms,
        None,
        audio_policy,
        true,
        Some(&headers),
    )
    .await
}
