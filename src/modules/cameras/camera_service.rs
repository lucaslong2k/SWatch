use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::future::join_all;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::app_state::AppState;
use crate::config::app_config::{get_setting, read_system_settings};
use crate::events::system_event::SystemEvent;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, permitted_camera_ids};
use crate::modules::ingest::camera_ingest_worker::rtsp_udp_learned_setting_key;
use crate::modules::ingest::media_hub::{CameraRuntimeStats, CameraWorkerConfig, MediaHub};
use crate::modules::storage::micro_fmp4_writer::{WriterCameraConfig, WriterVolumeConfig};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::{decrypt_secret, encrypt_secret};
use crate::utils::ssrf_guard::{format_url_host, validate_probe_host, validate_probe_url};
use crate::utils::time_formatter::unix_now_ms;

use super::onvif_event_listener::{OnvifEventsTestResultDto, test_onvif_pullpoint_support};
use super::onvif_time_sync::sync_camera_time_onvif;

#[derive(Debug, Serialize)]
pub struct CameraDto {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub ip_address: String,
    pub onvif_port: i64,
    pub rtsp_port: i64,
    pub brand: String,
    pub model: String,
    pub username: String,
    pub ingest_engine: String,
    pub main_rtsp_url: String,
    pub sub_rtsp_url: Option<String>,
    pub snapshot_url: Option<String>,
    pub onvif_xaddr: Option<String>,
    pub ptz_xaddr: Option<String>,
    pub events_xaddr: Option<String>,
    pub onvif_events_enabled: bool,
    pub sync_time_onvif: bool,
    pub rtsp_transport: String,
    pub record_mode: String,
    pub record_schedule_json: String,
    pub record_stream: String,
    pub detect_source: String,
    pub pre_record_secs: i64,
    pub post_record_secs: i64,
    pub storage_volume_id: i64,
    pub rotate_offset_sec: i64,
    pub has_ptz: bool,
    pub has_audio: bool,
    pub has_two_way_audio: bool,
    pub enabled: bool,
    pub status: String,
    pub last_time_sync_at: Option<i64>,
    pub created_at: i64,
    pub runtime: Option<CameraRuntimeStats>,
}

