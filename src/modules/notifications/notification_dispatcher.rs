use std::collections::HashSet;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;
use futures_util::TryStreamExt;
use rusqlite::{OptionalExtension, params};
use tokio::io::AsyncRead;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::io::StreamReader;

use crate::app_state::AppState;
use crate::events::system_event::SystemEvent;
use crate::extensions::notifier_trait::DispatchAlertPayload;
use crate::extensions::offsite_uploader_trait::OffsiteEvidenceUploader;
use crate::extensions::s3_evidence_uploader::S3EvidenceUploader;
use crate::extensions::telegram_notifier::{
    MAX_TELEGRAM_CLIP_BYTES, PARTIAL_DELIVERY_PREFIX, TelegramNotifier,
};
use crate::extensions::webhook_channel::WebhookChannel;
use crate::extensions::zalo_notifier::ZaloNotifier;
use crate::modules::playback::fragment_stream_splicer::{build_splice_plan, stream_spliced_plan};
use crate::modules::playback::virtual_mp4_splicer::splice_clip_bytes_bounded;
use crate::modules::plugins::plugin_store::list_enabled_plugins_decrypted;
use crate::modules::streaming::snapshot_service::{
    fetch_validated_camera_snapshot, validated_alert_jpeg,
};
use crate::utils::api_response::AppError;
use crate::utils::path_validator::resolve_inside_base;
use crate::utils::time_formatter::{format_segment_date_time, unix_now_ms};

use super::alert_mode_service::read_alert_mode_state;
use super::alert_rule_service::{
    AlertEvalContext, NotificationChannelDecrypted, evaluate_matching_rules, get_channel_decrypted,
    list_alert_rules,
};

struct EventDispatchRow {
    id: i64,
    event_uuid: String,
    camera_id: i64,
    camera_name: String,
    event_type: String,
    label: String,
    confidence: f64,
    zone_id: Option<i64>,
    start_time_ms: i64,
    end_time_ms: i64,
    thumbnail_path: Option<String>,
}

pub async fn check_and_record_cooldown(
    state: &AppState,
    channel_id: i64,
    camera_id: i64,
    event_type: &str,
    label: &str,
    cooldown_secs: i64,
    now_ms: i64,
) -> bool {
    if cooldown_secs <= 0 {
        return true;
    }
    let key = (
        channel_id,
        camera_id,
        event_type.trim().to_ascii_lowercase(),
        label.trim().to_ascii_lowercase(),
    );
    let mut map = state.notification_cooldowns.lock().await;
    if let Some(&last_sent) = map.get(&key)
        && now_ms - last_sent < cooldown_secs * 1_000
    {
        return false;
    }
    map.insert(key, now_ms);
    true
}

pub async fn deliver_to_single_channel(
    chan: &NotificationChannelDecrypted,
    alert: &DispatchAlertPayload,
    jpeg_bytes: Option<&[u8]>,
    mp4_clip: Option<&[u8]>,
) -> Result<(), AppError> {
    let mut last_err: Option<AppError> = None;
    for attempt in 0..3u8 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let res = match chan.logical_type.as_str() {
            "telegram" => {
                let notifier = TelegramNotifier::from_config_json(&chan.config)?;
                notifier
                    .send_alert_with_media(alert, jpeg_bytes, mp4_clip)
                    .await
            }
            "zalo_bot" | "zalo_oa" | "zalo_bridge" => {
                let notifier =
                    ZaloNotifier::from_channel_and_config(&chan.logical_type, &chan.config)?;
                notifier.send_alert_with_snapshot(alert, jpeg_bytes).await
            }
            "discord" | "webhook" => {
                let channel =
                    WebhookChannel::from_channel_and_config(&chan.logical_type, &chan.config)?;
                channel.send_alert_with_snapshot(alert, jpeg_bytes).await
            }
            other => Err(AppError::BadRequest(format!(
                "Loại kênh '{other}' chưa được hỗ trợ gửi trực tiếp"
            ))),
        };
        match res {
            Ok(()) => return Ok(()),
            // Photo/text already delivered; retrying would duplicate it.
            Err(e) if e.to_string().starts_with(PARTIAL_DELIVERY_PREFIX) => return Err(e),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| AppError::BadGateway("Gửi thông báo thất bại".into())))
}

