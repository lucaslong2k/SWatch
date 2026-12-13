use axum::{
    Json,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::Response,
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::app_state::AppState;
use crate::events::system_event::SystemEvent;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{
    CameraAction, authorize_camera_action, permitted_camera_ids,
};
use crate::modules::notifications::notification_dispatcher::sync_event_evidence_offsite;
use crate::utils::api_response::AppError;
use crate::utils::path_validator::resolve_inside_base;

use super::event_service::{EventListQuery, list_events, pin_event_segment};

#[derive(Debug, Deserialize)]
pub struct PinEventRequest {
    pub is_pinned: Option<bool>,
}

pub async fn handle_list_events(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<EventListQuery>,
) -> Result<Json<Value>, AppError> {
    let items = list_events(&state, &auth, &query).await?;
    Ok(Json(json!({ "items": items })))
}

pub async fn handle_pin_event(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(event_id): Path<i64>,
    body: Option<Json<PinEventRequest>>,
) -> Result<Json<Value>, AppError> {
    let client_ip = auth.client_ip.clone();
    let is_pinned = body.and_then(|b| b.is_pinned).unwrap_or(true);
    let segment_id = pin_event_segment(&state, &auth, event_id, is_pinned, &client_ip).await?;
    Ok(Json(json!({
        "ok": true,
        "event_id": event_id,
        "segment_id": segment_id,
        "is_pinned": is_pinned
    })))
}

pub async fn handle_events_ws(
    State(state): State<AppState>,
    auth: AuthUser,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let permitted = permitted_camera_ids(&state.pool, &auth, CameraAction::ViewLive)?;
    let is_admin = auth.is_admin();
    let rx = state.event_bus.subscribe();
    Ok(ws.on_upgrade(move |socket| serve_events_ws(socket, rx, permitted, is_admin)))
}

pub async fn handle_event_thumbnail(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(event_id): Path<i64>,
) -> Result<Response, AppError> {
    let row = state.pool.read(|conn| {
        conn.query_row(
            "SELECT camera_id, thumbnail_path FROM events WHERE id = ?1",
            params![event_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("Sự kiện #{event_id} không tồn tại")))
    })?;
    authorize_camera_action(&state.pool, &auth, row.0, CameraAction::ViewLive)?;
    let Some(rel) = row.1.filter(|s| !s.trim().is_empty()) else {
        return Err(AppError::NotFound(
            "Sự kiện này chưa có ảnh thu nhỏ (thumbnail)".into(),
        ));
    };
    let abs = resolve_inside_base(&state.data_dir, &rel)?;
    let bytes = tokio::fs::read(&abs)
        .await
        .map_err(|_| AppError::NotFound("Tệp ảnh sự kiện không tồn tại trên đĩa".into()))?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CACHE_CONTROL, "private, max-age=60")
        .body(axum::body::Body::from(bytes))
        .map_err(|e| AppError::Internal(format!("Lỗi trả về ảnh sự kiện: {e}")))
}