#[derive(Debug, Deserialize)]
pub struct CreateCameraRequest {
    pub name: String,
    pub ip_address: String,
    pub onvif_port: Option<i64>,
    pub rtsp_port: Option<i64>,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub ingest_engine: Option<String>,
    pub main_rtsp_url: String,
    pub sub_rtsp_url: Option<String>,
    pub snapshot_url: Option<String>,
    pub onvif_xaddr: Option<String>,
    pub ptz_xaddr: Option<String>,
    pub events_xaddr: Option<String>,
    pub onvif_events_enabled: Option<bool>,
    pub sync_time_onvif: Option<bool>,
    pub rtsp_transport: Option<String>,
    pub record_mode: Option<String>,
    pub record_schedule_json: Option<String>,
    pub record_stream: Option<String>,
    pub detect_source: Option<String>,
    pub storage_volume_id: Option<i64>,
    pub has_ptz: Option<bool>,
    pub has_audio: Option<bool>,
    pub has_two_way_audio: Option<bool>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateCameraRequest {
    pub name: Option<String>,
    pub ip_address: Option<String>,
    pub onvif_port: Option<i64>,
    pub rtsp_port: Option<i64>,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub ingest_engine: Option<String>,
    pub main_rtsp_url: Option<String>,
    pub sub_rtsp_url: Option<String>,
    pub snapshot_url: Option<String>,
    pub onvif_xaddr: Option<String>,
    pub ptz_xaddr: Option<String>,
    pub events_xaddr: Option<String>,
    pub onvif_events_enabled: Option<bool>,
    pub sync_time_onvif: Option<bool>,
    pub rtsp_transport: Option<String>,
    pub record_mode: Option<String>,
    pub record_schedule_json: Option<String>,
    pub record_stream: Option<String>,
    pub detect_source: Option<String>,
    pub storage_volume_id: Option<i64>,
    pub has_ptz: Option<bool>,
    pub has_audio: Option<bool>,
    pub has_two_way_audio: Option<bool>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateScheduleRequest {
    pub record_mode: String,
    pub record_schedule_json: String,
}

fn validate_camera_enums(
    ingest_engine: &str,
    rtsp_transport: &str,
    record_mode: &str,
    record_stream: &str,
) -> Result<(), AppError> {
    if !matches!(ingest_engine, "retina" | "ffmpeg_fallback" | "go2rtc") {
        return Err(AppError::BadRequest("ingest_engine không hợp lệ".into()));
    }
    if !matches!(rtsp_transport, "auto" | "tcp" | "udp") {
        return Err(AppError::BadRequest(
            "rtsp_transport phải là auto|tcp|udp".into(),
        ));
    }
    if !matches!(record_mode, "always" | "events_only" | "disabled") {
        return Err(AppError::BadRequest(
            "record_mode phải là always|events_only|disabled".into(),
        ));
    }
    if !matches!(record_stream, "main" | "sub") {
        return Err(AppError::BadRequest(
            "record_stream phải là main|sub".into(),
        ));
    }
    Ok(())
}

pub async fn list_cameras(state: &AppState, user: &AuthUser) -> Result<Vec<CameraDto>, AppError> {
    let permitted = permitted_camera_ids(&state.pool, user, CameraAction::ViewLive)?;
    let mut rows = state.pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, \
             ingest_engine, main_rtsp_url, sub_rtsp_url, snapshot_url, onvif_xaddr, ptz_xaddr, \
             events_xaddr, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, \
             record_stream, detect_source, pre_record_secs, post_record_secs, storage_volume_id, \
             rotate_offset_sec, has_ptz, has_audio, has_two_way_audio, enabled, status, \
             last_time_sync_at, created_at, onvif_events_enabled \
             FROM cameras ORDER BY id ASC",
        )?;
        let items = stmt
            .query_map([], |r| {
                Ok(CameraDto {
                    id: r.get(0)?,
                    uuid: r.get(1)?,
                    name: r.get(2)?,
                    ip_address: r.get(3)?,
                    onvif_port: r.get(4)?,
                    rtsp_port: r.get(5)?,
                    brand: r.get(6)?,
                    model: r.get(7)?,
                    username: r.get(8)?,
                    ingest_engine: r.get(9)?,
                    main_rtsp_url: r.get(10)?,
                    sub_rtsp_url: r.get(11)?,
                    snapshot_url: r.get(12)?,
                    onvif_xaddr: r.get(13)?,
                    ptz_xaddr: r.get(14)?,
                    events_xaddr: r.get(15)?,
                    onvif_events_enabled: r.get::<_, i64>(33)? == 1,
                    sync_time_onvif: r.get::<_, i64>(16)? == 1,
                    rtsp_transport: r.get(17)?,
                    record_mode: r.get(18)?,
                    record_schedule_json: r.get(19)?,
                    record_stream: r.get(20)?,
                    detect_source: r.get(21)?,
                    pre_record_secs: r.get(22)?,
                    post_record_secs: r.get(23)?,
                    storage_volume_id: r.get(24)?,
                    rotate_offset_sec: r.get(25)?,
                    has_ptz: r.get::<_, i64>(26)? == 1,
                    has_audio: r.get::<_, i64>(27)? == 1,
                    has_two_way_audio: r.get::<_, i64>(28)? == 1,
                    enabled: r.get::<_, i64>(29)? == 1,
                    status: r.get(30)?,
                    last_time_sync_at: r.get(31)?,
                    created_at: r.get(32)?,
                    runtime: None,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(items)
    })?;

    if let Some(allowed_ids) = permitted {
        rows.retain(|c| allowed_ids.contains(&c.id));
    }

    let hubs = state.media_hubs.lock().await;
    for cam in &mut rows {
        if let Some(hub) = hubs.get(&cam.id) {
            let st = hub.stats();
            cam.status = st.status.clone();
            cam.runtime = Some(st);
        }
    }
    Ok(rows)
}

pub async fn get_camera_detail(state: &AppState, camera_id: i64) -> Result<CameraDto, AppError> {
    let mut cam = state.pool.read(|conn| {
        conn.query_row(
            "SELECT id, uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, \
             ingest_engine, main_rtsp_url, sub_rtsp_url, snapshot_url, onvif_xaddr, ptz_xaddr, \
             events_xaddr, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, \
             record_stream, detect_source, pre_record_secs, post_record_secs, storage_volume_id, \
             rotate_offset_sec, has_ptz, has_audio, has_two_way_audio, enabled, status, \
             last_time_sync_at, created_at, onvif_events_enabled \
             FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| {
                Ok(CameraDto {
                    id: r.get(0)?,
                    uuid: r.get(1)?,
                    name: r.get(2)?,
                    ip_address: r.get(3)?,
                    onvif_port: r.get(4)?,
                    rtsp_port: r.get(5)?,
                    brand: r.get(6)?,
                    model: r.get(7)?,
                    username: r.get(8)?,
                    ingest_engine: r.get(9)?,
                    main_rtsp_url: r.get(10)?,
                    sub_rtsp_url: r.get(11)?,
                    snapshot_url: r.get(12)?,
                    onvif_xaddr: r.get(13)?,
                    ptz_xaddr: r.get(14)?,
                    events_xaddr: r.get(15)?,
                    onvif_events_enabled: r.get::<_, i64>(33)? == 1,
                    sync_time_onvif: r.get::<_, i64>(16)? == 1,
                    rtsp_transport: r.get(17)?,
                    record_mode: r.get(18)?,
                    record_schedule_json: r.get(19)?,
                    record_stream: r.get(20)?,
                    detect_source: r.get(21)?,
                    pre_record_secs: r.get(22)?,
                    post_record_secs: r.get(23)?,
                    storage_volume_id: r.get(24)?,
                    rotate_offset_sec: r.get(25)?,
                    has_ptz: r.get::<_, i64>(26)? == 1,
                    has_audio: r.get::<_, i64>(27)? == 1,
                    has_two_way_audio: r.get::<_, i64>(28)? == 1,
                    enabled: r.get::<_, i64>(29)? == 1,
                    status: r.get(30)?,
                    last_time_sync_at: r.get(31)?,
                    created_at: r.get(32)?,
                    runtime: None,
                })
            },
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound("Không tìm thấy camera".into()))
    })?;
    let hubs = state.media_hubs.lock().await;
    if let Some(hub) = hubs.get(&cam.id) {
        let st = hub.stats();
        cam.status = st.status.clone();
        cam.runtime = Some(st);
    }
    Ok(cam)
}

pub async fn create_camera(
    state: &AppState,
    actor: &AuthUser,
    req: CreateCameraRequest,
) -> Result<CameraDto, AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::BadRequest(
            "Tên camera không được để trống".into(),
        ));
    }
    let ip_address = validate_probe_host(&req.ip_address)?;
    validate_probe_url(&req.main_rtsp_url)?;
    let sub_rtsp_url = req
        .sub_rtsp_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref sub) = sub_rtsp_url {
        validate_probe_url(sub)?;
    }
    let snapshot_url = req
        .snapshot_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref snap) = snapshot_url {
        validate_probe_url(snap)?;
    }
    let onvif_xaddr = req
        .onvif_xaddr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref ox) = onvif_xaddr {
        validate_probe_url(ox)?;
    }
    let ptz_xaddr = req
        .ptz_xaddr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref px) = ptz_xaddr {
        validate_probe_url(px)?;
    }
    let events_xaddr = req
        .events_xaddr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref ex) = events_xaddr {
        validate_probe_url(ex)?;
    }

    let ingest_engine = req.ingest_engine.unwrap_or_else(|| "retina".to_string());
    let rtsp_transport = req.rtsp_transport.unwrap_or_else(|| "auto".to_string());
    let record_mode = req.record_mode.unwrap_or_else(|| "always".to_string());
    let record_stream = req.record_stream.unwrap_or_else(|| "main".to_string());
    validate_camera_enums(
        &ingest_engine,
        &rtsp_transport,
        &record_mode,
        &record_stream,
    )?;
    if record_stream == "sub" && sub_rtsp_url.is_none() {
        return Err(AppError::BadRequest(
            "Không thể chọn ghi hình luồng phụ (sub) khi chưa cấu hình sub_rtsp_url".into(),
        ));
    }

    let schedule_json = req.record_schedule_json.unwrap_or_else(|| "{}".to_string());
    if serde_json::from_str::<serde_json::Value>(&schedule_json).is_err() {
        return Err(AppError::BadRequest(
            "record_schedule_json không phải JSON hợp lệ".into(),
        ));
    }

    let username = req.username.unwrap_or_default();
    let password_plain = req.password.unwrap_or_default();
    let password_enc = encrypt_secret(&state.master_enc_key, &password_plain)?;

    let volume_id = match req.storage_volume_id {
        Some(vid) => {
            let exists: bool = state.pool.read(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM storage_volumes WHERE id = ?1)",
                    params![vid],
                    |r| r.get::<_, i64>(0),
                )
                .map(|v| v == 1)
                .map_err(AppError::from)
            })?;
            if !exists {
                return Err(AppError::NotFound(format!(
                    "Không tìm thấy vùng lưu trữ #{vid}"
                )));
            }
            vid
        }
        None => state.pool.read(|conn| {
            conn.query_row(
                "SELECT id FROM storage_volumes ORDER BY is_default DESC, id ASC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| AppError::NotFound("Không tìm thấy vùng lưu trữ mặc định".into()))
        })?,
    };

    let cam_uuid = Uuid::new_v4().to_string();
    let now_ms = unix_now_ms();
    let onvif_port = req.onvif_port.unwrap_or(80);
    let rtsp_port = req.rtsp_port.unwrap_or(554);
    let brand = req.brand.unwrap_or_else(|| "Generic".to_string());
    let model = req.model.unwrap_or_default();
    let sync_time = req.sync_time_onvif.unwrap_or(true);
    let onvif_events_enabled = req.onvif_events_enabled.unwrap_or(false);
    let has_ptz = req.has_ptz.unwrap_or(false);
    let has_audio = req.has_audio.unwrap_or(false);
    let has_two_way_audio = req.has_two_way_audio.unwrap_or(false);
    let enabled = req.enabled.unwrap_or(true);
    let detect_source = req.detect_source.unwrap_or_else(|| "onvif".to_string());
    if !matches!(
        detect_source.as_str(),
        "onvif" | "sub_keyframe" | "bitstream" | "both" | "disabled"
    ) {
        return Err(AppError::BadRequest(
            "detect_source phải là onvif|sub_keyframe|bitstream|both|disabled".into(),
        ));
    }

    let cam_id = state
        .writer
        .exec_immediate(move |conn| {
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM cameras", [], |r| r.get(0))?;
            let rotate_offset_sec = (count * 11) % 60;
            conn.execute(
                "INSERT INTO cameras(\
                 uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, \
                 ingest_engine, main_rtsp_url, sub_rtsp_url, snapshot_url, onvif_xaddr, ptz_xaddr, \
                 events_xaddr, sync_time_onvif, rtsp_transport, record_mode, record_schedule_json, \
                 record_stream, detect_source, pre_record_secs, post_record_secs, storage_volume_id, \
                 rotate_offset_sec, has_ptz, has_audio, has_two_way_audio, enabled, onvif_events_enabled, status, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
                        ?17, ?18, ?19, ?20, ?21, ?22, 6, 10, ?23, ?24, ?25, ?26, ?27, ?28, ?29, 'offline', ?30)",
                params![
                    cam_uuid,
                    name,
                    ip_address,
                    onvif_port,
                    rtsp_port,
                    brand,
                    model,
                    username,
                    password_enc,
                    ingest_engine,
                    req.main_rtsp_url.trim(),
                    sub_rtsp_url,
                    snapshot_url,
                    onvif_xaddr,
                    ptz_xaddr,
                    events_xaddr,
                    i64::from(sync_time),
                    rtsp_transport,
                    record_mode,
                    schedule_json,
                    record_stream,
                    detect_source,
                    volume_id,
                    rotate_offset_sec,
                    i64::from(has_ptz),
                    i64::from(has_audio),
                    i64::from(has_two_way_audio),
                    i64::from(enabled),
                    i64::from(onvif_events_enabled),
                    now_ms
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        actor.username.clone(),
        "camera",
        "camera_created",
        Some(cam_id.to_string()),
        actor.client_ip.clone(),
        json!({}),
    );

    if sync_time {
        let _ = trigger_time_sync(state, cam_id).await;
    }
    if enabled {
        let _ = restart_camera_worker(state, cam_id).await;
    }
    get_camera_detail(state, cam_id).await
}

pub async fn update_camera(
    state: &AppState,
    actor: &AuthUser,
    camera_id: i64,
    req: UpdateCameraRequest,
) -> Result<CameraDto, AppError> {
    let existing = state.pool.read(|conn| {
        conn.query_row(
            "SELECT sub_rtsp_url, record_stream, snapshot_url, onvif_xaddr, events_xaddr, onvif_events_enabled, ptz_xaddr, detect_source, has_ptz, has_audio, has_two_way_audio \
             FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)? == 1,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, i64>(8)? == 1,
                    r.get::<_, i64>(9)? == 1,
                    r.get::<_, i64>(10)? == 1,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound("Không tìm thấy camera".into()))
    })?;

    let next_name = match req.name {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err(AppError::BadRequest(
                    "Tên camera không được để trống".into(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };
    let next_ip_address = match req.ip_address {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(validate_probe_host(trimmed)?)
            }
        }
        None => None,
    };
    if let Some(p) = req.onvif_port
        && !(1..=65535).contains(&p)
    {
        return Err(AppError::BadRequest(
            "onvif_port phải nằm trong khoảng 1..=65535".into(),
        ));
    }
    if let Some(p) = req.rtsp_port
        && !(1..=65535).contains(&p)
    {
        return Err(AppError::BadRequest(
            "rtsp_port phải nằm trong khoảng 1..=65535".into(),
        ));
    }
    let next_brand = req
        .brand
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let next_model = req.model.map(|s| s.trim().to_string());

    let next_main_rtsp = match req.main_rtsp_url {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            validate_probe_url(&trimmed)?;
            Some(trimmed)
        }
        None => None,
    };
    if let Some(vid) = req.storage_volume_id {
        let exists: bool = state.pool.read(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM storage_volumes WHERE id = ?1)",
                params![vid],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v == 1)
            .map_err(AppError::from)
        })?;
        if !exists {
            return Err(AppError::NotFound(format!(
                "Không tìm thấy vùng lưu trữ #{vid}"
            )));
        }
    }

    let next_sub_rtsp = match req.sub_rtsp_url {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                validate_probe_url(&trimmed)?;
                Some(trimmed)
            }
        }
        None => existing.0,
    };
    let next_snapshot_url = match req.snapshot_url {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                validate_probe_url(&trimmed)?;
                Some(trimmed)
            }
        }
        None => existing.2,
    };
    let next_onvif_xaddr = match req.onvif_xaddr {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                validate_probe_url(&trimmed)?;
                Some(trimmed)
            }
        }
        None => existing.3,
    };
    let next_events_xaddr = match req.events_xaddr {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                validate_probe_url(&trimmed)?;
                Some(trimmed)
            }
        }
        None => existing.4,
    };

    if let Some(ref ie) = req.ingest_engine {
        validate_camera_enums(ie, "auto", "always", "main")?;
    }
    if let Some(ref rt) = req.rtsp_transport {
        validate_camera_enums("retina", rt, "always", "main")?;
    }
    if let Some(ref rm) = req.record_mode {
        validate_camera_enums("retina", "auto", rm, "main")?;
    }
    let next_record_stream = req.record_stream.unwrap_or(existing.1);
    validate_camera_enums("retina", "auto", "always", &next_record_stream)?;
    if next_record_stream == "sub" && next_sub_rtsp.is_none() {
        return Err(AppError::BadRequest(
            "Không thể chọn ghi hình luồng phụ (sub) khi chưa cấu hình sub_rtsp_url".into(),
        ));
    }
    let next_onvif_events_enabled = req.onvif_events_enabled.unwrap_or(existing.5);
    let next_ptz_xaddr = match req.ptz_xaddr {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                validate_probe_url(&trimmed)?;
                Some(trimmed)
            }
        }
        None => existing.6,
    };
    let next_detect_source = req.detect_source.unwrap_or(existing.7);
    if !matches!(
        next_detect_source.as_str(),
        "onvif" | "sub_keyframe" | "bitstream" | "both" | "disabled"
    ) {
        return Err(AppError::BadRequest(
            "detect_source phải là onvif|sub_keyframe|bitstream|both|disabled".into(),
        ));
    }
    let next_has_ptz = req.has_ptz.unwrap_or(existing.8);
    let next_has_audio = req.has_audio.unwrap_or(existing.9);
    let next_has_two_way_audio = req.has_two_way_audio.unwrap_or(existing.10);

    if let Some(ref sched) = req.record_schedule_json
        && serde_json::from_str::<serde_json::Value>(sched).is_err()
    {
        return Err(AppError::BadRequest(
            "record_schedule_json không hợp lệ".into(),
        ));
    }

    let enc_pwd = match req.password {
        Some(ref p) if !p.is_empty() => Some(encrypt_secret(&state.master_enc_key, p)?),
        _ => None,
    };

    let ip_changed = next_ip_address.is_some();

    let main_rtsp_changed = next_main_rtsp.is_some();

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE cameras SET \
                 name = COALESCE(?1, name), \
                 username = COALESCE(?2, username), \
                 password_enc = COALESCE(?3, password_enc), \
                 ingest_engine = COALESCE(?4, ingest_engine), \
                 main_rtsp_url = COALESCE(?5, main_rtsp_url), \
                 sub_rtsp_url = ?6, \
                 snapshot_url = ?7, \
                 onvif_xaddr = ?8, \
                 events_xaddr = ?9, \
                 onvif_events_enabled = ?10, \
                 sync_time_onvif = COALESCE(?11, sync_time_onvif), \
                 rtsp_transport = COALESCE(?12, rtsp_transport), \
                 record_mode = COALESCE(?13, record_mode), \
                 record_schedule_json = COALESCE(?14, record_schedule_json), \
                 record_stream = ?15, \
                 storage_volume_id = COALESCE(?16, storage_volume_id), \
                 enabled = COALESCE(?17, enabled), \
                 ptz_xaddr = ?18, \
                 detect_source = ?19, \
                 has_ptz = ?20, \
                 has_audio = ?21, \
                 has_two_way_audio = ?22, \
                 ip_address = COALESCE(?23, ip_address), \
                 onvif_port = COALESCE(?24, onvif_port), \
                 rtsp_port = COALESCE(?25, rtsp_port), \
                 brand = COALESCE(?26, brand), \
                 model = COALESCE(?27, model) \
                 WHERE id = ?28",
                params![
                    next_name,
                    req.username,
                    enc_pwd,
                    req.ingest_engine,
                    next_main_rtsp,
                    next_sub_rtsp,
                    next_snapshot_url,
                    next_onvif_xaddr,
                    next_events_xaddr,
                    i64::from(next_onvif_events_enabled),
                    req.sync_time_onvif.map(i64::from),
                    req.rtsp_transport,
                    req.record_mode,
                    req.record_schedule_json,
                    next_record_stream,
                    req.storage_volume_id,
                    req.enabled.map(i64::from),
                    next_ptz_xaddr,
                    next_detect_source,
                    i64::from(next_has_ptz),
                    i64::from(next_has_audio),
                    i64::from(next_has_two_way_audio),
                    next_ip_address,
                    req.onvif_port,
                    req.rtsp_port,
                    next_brand,
                    next_model,
                    camera_id
                ],
            )?;
            if req.rtsp_transport.as_deref().is_some_and(|t| t != "auto")
                || main_rtsp_changed
                || ip_changed
            {
                let key = rtsp_udp_learned_setting_key(camera_id);
                conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
            }
            Ok(())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        actor.username.clone(),
        "camera",
        "camera_updated",
        Some(camera_id.to_string()),
        actor.client_ip.clone(),
        json!({}),
    );

    restart_camera_worker(state, camera_id).await?;
    get_camera_detail(state, camera_id).await
}

