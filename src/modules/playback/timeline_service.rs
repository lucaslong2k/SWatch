use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{CameraAction, authorize_camera_action};
use crate::utils::api_response::AppError;
use crate::utils::path_validator::resolve_inside_base;

const MIN_VALID_SEGMENT_BYTES: u64 = 64;

#[derive(Debug, Deserialize)]
pub struct TimelineQuery {
    #[serde(alias = "from_ms")]
    pub from: i64,
    #[serde(alias = "to_ms")]
    pub to: i64,
    pub stream: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimelineBand {
    pub start_ms: i64,
    pub end_ms: i64,
    pub kind: String,
    pub max_severity: i64,
    pub segment_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimelineSegmentSummary {
    pub id: i64,
    pub stream_type: String,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub duration_ms: i64,
    pub size_bytes: i64,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub width: i64,
    pub height: i64,
    pub has_events: bool,
    pub max_event_severity: i64,
    pub is_pinned: bool,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimelineEventMarker {
    pub id: i64,
    pub segment_id: Option<i64>,
    pub event_type: String,
    pub label: String,
    pub severity: String,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub is_pinned: bool,
}

#[derive(Debug, Serialize)]
pub struct TimelineResponse {
    pub camera_id: i64,
    pub stream: String,
    pub from_ms: i64,
    pub to_ms: i64,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub total_duration_ms: i64,
    pub bands: Vec<TimelineBand>,
    pub segments: Vec<TimelineSegmentSummary>,
    pub events: Vec<TimelineEventMarker>,
}

struct TimelineSegmentCandidate {
    summary: TimelineSegmentSummary,
    mount_path: String,
    relative_path: String,
}

fn classify_segment_band_kind(seg: &TimelineSegmentSummary) -> &'static str {
    if seg.is_pinned {
        "pinned"
    } else if seg.has_events {
        "event"
    } else if seg.status == "recovered" {
        "recovered"
    } else {
        "continuous"
    }
}

fn query_segment_candidates(
    conn: &rusqlite::Connection,
    camera_id: i64,
    stream_filter: &str,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<TimelineSegmentCandidate>, AppError> {
    let mut seg_stmt = conn.prepare(
        "SELECT r.id, r.stream_type, r.start_time_ms, r.end_time_ms, r.duration_ms, r.size_bytes, \
         r.video_codec, r.audio_codec, r.width, r.height, r.has_events, r.max_event_severity, \
         r.is_pinned, r.status, v.mount_path, r.relative_path \
         FROM recording_segments r \
         JOIN storage_volumes v ON v.id = r.volume_id \
         WHERE r.camera_id = ?1 AND r.stream_type = ?2 \
           AND (r.size_bytes > 64 OR r.status = 'in_progress') \
           AND r.end_time_ms >= ?3 AND r.start_time_ms <= ?4 \
         ORDER BY r.start_time_ms ASC",
    )?;
    let rows = seg_stmt
        .query_map(params![camera_id, stream_filter, from_ms, to_ms], |r| {
            Ok(TimelineSegmentCandidate {
                summary: TimelineSegmentSummary {
                    id: r.get(0)?,
                    stream_type: r.get(1)?,
                    start_time_ms: r.get(2)?,
                    end_time_ms: r.get(3)?,
                    duration_ms: r.get(4)?,
                    size_bytes: r.get(5)?,
                    video_codec: r.get(6)?,
                    audio_codec: r.get(7)?,
                    width: r.get(8)?,
                    height: r.get(9)?,
                    has_events: r.get::<_, i64>(10)? == 1,
                    max_event_severity: r.get(11)?,
                    is_pinned: r.get::<_, i64>(12)? == 1,
                    status: r.get(13)?,
                },
                mount_path: r.get(14)?,
                relative_path: r.get(15)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn filter_existing_segments(
    candidates: Vec<TimelineSegmentCandidate>,
) -> Vec<TimelineSegmentSummary> {
    candidates
        .into_iter()
        .filter(|cand| {
            resolve_inside_base(Path::new(&cand.mount_path), &cand.relative_path)
                .ok()
                .and_then(|abs| std::fs::metadata(&abs).ok())
                .is_some_and(|meta| meta.is_file() && meta.len() > MIN_VALID_SEGMENT_BYTES)
        })
        .map(|cand| cand.summary)
        .collect()
}

pub async fn get_camera_timeline(
    state: &AppState,
    user: &AuthUser,
    camera_id: i64,
    q: &TimelineQuery,
) -> Result<TimelineResponse, AppError> {
    authorize_camera_action(&state.pool, user, camera_id, CameraAction::ViewPlayback)?;
    if q.to <= q.from {
        return Err(AppError::BadRequest("'to' phải lớn hơn 'from'".into()));
    }

    let from_ms = q.from;
    let to_ms = q.to;
    let requested_stream = q.stream.as_deref().unwrap_or("main").to_string();
    let alt_stream = if requested_stream == "sub" {
        "main".to_string()
    } else {
        "sub".to_string()
    };

    let (primary_candidates, fallback_candidates, events) = state.pool.read(move |conn| {
        let primary = query_segment_candidates(conn, camera_id, &requested_stream, from_ms, to_ms)?;
        let fallback = query_segment_candidates(conn, camera_id, &alt_stream, from_ms, to_ms)?;

        let mut ev_stmt = conn.prepare(
            "SELECT id, segment_id, event_type, label, start_time_ms, end_time_ms, metadata_json, is_pinned \
             FROM events \
             WHERE camera_id = ?1 AND end_time_ms >= ?2 AND start_time_ms <= ?3 \
             ORDER BY start_time_ms ASC",
        )?;
        let events: Vec<TimelineEventMarker> = ev_stmt
            .query_map(params![camera_id, from_ms, to_ms], |r| {
                let event_type: String = r.get(2)?;
                let meta: String = r.get(6)?;
                let severity = serde_json::from_str::<serde_json::Value>(&meta)
                    .ok()
                    .and_then(|v| v.get("severity").and_then(|s| s.as_str()).map(ToString::to_string))
                    .unwrap_or_else(|| {
                        if event_type == "tamper" {
                            "crit".into()
                        } else {
                            "warn".into()
                        }
                    });
                Ok(TimelineEventMarker {
                    id: r.get(0)?,
                    segment_id: r.get(1)?,
                    event_type,
                    label: r.get(3)?,
                    severity,
                    start_time_ms: r.get(4)?,
                    end_time_ms: r.get(5)?,
                    is_pinned: r.get::<_, i64>(7)? == 1,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok((primary, fallback, events))
    })?;

    let preferred_stream = q.stream.as_deref().unwrap_or("main").to_string();
    let alt_name = if preferred_stream == "sub" {
        "main".to_string()
    } else {
        "sub".to_string()
    };

    let (effective_stream, segments) = tokio::task::spawn_blocking(move || {
        let primary = filter_existing_segments(primary_candidates);
        if !primary.is_empty() {
            return (preferred_stream, primary);
        }
        let secondary = filter_existing_segments(fallback_candidates);
        if !secondary.is_empty() {
            return (alt_name, secondary);
        }
        (preferred_stream, Vec::new())
    })
    .await
    .map_err(|e| AppError::Internal(format!("Lỗi kiểm tra tệp phân đoạn trên đĩa: {e}")))?;

    let mut bands: Vec<TimelineBand> = Vec::new();
    for seg in &segments {
        let eff_start = seg.start_time_ms.max(from_ms);
        let eff_end = seg.end_time_ms.max(seg.start_time_ms + 500).min(to_ms);
        let kind = classify_segment_band_kind(seg).to_string();
        if let Some(last) = bands.last_mut()
            && last.kind == kind
            && eff_start - last.end_ms <= 2_500
        {
            last.end_ms = last.end_ms.max(eff_end);
            last.max_severity = last.max_severity.max(seg.max_event_severity);
            last.segment_ids.push(seg.id);
        } else {
            bands.push(TimelineBand {
                start_ms: eff_start,
                end_ms: eff_end,
                kind,
                max_severity: seg.max_event_severity,
                segment_ids: vec![seg.id],
            });
        }
    }

    let video_codec = segments.first().map(|s| s.video_codec.clone());
    let audio_codec = segments.iter().find_map(|s| s.audio_codec.clone());
    let total_duration_ms = segments.iter().map(|s| s.duration_ms.max(0)).sum();

    Ok(TimelineResponse {
        camera_id,
        stream: effective_stream,
        from_ms,
        to_ms,
        video_codec,
        audio_codec,
        total_duration_ms,
        bands,
        segments,
        events,
    })
}