pub async fn handle_retry_offsite(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(event_id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    let camera_id: i64 = state.pool.read(|conn| {
        conn.query_row(
            "SELECT camera_id FROM events WHERE id = ?1",
            params![event_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("Sự kiện #{event_id} không tồn tại")))
    })?;
    authorize_camera_action(&state.pool, &auth, camera_id, CameraAction::Configure)?;
    let (status, object_key) = sync_event_evidence_offsite(&state, event_id).await?;
    log_audit_event(
        &state.writer,
        Some(auth.user_id),
        &auth.username,
        "events",
        "retry_offsite_sync",
        Some(event_id.to_string()),
        &auth.client_ip,
        json!({ "camera_id": camera_id, "status": status, "object_key": object_key }),
    );
    Ok(Json(json!({
        "ok": true,
        "event_id": event_id,
        "offsite_sync_status": status,
        "offsite_object_key": object_key,
    })))
}

async fn serve_events_ws(
    mut socket: WebSocket,
    mut rx: tokio::sync::broadcast::Receiver<SystemEvent>,
    permitted_cams: Option<Vec<i64>>,
    is_admin: bool,
) {
    let ready = json!({
        "type": "ready",
        "camera_ids": permitted_cams,
    });
    if socket
        .send(Message::Text(ready.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            res = rx.recv() => {
                match res {
                    Ok(ev) => {
                        if let Some(payload) = filter_system_event(&ev, permitted_cams.as_deref(), is_admin)
                            && socket.send(Message::Text(payload.to_string().into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
            client_msg = socket.recv() => {
                match client_msg {
                    None | Some(Ok(Message::Close(_))) | Some(Err(_)) => break,
                    Some(Ok(Message::Ping(p))) => {
                        if socket.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

pub fn filter_system_event(
    ev: &SystemEvent,
    permitted_cams: Option<&[i64]>,
    is_admin: bool,
) -> Option<Value> {
    let allow_cam =
        |cam_id: i64| -> bool { permitted_cams.is_none_or(|ids| ids.contains(&cam_id)) };
    match ev {
        SystemEvent::CameraEvent {
            event_uuid,
            camera_id,
            segment_id,
            event_type,
            label,
            confidence,
            start_time_ms,
        } if allow_cam(*camera_id) => Some(json!({
            "type": "CameraEvent",
            "event_uuid": event_uuid,
            "camera_id": camera_id,
            "segment_id": segment_id,
            "event_type": event_type,
            "label": label,
            "confidence": confidence,
            "start_time_ms": start_time_ms,
        })),
        SystemEvent::CameraConnected {
            camera_id,
            stream_type,
        } if allow_cam(*camera_id) => Some(json!({
            "type": "CameraConnected",
            "camera_id": camera_id,
            "stream_type": stream_type,
        })),
        SystemEvent::CameraSignalLost { camera_id, reason } if allow_cam(*camera_id) => {
            Some(json!({
                "type": "CameraSignalLost",
                "camera_id": camera_id,
                "reason": reason,
            }))
        }
        SystemEvent::CameraStatusChanged {
            camera_id,
            status,
            video_codec,
            audio_codec,
            width,
            height,
            fps,
            bitrate_bps,
        } if allow_cam(*camera_id) => Some(json!({
            "type": "CameraStatusChanged",
            "event": "camera_status_changed",
            "camera_id": camera_id,
            "status": status,
            "video_codec": video_codec,
            "audio_codec": audio_codec,
            "width": width,
            "height": height,
            "fps": fps,
            "bitrate_bps": bitrate_bps,
        })),
        SystemEvent::CameraRecordingTriggered {
            camera_id,
            active_until_ms,
        } if allow_cam(*camera_id) => Some(json!({
            "type": "CameraRecordingTriggered",
            "camera_id": camera_id,
            "active_until_ms": active_until_ms,
        })),
        SystemEvent::RecordingStalled {
            camera_id,
            camera_name,
            stalled_secs,
            restarted,
            timestamp_ms,
        } if allow_cam(*camera_id) => Some(json!({
            "type": "RecordingStalled",
            "camera_id": camera_id,
            "camera_name": camera_name,
            "stalled_secs": stalled_secs,
            "restarted": restarted,
            "timestamp_ms": timestamp_ms,
        })),
        SystemEvent::StorageSafetyFloorHit {
            volume_id,
            mount_path,
            free_percent,
            paused,
        } if is_admin => Some(json!({
            "type": "StorageSafetyFloorHit",
            "volume_id": volume_id,
            "mount_path": mount_path,
            "free_percent": free_percent,
            "paused": paused,
        })),
        SystemEvent::StorageVolumeOffline {
            volume_id,
            mount_path,
            reason,
        } if is_admin => Some(json!({
            "type": "StorageVolumeOffline",
            "volume_id": volume_id,
            "mount_path": mount_path,
            "reason": reason,
        })),
        SystemEvent::StorageFloorReached {
            volume_id,
            mount_path,
            free_percent,
            free_bytes,
            paused,
        } if is_admin => Some(json!({
            "type": "StorageFloorReached",
            "volume_id": volume_id,
            "mount_path": mount_path,
            "free_percent": free_percent,
            "free_bytes": free_bytes,
            "paused": paused,
        })),
        SystemEvent::PowerAcLost {
            battery_pct,
            eco_power_save,
            timestamp_ms,
        } if is_admin => Some(json!({
            "type": "PowerAcLost",
            "battery_pct": battery_pct,
            "eco_power_save": eco_power_save,
            "timestamp_ms": timestamp_ms,
        })),
        SystemEvent::PowerAcRestored {
            battery_pct,
            eco_power_save,
            timestamp_ms,
        } if is_admin => Some(json!({
            "type": "PowerAcRestored",
            "battery_pct": battery_pct,
            "eco_power_save": eco_power_save,
            "timestamp_ms": timestamp_ms,
        })),
        SystemEvent::EmergencyBatteryFlushTriggered {
            battery_pct,
            flushed_hubs,
            timestamp_ms,
        } if is_admin => Some(json!({
            "type": "EmergencyBatteryFlushTriggered",
            "battery_pct": battery_pct,
            "flushed_hubs": flushed_hubs,
            "timestamp_ms": timestamp_ms,
        })),
        SystemEvent::ThermalWarning {
            cpu_temp_c,
            threshold_c,
            timestamp_ms,
        } if is_admin => Some(json!({
            "type": "ThermalWarning",
            "cpu_temp_c": cpu_temp_c,
            "threshold_c": threshold_c,
            "timestamp_ms": timestamp_ms,
        })),
        SystemEvent::DiskSmartWarning {
            device,
            status,
            temp_c,
            reason,
            timestamp_ms,
        } if is_admin => Some(json!({
            "type": "DiskSmartWarning",
            "device": device,
            "status": status,
            "temp_c": temp_c,
            "reason": reason,
            "timestamp_ms": timestamp_ms,
        })),
        SystemEvent::AlertModeChanged {
            alert_mode,
            alerts_snoozed_until_ms,
            is_snoozed,
        } => Some(json!({
            "type": "AlertModeChanged",
            "alert_mode": alert_mode,
            "alerts_snoozed_until_ms": alerts_snoozed_until_ms,
            "is_snoozed": is_snoozed,
        })),
        SystemEvent::PluginCircuitOpened {
            plugin_id,
            plugin_name,
            last_error,
            reopen_at_ms,
        } if is_admin => Some(json!({
            "type": "PluginCircuitOpened",
            "plugin_id": plugin_id,
            "plugin_name": plugin_name,
            "last_error": last_error,
            "reopen_at_ms": reopen_at_ms,
        })),
        SystemEvent::OffsiteSyncUpdated {
            event_id,
            camera_id,
            status,
            object_key,
        } if allow_cam(*camera_id) => Some(json!({
            "type": "OffsiteSyncUpdated",
            "event_id": event_id,
            "camera_id": camera_id,
            "status": status,
            "object_key": object_key,
        })),
        SystemEvent::UpdateStatusChanged {
            state,
            current_version,
            latest_version,
            update_type,
            require_confirm,
            has_db_migration,
            changelog_vi,
            changelog_en,
        } if is_admin => Some(json!({
            "type": "UpdateStatusChanged",
            "state": state,
            "current_version": current_version,
            "latest_version": latest_version,
            "update_type": update_type,
            "require_confirm": require_confirm,
            "has_db_migration": has_db_migration,
            "changelog_vi": changelog_vi,
            "changelog_en": changelog_en,
        })),
        _ => None,
    }
}