pub async fn update_camera_schedule(
    state: &AppState,
    actor: &AuthUser,
    camera_id: i64,
    req: UpdateScheduleRequest,
) -> Result<CameraDto, AppError> {
    update_camera(
        state,
        actor,
        camera_id,
        UpdateCameraRequest {
            name: None,
            ip_address: None,
            onvif_port: None,
            rtsp_port: None,
            brand: None,
            model: None,
            username: None,
            password: None,
            ingest_engine: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            snapshot_url: None,
            onvif_xaddr: None,
            events_xaddr: None,
            onvif_events_enabled: None,
            sync_time_onvif: None,
            rtsp_transport: None,
            record_mode: Some(req.record_mode),
            record_schedule_json: Some(req.record_schedule_json),
            record_stream: None,
            detect_source: None,
            ptz_xaddr: None,
            storage_volume_id: None,
            has_ptz: None,
            has_audio: None,
            has_two_way_audio: None,
            enabled: None,
        },
    )
    .await
}

pub async fn delete_camera(
    state: &AppState,
    actor: &AuthUser,
    camera_id: i64,
) -> Result<(), AppError> {
    stop_camera_worker(state, camera_id).await;
    state
        .writer
        .exec_immediate(move |conn| {
            let deleted = conn.execute("DELETE FROM cameras WHERE id = ?1", params![camera_id])?;
            if deleted == 0 {
                return Err(AppError::NotFound("Không tìm thấy camera".into()));
            }
            let key = rtsp_udp_learned_setting_key(camera_id);
            conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
            Ok(())
        })
        .await?;
    cleanup_deleted_camera_state(state, camera_id).await;
    log_audit_event(
        &state.writer,
        Some(actor.user_id),
        actor.username.clone(),
        "camera",
        "camera_deleted",
        Some(camera_id.to_string()),
        actor.client_ip.clone(),
        json!({}),
    );
    Ok(())
}