fn load_event_dispatch_row(state: &AppState, event_id: i64) -> Result<EventDispatchRow, AppError> {
    state.pool.read(|conn| {
        conn.query_row(
            "SELECT e.id, e.event_uuid, e.camera_id, COALESCE(c.name, ''), e.event_type, e.label, \
             e.confidence, e.zone_id, e.start_time_ms, e.end_time_ms, e.thumbnail_path \
             FROM events e LEFT JOIN cameras c ON c.id = e.camera_id WHERE e.id = ?1",
            params![event_id],
            |r| {
                Ok(EventDispatchRow {
                    id: r.get(0)?,
                    event_uuid: r.get(1)?,
                    camera_id: r.get(2)?,
                    camera_name: r.get(3)?,
                    event_type: r.get(4)?,
                    label: r.get(5)?,
                    confidence: r.get(6)?,
                    zone_id: r.get(7)?,
                    start_time_ms: r.get(8)?,
                    end_time_ms: r.get(9)?,
                    thumbnail_path: r.get(10)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("Sự kiện #{event_id} không tồn tại")))
    })
}

/// Stored thumbnails predate the snapshot quality checks, so a grey or
/// colour-shifted frame may already sit on disk. Only reuse a thumbnail
/// that passes the alert quality gate; otherwise fetch a fresh validated
/// snapshot, and return `None` (text-only alert) when neither is usable.
async fn resolve_redacted_event_snapshot(
    state: &AppState,
    camera_id: i64,
    thumb_rel: Option<&str>,
) -> Option<Bytes> {
    if let Some(rel) = thumb_rel
        && let Ok(abs) = resolve_inside_base(&state.data_dir, rel)
        && let Ok(bytes) = tokio::fs::read(abs).await
        && let Some(valid) = validated_alert_jpeg(Bytes::from(bytes)).await
    {
        return Some(valid);
    }
    fetch_validated_camera_snapshot(state, camera_id).await
}

pub async fn dispatch_event_by_id(state: &AppState, event_id: i64) {
    let Ok(ev) = load_event_dispatch_row(state, event_id) else {
        return;
    };
    let Ok(mode_state) = read_alert_mode_state(state) else {
        return;
    };
    let Ok(rules) = list_alert_rules(state) else {
        return;
    };

    let ctx = AlertEvalContext {
        camera_id: Some(ev.camera_id),
        zone_id: ev.zone_id,
        event_type: ev.event_type.clone(),
        label: ev.label.clone(),
        confidence: ev.confidence,
        alert_mode: mode_state.alert_mode,
        is_snoozed: mode_state.is_snoozed,
        timestamp_ms: ev.start_time_ms,
    };

    let matched = evaluate_matching_rules(&rules, &ctx);
    if matched.is_empty() {
        return;
    }

    let mut sync_offsite = false;
    let mut channel_ids = Vec::new();
    let mut seen_chans = HashSet::new();
    for rule in matched {
        if rule.sync_offsite {
            sync_offsite = true;
        }
        for cid in rule.channel_ids {
            if seen_chans.insert(cid) {
                channel_ids.push(cid);
            }
        }
    }

    let now_ms = unix_now_ms();
    let mut cached_snap: Option<Option<Bytes>> = None;
    let mut cached_clip: Option<Option<Bytes>> = None;

    let alert = DispatchAlertPayload {
        camera_id: ev.camera_id,
        camera_name: if ev.camera_name.is_empty() {
            format!("Camera #{}", ev.camera_id)
        } else {
            ev.camera_name.clone()
        },
        title: format!("{} ({:.0}%)", ev.label, ev.confidence * 100.0),
        message: format!(
            "Loại sự kiện: {} • Độ tin cậy {:.0}%",
            ev.event_type,
            ev.confidence * 100.0
        ),
        snapshot_path: None,
        clip_path: None,
        timestamp_ms: ev.start_time_ms,
    };

    for cid in channel_ids {
        let Ok(chan) = get_channel_decrypted(state, cid) else {
            continue;
        };
        if !chan.enabled {
            continue;
        }
        if !check_and_record_cooldown(
            state,
            chan.id,
            ev.camera_id,
            &ev.event_type,
            &ev.label,
            chan.cooldown_secs,
            now_ms,
        )
        .await
        {
            continue;
        }

        let snap_ref = if chan.attach_snapshot {
            if cached_snap.is_none() {
                cached_snap = Some(
                    resolve_redacted_event_snapshot(
                        state,
                        ev.camera_id,
                        ev.thumbnail_path.as_deref(),
                    )
                    .await,
                );
            }
            cached_snap.as_ref().and_then(|o| o.as_deref())
        } else {
            None
        };

        let clip_ref = if chan.attach_clip && chan.logical_type == "telegram" {
            if cached_clip.is_none() {
                let from = (ev.start_time_ms - 5_000).max(0);
                let to =
                    (ev.end_time_ms.max(ev.start_time_ms + 5_000)).min(ev.start_time_ms + 15_000);
                let res = splice_clip_bytes_bounded(
                    state,
                    ev.camera_id,
                    from,
                    to,
                    MAX_TELEGRAM_CLIP_BYTES,
                )
                .await
                .ok();
                cached_clip = Some(res);
            }
            cached_clip.as_ref().and_then(|o| o.as_deref())
        } else {
            None
        };

        if let Err(e) = deliver_to_single_channel(&chan, &alert, snap_ref, clip_ref).await {
            tracing::warn!(
                "Gửi cảnh báo kênh #{} thất bại: {}",
                chan.id,
                crate::utils::crypto_helper::redact_url_credentials(&e.to_string())
            );
        }
    }

    if sync_offsite {
        let state_c = state.clone();
        state.task_manager.spawn_limited(async move {
            if let Err(e) = sync_event_evidence_offsite(&state_c, ev.id).await {
                tracing::warn!(
                    "Offsite sync event #{} failed: {}",
                    ev.id,
                    crate::utils::crypto_helper::redact_url_credentials(&e.to_string())
                );
            }
        });
    }
}

pub async fn dispatch_infra_alert(
    state: &AppState,
    trigger_type: &str,
    title: &str,
    message: &str,
    now_ms: i64,
) {
    let Ok(mode_state) = read_alert_mode_state(state) else {
        return;
    };
    let Ok(rules) = list_alert_rules(state) else {
        return;
    };
    let ctx = AlertEvalContext {
        camera_id: None,
        zone_id: None,
        event_type: trigger_type.to_string(),
        label: trigger_type.to_string(),
        confidence: 1.0,
        alert_mode: mode_state.alert_mode,
        is_snoozed: mode_state.is_snoozed,
        timestamp_ms: now_ms,
    };
    let matched = evaluate_matching_rules(&rules, &ctx);
    let mut seen = HashSet::new();
    let alert = DispatchAlertPayload {
        camera_id: 0,
        camera_name: "SWatch System".to_string(),
        title: title.to_string(),
        message: message.to_string(),
        snapshot_path: None,
        clip_path: None,
        timestamp_ms: now_ms,
    };
    for rule in matched {
        for cid in rule.channel_ids {
            if !seen.insert(cid) {
                continue;
            }
            if let Ok(chan) = get_channel_decrypted(state, cid)
                && chan.enabled
                && check_and_record_cooldown(
                    state,
                    chan.id,
                    0,
                    trigger_type,
                    trigger_type,
                    chan.cooldown_secs,
                    now_ms,
                )
                .await
            {
                let _ = deliver_to_single_channel(&chan, &alert, None, None).await;
            }
        }
    }
}

async fn update_event_offsite_state(
    state: &AppState,
    event_id: i64,
    camera_id: i64,
    status: &str,
    object_key: Option<String>,
) {
    let status_c = status.to_string();
    let key_c = object_key.clone();
    let _ = state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE events SET offsite_sync_status = ?1, offsite_object_key = COALESCE(?2, offsite_object_key) \
                 WHERE id = ?3",
                params![status_c, key_c, event_id],
            )?;
            Ok(())
        })
        .await;

    state.event_bus.publish(SystemEvent::OffsiteSyncUpdated {
        event_id,
        camera_id,
        status: status.to_string(),
        object_key,
    });
}