async fn cleanup_deleted_camera_state(state: &AppState, camera_id: i64) {
    state.snapshot_locks.lock().await.remove(&camera_id);
    state.sub_hub_locks.lock().await.remove(&camera_id);
    state.active_backchannels.lock().await.remove(&camera_id);
    state
        .hls_buffers
        .lock()
        .await
        .retain(|(cid, _), _| *cid != camera_id);
    state
        .notification_cooldowns
        .lock()
        .await
        .retain(|(cid, _, _, _), _| *cid != camera_id);
    if let Ok(mut coords) = state.sub_coords.lock() {
        coords.remove(&camera_id);
    }
    if let Ok(mut kinds) = state.sub_media_hub_kinds.lock() {
        kinds.remove(&camera_id);
    }
    if let Ok(mut zones) = state.zone_cache.write() {
        zones.remove(&camera_id);
    }
}

pub async fn trigger_time_sync(state: &AppState, camera_id: i64) -> Result<i64, AppError> {
    let row: (Option<String>, String, String, String, i64) = state.pool.read(|conn| {
        conn.query_row(
            "SELECT onvif_xaddr, ip_address, username, password_enc, onvif_port FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound("Không tìm thấy camera".into()))
    })?;

    let (xaddr_opt, ip, user, pass_enc, port) = row;
    let url_host = format_url_host(&ip);
    let xaddr =
        xaddr_opt.unwrap_or_else(|| format!("http://{url_host}:{port}/onvif/device_service"));
    let password = decrypt_secret(&state.master_enc_key, &pass_enc)?;
    let synced_ms = sync_camera_time_onvif(&xaddr, &user, &password).await?;

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE cameras SET last_time_sync_at = ?1 WHERE id = ?2",
                params![synced_ms, camera_id],
            )?;
            Ok(())
        })
        .await?;

    state.event_bus.publish(SystemEvent::TimeSyncCompleted {
        camera_id,
        success: true,
        message: "Đồng bộ giờ UTC thành công".into(),
    });
    Ok(synced_ms)
}

pub async fn stop_camera_worker(state: &AppState, camera_id: i64) {
    let existing = {
        let mut hubs = state.media_hubs.lock().await;
        hubs.remove(&camera_id)
    };
    if let Some(hub) = existing {
        hub.stop().await;
    }

    let existing_sub = {
        let mut sub_hubs = state.sub_media_hubs.lock().await;
        sub_hubs.remove(&camera_id)
    };
    if let Ok(mut kinds) = state.sub_media_hub_kinds.lock() {
        kinds.remove(&camera_id);
    }
    if let Some(sub_hub) = existing_sub {
        sub_hub.stop().await;
    }

    let existing_ev = {
        let mut evs = state.onvif_event_workers.lock().await;
        evs.remove(&camera_id)
    };
    if let Some(handle) = existing_ev {
        handle.abort();
    }

    state.snapshot_cache.lock().await.remove(&camera_id);
}

const PARALLEL_CAMERA_STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn stop_all_camera_workers(state: &AppState) -> usize {
    let mut main_hubs = Vec::new();
    let mut sub_hubs = Vec::new();
    let mut event_handles = Vec::new();
    let mut camera_ids = HashSet::new();

    {
        let mut hubs = state.media_hubs.lock().await;
        for (cid, hub) in hubs.drain() {
            camera_ids.insert(cid);
            main_hubs.push(hub);
        }
    }
    {
        let mut subs = state.sub_media_hubs.lock().await;
        for (cid, hub) in subs.drain() {
            camera_ids.insert(cid);
            sub_hubs.push(hub);
        }
    }
    if let Ok(mut kinds) = state.sub_media_hub_kinds.lock() {
        kinds.clear();
    }
    {
        let mut evs = state.onvif_event_workers.lock().await;
        for (cid, handle) in evs.drain() {
            camera_ids.insert(cid);
            event_handles.push(handle);
        }
    }
    {
        let mut cache = state.snapshot_cache.lock().await;
        for cid in &camera_ids {
            cache.remove(cid);
        }
    }

    for handle in event_handles {
        handle.abort();
    }

    let stop_futs = main_hubs
        .into_iter()
        .chain(sub_hubs)
        .map(|hub| hub.stop_with_timeout(PARALLEL_CAMERA_STOP_TIMEOUT));
    let _ = tokio::time::timeout(PARALLEL_CAMERA_STOP_TIMEOUT, join_all(stop_futs)).await;
    camera_ids.len()
}