pub async fn sync_event_evidence_offsite(
    state: &AppState,
    event_id: i64,
) -> Result<(String, Option<String>), AppError> {
    let _upload_guard = crate::modules::system::update_apply_gate::ActiveTaskGuard::acquire(
        state.active_export_or_upload_tasks.clone(),
    );
    let ev = load_event_dispatch_row(state, event_id)?;
    let s3_plugins = list_enabled_plugins_decrypted(state, &["s3_offsite"])?;
    let Some(plugin) = s3_plugins.into_iter().next() else {
        return Err(AppError::BadRequest(
            "Chưa có plugin S3 / Cloudflare R2 nào được kích hoạt".into(),
        ));
    };
    let uploader = S3EvidenceUploader::from_plugin_config(&plugin.endpoint_url, &plugin.config)?;

    update_event_offsite_state(state, ev.id, ev.camera_id, "pending", None).await;

    let (date_str, _) = format_segment_date_time(ev.start_time_ms);
    let base_key = format!("{}/{}/{}", ev.camera_id, date_str, ev.event_uuid);

    let mut uploaded_primary: Option<String> = None;
    let mut last_err: Option<AppError> = None;

    if let Some(snap_bytes) =
        resolve_redacted_event_snapshot(state, ev.camera_id, ev.thumbnail_path.as_deref()).await
    {
        let jpg_key = format!("{base_key}.jpg");
        match uploader
            .put_single_object(&jpg_key, &snap_bytes, "image/jpeg")
            .await
        {
            Ok(resolved_key) => {
                uploaded_primary = Some(resolved_key);
            }
            Err(e) => last_err = Some(e),
        }
    }

    let from_ms = (ev.start_time_ms - 5_000).max(0);
    let to_ms = ev.end_time_ms.max(ev.start_time_ms + 10_000);
    if let Ok(plan) = build_splice_plan(state, ev.camera_id, from_ms, to_ms, None, false).await {
        let footer = plan.mfra_footer.clone();
        let total_len = plan.total_byte_len;
        let stream = stream_spliced_plan(plan, Some(footer)).map_err(std::io::Error::other);
        let reader: Pin<Box<dyn AsyncRead + Send>> = Box::pin(StreamReader::new(stream));
        let mp4_key = format!("{base_key}.mp4");
        match uploader.upload_evidence(&mp4_key, reader, total_len).await {
            Ok(resolved_mp4_key) => {
                uploaded_primary = Some(resolved_mp4_key);
            }
            Err(e) => last_err = Some(e),
        }
    }

    if let Some(primary_key) = uploaded_primary {
        update_event_offsite_state(
            state,
            ev.id,
            ev.camera_id,
            "synced",
            Some(primary_key.clone()),
        )
        .await;
        Ok(("synced".to_string(), Some(primary_key)))
    } else {
        update_event_offsite_state(state, ev.id, ev.camera_id, "failed", None).await;
        Err(last_err.unwrap_or_else(|| {
            AppError::NotFound(
                "Sự kiện chưa có ảnh snapshot hoặc đoạn video để tải lên Cloud".into(),
            )
        }))
    }
}