pub struct LiveStreamSubscription {
    pub rx: tokio::sync::broadcast::Receiver<
        std::sync::Arc<crate::modules::ingest::media_packet::MediaPacket>,
    >,
    pub prerecord: Vec<std::sync::Arc<crate::modules::ingest::media_packet::MediaPacket>>,
    pub latest_gop: Vec<std::sync::Arc<crate::modules::ingest::media_packet::MediaPacket>>,
    pub codec: Option<crate::modules::ingest::media_packet::StreamCodecInfo>,
    pub viewer_guard: crate::modules::ingest::media_hub::LiveViewerGuard,
    pub stream_kind: String,
    pub requested_stream: String,
    pub fallback_to_main: bool,
}

pub async fn subscribe_camera_stream(
    state: &AppState,
    camera_id: i64,
    requested_stream: &str,
) -> Result<LiveStreamSubscription, AppError> {
    let cam_row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT record_stream, main_rtsp_url, sub_rtsp_url FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()
        .map_err(AppError::from)
    })?;
    let Some((record_stream, main_rtsp_url, sub_rtsp_url)) = cam_row else {
        return Err(AppError::NotFound(format!("Camera #{camera_id} not found")));
    };

    let wants_sub = requested_stream.eq_ignore_ascii_case("sub");
    let req_kind = if wants_sub { "sub" } else { "main" };
    let sub_blocked = state
        .sub_coord(camera_id)
        .sub_unavailable_until_ms
        .load(portable_atomic::Ordering::Relaxed)
        > unix_now_ms();
    let effective_kind = if wants_sub
        && !sub_blocked
        && sub_rtsp_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
    {
        "sub"
    } else {
        "main"
    };
    let fallback_to_main = wants_sub && effective_kind == "main";

    {
        let hubs = state.media_hubs.lock().await;
        if let Some(hub) = hubs.get(&camera_id)
            && !hub.is_finished()
            && record_stream == effective_kind
        {
            return Ok(LiveStreamSubscription {
                rx: hub.subscribe(),
                prerecord: hub.prerecord_snapshot(),
                latest_gop: hub.latest_gop_snapshot(),
                codec: hub.codec_info(),
                viewer_guard: hub.acquire_viewer(),
                stream_kind: effective_kind.to_string(),
                requested_stream: req_kind.to_string(),
                fallback_to_main,
            });
        }
    }

    let cam_sub_lock = {
        let mut locks = state.sub_hub_locks.lock().await;
        locks
            .entry(camera_id)
            .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    let _sub_guard = cam_sub_lock.lock().await;

    let old_finished = {
        let mut sub_hubs = state.sub_media_hubs.lock().await;
        if let Some(hub) = sub_hubs.get(&camera_id) {
            let kind_matches = state
                .sub_media_hub_kinds
                .lock()
                .ok()
                .and_then(|m| m.get(&camera_id).cloned())
                .is_none_or(|k| k == effective_kind);
            if !hub.is_finished() && kind_matches {
                return Ok(LiveStreamSubscription {
                    rx: hub.subscribe(),
                    prerecord: hub.prerecord_snapshot(),
                    latest_gop: hub.latest_gop_snapshot(),
                    codec: hub.codec_info(),
                    viewer_guard: hub.acquire_viewer(),
                    stream_kind: effective_kind.to_string(),
                    requested_stream: req_kind.to_string(),
                    fallback_to_main,
                });
            }
            if let Ok(mut kinds) = state.sub_media_hub_kinds.lock() {
                kinds.remove(&camera_id);
            }
            sub_hubs.remove(&camera_id)
        } else {
            None
        }
    };
    if let Some(dead) = old_finished {
        dead.stop().await;
    }

    let sys = state.pool.read(read_system_settings)?;
    let mut cfg = load_worker_config_with_options(state, camera_id, &sys, true)?
        .ok_or_else(|| AppError::NotFound(format!("Camera #{camera_id} not found")))?;
    if effective_kind == "sub"
        && let Some(sub_url) = sub_rtsp_url
    {
        cfg.rtsp_url = sub_url;
    } else {
        cfg.rtsp_url = main_rtsp_url;
    }
    cfg.writer_cam.stream_type = effective_kind.to_string();
    cfg.enable_storage = false;
    cfg.prerecord_secs = 4;

    let hub = MediaHub::start(
        cfg,
        state.pool.clone(),
        state.writer.clone(),
        state.event_bus.clone(),
        state.db_uuid.clone(),
    );
    let sub = LiveStreamSubscription {
        rx: hub.subscribe(),
        prerecord: hub.prerecord_snapshot(),
        latest_gop: hub.latest_gop_snapshot(),
        codec: hub.codec_info(),
        viewer_guard: hub.acquire_viewer(),
        stream_kind: effective_kind.to_string(),
        requested_stream: req_kind.to_string(),
        fallback_to_main,
    };
    if let Ok(mut kinds) = state.sub_media_hub_kinds.lock() {
        kinds.insert(camera_id, effective_kind.to_string());
    }
    state.sub_media_hubs.lock().await.insert(camera_id, hub);
    Ok(sub)
}

pub async fn restart_camera_worker(state: &AppState, camera_id: i64) -> Result<(), AppError> {
    stop_camera_worker(state, camera_id).await;

    let sys = state.pool.read(read_system_settings)?;
    let worker_cfg = load_worker_config(state, camera_id, &sys)?;
    let Some(cfg) = worker_cfg else {
        return Ok(());
    };

    let hub = MediaHub::start(
        cfg.clone(),
        state.pool.clone(),
        state.writer.clone(),
        state.event_bus.clone(),
        state.db_uuid.clone(),
    );
    let mut hubs = state.media_hubs.lock().await;
    hubs.insert(camera_id, hub);
    drop(hubs);

    let ev_cfg = state.pool.read(|conn| {
        conn.query_row(
            "SELECT events_xaddr, onvif_events_enabled, username, password_enc FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, i64>(1)? == 1,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(AppError::from)
    })?;
    if let Some((Some(events_xaddr), true, user, pass_enc)) = ev_cfg
        && !events_xaddr.trim().is_empty()
    {
        let handle = super::onvif_event_listener::spawn_onvif_event_listener(
            state.clone(),
            camera_id,
            events_xaddr,
            user,
            pass_enc,
        );
        state
            .onvif_event_workers
            .lock()
            .await
            .insert(camera_id, handle);
    }

    Ok(())
}

pub async fn test_camera_onvif_events(
    state: &AppState,
    camera_id: i64,
) -> Result<OnvifEventsTestResultDto, AppError> {
    let row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT ip_address, onvif_port, onvif_xaddr, events_xaddr, username, password_enc \
             FROM cameras WHERE id = ?1",
            params![camera_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound("Không tìm thấy camera".into()))
    })?;

    let (ip, port, onvif_xaddr, events_xaddr, username, password_enc) = row;
    let password = decrypt_secret(&state.master_enc_key, &password_enc)?;
    let url_host = format_url_host(&ip);
    let endpoint = events_xaddr
        .filter(|s| !s.trim().is_empty())
        .or_else(|| onvif_xaddr.filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| format!("http://{url_host}:{port}/onvif/event_service"));

    Ok(test_onvif_pullpoint_support(&endpoint, &username, &password).await)
}