async fn flush_recent_events_offsite_emergency(state: &AppState, now_ms: i64) {
    let Ok(s3_plugins) = list_enabled_plugins_decrypted(state, &["s3_offsite"]) else {
        return;
    };
    if s3_plugins.is_empty() {
        return;
    }
    let cutoff_ms = now_ms - 10 * 60_000;
    let event_ids: Vec<i64> = state
        .pool
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id FROM events \
                 WHERE created_at >= ?1 \
                   AND offsite_sync_status IN ('none', 'pending', 'failed') \
                   AND event_type IN ('ai_object', 'tamper', 'motion', 'onvif') \
                 ORDER BY id DESC LIMIT 10",
            )?;
            let rows = stmt
                .query_map(params![cutoff_ms], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap_or_default();

    for eid in event_ids {
        let _ = sync_event_evidence_offsite(state, eid).await;
    }
}

pub fn spawn_notification_dispatcher_loop(state: AppState) -> tokio::task::JoinHandle<()> {
    let mut rx = state.event_bus.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => match ev {
                    SystemEvent::CameraEvent {
                        event_uuid,
                        event_type,
                        ..
                    } if event_type != "ai_object" => {
                        let st = state.clone();
                        state.task_manager.spawn_limited(async move {
                            let mut found_id = None;
                            for _ in 0..4 {
                                found_id = st
                                    .pool
                                    .read(|conn| {
                                        conn.query_row(
                                            "SELECT id FROM events WHERE event_uuid = ?1",
                                            params![event_uuid],
                                            |r| r.get::<_, i64>(0),
                                        )
                                        .optional()
                                        .map_err(AppError::from)
                                    })
                                    .ok()
                                    .flatten();
                                if found_id.is_some() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(60)).await;
                            }
                            if let Some(eid) = found_id {
                                dispatch_event_by_id(&st, eid).await;
                            }
                        });
                    }
                    SystemEvent::PowerAcLost {
                        battery_pct,
                        timestamp_ms,
                        ..
                    } => {
                        let st = state.clone();
                        state.task_manager.spawn_limited(async move {
                            let pct_str = battery_pct
                                .map(|p| format!("{p:.0}%"))
                                .unwrap_or_else(|| "N/A".into());
                            dispatch_infra_alert(
                                &st,
                                "ac_power_lost",
                                "Mất nguồn điện lưới AC",
                                &format!("Máy chủ đã chuyển sang pin dự phòng ({pct_str})"),
                                timestamp_ms,
                            )
                            .await;
                            flush_recent_events_offsite_emergency(&st, timestamp_ms).await;
                        });
                    }
                    SystemEvent::EmergencyBatteryFlushTriggered {
                        battery_pct,
                        timestamp_ms,
                        ..
                    } => {
                        let st = state.clone();
                        state.task_manager.spawn_limited(async move {
                            dispatch_infra_alert(
                                &st,
                                "battery_critical",
                                "Pin nguy kịch — Đã xả khẩn cấp dữ liệu",
                                &format!("Pin còn {battery_pct:.0}%, đang ưu tiên đẩy bằng chứng lên Cloud"),
                                timestamp_ms,
                            )
                            .await;
                            flush_recent_events_offsite_emergency(&st, timestamp_ms).await;
                        });
                    }
                    SystemEvent::StorageFloorReached {
                        mount_path,
                        free_percent,
                        ..
                    } => {
                        let st = state.clone();
                        state.task_manager.spawn_limited(async move {
                            dispatch_infra_alert(
                                &st,
                                "storage_floor",
                                "Cảnh báo Sàn An toàn Ổ đĩa OS",
                                &format!(
                                    "{mount_path} chỉ còn {free_percent:.1}% dung lượng trống"
                                ),
                                unix_now_ms(),
                            )
                            .await;
                        });
                    }
                    SystemEvent::DiskSmartWarning {
                        device,
                        status,
                        reason,
                        timestamp_ms,
                        ..
                    } => {
                        let st = state.clone();
                        state.task_manager.spawn_limited(async move {
                            dispatch_infra_alert(
                                &st,
                                "smart_warning",
                                &format!("Cảnh báo S.M.A.R.T: {device}"),
                                &format!("Trạng thái {status}: {reason}"),
                                timestamp_ms,
                            )
                            .await;
                        });
                    }
                    SystemEvent::RecordingStalled {
                        camera_id,
                        camera_name,
                        stalled_secs,
                        timestamp_ms,
                        ..
                    } => {
                        let st = state.clone();
                        state.task_manager.spawn_limited(async move {
                            dispatch_infra_alert(
                                &st,
                                "recording_stalled",
                                &format!("Cảnh báo kẹt ghi hình: {camera_name}"),
                                &format!(
                                    "Camera #{camera_id} ngừng ghi đĩa {stalled_secs}s — đã tự khởi động lại worker"
                                ),
                                timestamp_ms,
                            )
                            .await;
                        });
                    }
                    SystemEvent::UpdateStatusChanged {
                        state: upd_state,
                        latest_version,
                        changelog_vi,
                        changelog_en,
                        ..
                    } if upd_state == "awaiting_confirmation" || upd_state == "docker_manual" => {
                        let st = state.clone();
                        let ver = latest_version.unwrap_or_else(|| "new".to_string());
                        let summary = if changelog_vi.trim().is_empty() {
                            changelog_en
                        } else {
                            changelog_vi
                        };
                        state.task_manager.spawn_limited(async move {
                            let mode_label = if upd_state == "docker_manual" {
                                "Docker (Cập nhật thủ công)"
                            } else {
                                "Chờ Admin xác nhận trên Dashboard"
                            };
                            dispatch_infra_alert(
                                &st,
                                "system_update",
                                &format!("SWatch có bản cập nhật mới v{ver}"),
                                &format!("{mode_label}: {summary}"),
                                unix_now_ms(),
                            )
                            .await;
                        });
                    }
                    _ => {}
                },
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    })
}