pub async fn start_all_enabled_cameras(state: &AppState) -> Result<usize, AppError> {
    let ids: Vec<i64> = state.pool.read(|conn| {
        let mut stmt = conn.prepare("SELECT id FROM cameras WHERE enabled = 1 ORDER BY id ASC")?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;
    let count = ids.len();
    for id in ids {
        let _ = restart_camera_worker(state, id).await;
    }
    Ok(count)
}

fn load_worker_config(
    state: &AppState,
    camera_id: i64,
    sys: &crate::config::app_config::SystemSettingsDto,
) -> Result<Option<CameraWorkerConfig>, AppError> {
    load_worker_config_with_options(state, camera_id, sys, false)
}

fn load_worker_config_with_options(
    state: &AppState,
    camera_id: i64,
    sys: &crate::config::app_config::SystemSettingsDto,
    allow_disabled: bool,
) -> Result<Option<CameraWorkerConfig>, AppError> {
    let row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT c.uuid, c.username, c.password_enc, c.ingest_engine, c.main_rtsp_url, \
             c.sub_rtsp_url, c.onvif_xaddr, c.sync_time_onvif, c.rtsp_transport, c.record_mode, \
             c.record_schedule_json, c.record_stream, c.pre_record_secs, c.rotate_offset_sec, \
             c.enabled, v.id, v.uuid, v.mount_path, v.min_free_percent, v.reserved_free_bytes, \
             c.detect_source, c.post_record_secs \
             FROM cameras c JOIN storage_volumes v ON v.id = c.storage_volume_id \
             WHERE c.id = ?1",
            params![camera_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, i64>(7)? == 1,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, i64>(12)?,
                    r.get::<_, i64>(13)?,
                    r.get::<_, i64>(14)? == 1,
                    r.get::<_, i64>(15)?,
                    r.get::<_, String>(16)?,
                    r.get::<_, String>(17)?,
                    r.get::<_, f64>(18)?,
                    r.get::<_, i64>(19)?,
                    r.get::<_, String>(20)?,
                    r.get::<_, i64>(21)?,
                ))
            },
        )
        .optional()
        .map_err(AppError::from)
    })?;

    let Some((
        cam_uuid,
        username,
        password_enc,
        ingest_engine,
        main_rtsp_url,
        sub_rtsp_url,
        onvif_xaddr,
        sync_time_onvif,
        rtsp_transport,
        record_mode,
        record_schedule_json,
        record_stream,
        pre_record_secs,
        rotate_offset_sec,
        enabled,
        vol_id,
        vol_uuid,
        mount_path,
        min_free_percent,
        reserved_free_bytes,
        detect_source,
        post_record_secs,
    )) = row
    else {
        return Ok(None);
    };

    if !enabled && !allow_disabled {
        return Ok(None);
    }

    let password = decrypt_secret(&state.master_enc_key, &password_enc)?;
    let prefer_udp_initial = if rtsp_transport == "auto" {
        let key = rtsp_udp_learned_setting_key(camera_id);
        state
            .pool
            .read(|conn| Ok(get_setting(conn, &key)?.is_some_and(|v| v == "1")))
            .unwrap_or(false)
    } else {
        false
    };
    let rtsp_url = if record_stream == "sub" {
        sub_rtsp_url.unwrap_or(main_rtsp_url)
    } else {
        main_rtsp_url
    };

    Ok(Some(CameraWorkerConfig {
        camera_id,
        camera_uuid: cam_uuid.clone(),
        rtsp_url,
        username,
        password,
        master_enc_key: state.master_enc_key.clone(),
        onvif_xaddr,
        sync_time_onvif,
        rtsp_transport,
        prefer_udp_initial,
        ingest_engine,
        detect_source,
        post_record_secs: post_record_secs.clamp(5, 300),
        prerecord_secs: (pre_record_secs.max(sys.prerecord_secs).clamp(2, 60)) as u64,
        prerecord_ram_limit_pct: sys.prerecord_ram_limit_pct.clamp(5, 80) as u8,
        ram_total_mb: state.hardware.ram_total_mb,
        enable_storage: true,
        sub_coord: state.sub_coord(camera_id),
        bitstream_motion: state.bitstream_motion.clone(),
        eco_power_save: state.eco_power_save.clone(),
        active_events_only_cams: state.active_events_only_cams.clone(),
        alert_mode_cache: state.alert_mode_cache.clone(),
        writer_cam: WriterCameraConfig {
            camera_id,
            camera_uuid: cam_uuid,
            stream_type: record_stream,
            record_mode,
            record_schedule_json,
            rotate_secs: sys.default_rotate_secs,
            rotate_offset_sec,
        },
        writer_vol: WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: vol_uuid,
            mount_path: PathBuf::from(mount_path),
            min_free_percent,
            reserved_free_bytes: reserved_free_bytes.max(0) as u64,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::app_config::bootstrap_system;
    use crate::config::hardware_profile::HardwareProfile;
    use crate::db::db_batch_writer::DbBatchWriter;
    use crate::db::sqlite_pool::SqlitePool;
    use crate::middlewares::auth_guard::SubjectType;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[tokio::test]
    async fn delete_camera_cleans_appstate_maps_and_update_rejects_empty_name() {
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

        let admin = AuthUser {
            subject_type: SubjectType::User,
            subject_id: 1,
            user_id: 1,
            username: "admin".to_string(),
            role: "admin".to_string(),
            client_ip: "127.0.0.1".to_string(),
        };

        let cam = create_camera(
            &state,
            &admin,
            CreateCameraRequest {
                name: "Front Gate".to_string(),
                ip_address: "192.168.1.50".to_string(),
                onvif_port: None,
                rtsp_port: None,
                brand: None,
                model: None,
                username: None,
                password: None,
                ingest_engine: None,
                main_rtsp_url: "rtsp://192.168.1.50:554/stream1".to_string(),
                sub_rtsp_url: None,
                snapshot_url: None,
                onvif_xaddr: None,
                ptz_xaddr: None,
                events_xaddr: None,
                onvif_events_enabled: None,
                sync_time_onvif: Some(false),
                rtsp_transport: None,
                record_mode: None,
                record_schedule_json: None,
                record_stream: None,
                detect_source: Some("disabled".to_string()),
                storage_volume_id: None,
                has_ptz: None,
                has_audio: None,
                has_two_way_audio: None,
                enabled: Some(false),
            },
        )
        .await
        .unwrap();

        let err = update_camera(
            &state,
            &admin,
            cam.id,
            UpdateCameraRequest {
                name: Some("   ".to_string()),
                ip_address: None,
                onvif_port: None,
                rtsp_port: None,
                brand: None,
                model: None,
                username: None,
                password: None,
                ingest_engine: None,
                main_rtsp_url: None,
                sub_rtsp_url: None,
                snapshot_url: None,
                onvif_xaddr: None,
                ptz_xaddr: None,
                events_xaddr: None,
                onvif_events_enabled: None,
                sync_time_onvif: None,
                rtsp_transport: None,
                record_mode: None,
                record_schedule_json: None,
                record_stream: None,
                detect_source: None,
                storage_volume_id: None,
                has_ptz: None,
                has_audio: None,
                has_two_way_audio: None,
                enabled: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));

        let _ = state.sub_coord(cam.id);
        state
            .snapshot_locks
            .lock()
            .await
            .insert(cam.id, Arc::new(tokio::sync::Mutex::new(())));
        state
            .sub_hub_locks
            .lock()
            .await
            .insert(cam.id, Arc::new(tokio::sync::Mutex::new(())));
        state
            .sub_media_hub_kinds
            .lock()
            .unwrap()
            .insert(cam.id, "sub".to_string());

        delete_camera(&state, &admin, cam.id).await.unwrap();
        assert!(!state.snapshot_locks.lock().await.contains_key(&cam.id));
        assert!(!state.sub_hub_locks.lock().await.contains_key(&cam.id));
        assert!(!state.sub_coords.lock().unwrap().contains_key(&cam.id));
        assert!(
            !state
                .sub_media_hub_kinds
                .lock()
                .unwrap()
                .contains_key(&cam.id)
        );

        state.writer.shutdown().await;
    }
}
