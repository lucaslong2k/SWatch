use std::fs;
use std::io::SeekFrom;
use std::path::Path;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::app_state::AppState;
use crate::middlewares::audit_logger::log_audit_event;
use crate::middlewares::auth_guard::AuthUser;
use crate::middlewares::camera_rbac_guard::{
    CameraAction, authorize_camera_action, permitted_camera_ids,
};
use crate::utils::api_response::{ApiResponse, ApiResult, AppError};
use crate::utils::path_validator::resolve_inside_base;

#[derive(Debug, Deserialize)]
pub struct SegmentListQuery {
    pub camera_id: Option<i64>,
    pub status: Option<String>,
    pub page: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct RecordingSegmentDto {
    pub id: i64,
    pub camera_id: i64,
    pub camera_name: String,
    pub volume_id: i64,
    pub stream_type: String,
    pub relative_path: String,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
    pub duration_ms: i64,
    pub size_bytes: i64,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub width: i64,
    pub height: i64,
    pub fps: f64,
    pub is_pinned: bool,
    pub status: String,
    pub gop_count: usize,
}

#[derive(Debug, Serialize)]
pub struct SegmentListResponseDto {
    pub total: i64,
    pub page: i64,
    pub limit: i64,
    pub items: Vec<RecordingSegmentDto>,
}

#[derive(Debug, Deserialize)]
pub struct PinRequest {
    pub is_pinned: bool,
}

pub async fn handle_list_segments(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<SegmentListQuery>,
) -> ApiResult<SegmentListResponseDto> {
    if let Some(cid) = q.camera_id {
        authorize_camera_action(&state.pool, &user, cid, CameraAction::ViewPlayback)?;
    }
    let permitted = permitted_camera_ids(&state.pool, &user, CameraAction::ViewPlayback)?;
    let page = q.page.unwrap_or(1).max(1);
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = (page - 1) * limit;
    let status_filter = q
        .status
        .filter(|s| matches!(s.as_str(), "in_progress" | "completed" | "recovered"));

    let (total, mut items) = state.pool.read(|conn| {
        let mut where_parts = vec!["1=1".to_string()];
        if let Some(cid) = q.camera_id {
            where_parts.push(format!("r.camera_id = {cid}"));
        }
        if let Some(ref st) = status_filter {
            where_parts.push(format!("r.status = '{st}'"));
        }
        if let Some(ref ids) = permitted {
            if ids.is_empty() {
                return Ok((0i64, Vec::new()));
            }
            let joined = ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            where_parts.push(format!("r.camera_id IN ({joined})"));
        }
        let where_sql = where_parts.join(" AND ");
        let count_sql = format!("SELECT COUNT(*) FROM recording_segments r WHERE {where_sql}");
        let total: i64 = conn.query_row(&count_sql, [], |r| r.get(0))?;

        let list_sql = format!(
            "SELECT r.id, r.camera_id, c.name, r.volume_id, r.stream_type, r.relative_path, \
             r.start_time_ms, r.end_time_ms, r.duration_ms, r.size_bytes, r.video_codec, \
             r.audio_codec, r.width, r.height, r.fps, r.is_pinned, r.status, length(r.gop_index_blob) \
             FROM recording_segments r \
             JOIN cameras c ON c.id = r.camera_id \
             WHERE {where_sql} \
             ORDER BY r.start_time_ms DESC LIMIT ?1 OFFSET ?2"
        );
        let mut stmt = conn.prepare(&list_sql)?;
        let rows = stmt
            .query_map(params![limit, offset], |r| {
                let blob_len: i64 = r.get(17)?;
                Ok(RecordingSegmentDto {
                    id: r.get(0)?,
                    camera_id: r.get(1)?,
                    camera_name: r.get(2)?,
                    volume_id: r.get(3)?,
                    stream_type: r.get(4)?,
                    relative_path: r.get(5)?,
                    start_time_ms: r.get(6)?,
                    end_time_ms: r.get(7)?,
                    duration_ms: r.get(8)?,
                    size_bytes: r.get(9)?,
                    video_codec: r.get(10)?,
                    audio_codec: r.get(11)?,
                    width: r.get(12)?,
                    height: r.get(13)?,
                    fps: r.get(14)?,
                    is_pinned: r.get::<_, i64>(15)? == 1,
                    status: r.get(16)?,
                    gop_count: (blob_len.max(0) as usize) / 16,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((total, rows))
    })?;

    items.shrink_to_fit();
    Ok(ApiResponse::ok(
        SegmentListResponseDto {
            total,
            page,
            limit,
            items,
        },
        "OK",
    ))
}

/// Streams a recorded `.mp4` segment via Async Streaming I/O (64 KB chunks) with HTTP Range (`206`) support.
pub async fn handle_download_segment(
    State(state): State<AppState>,
    user: AuthUser,
    AxumPath(seg_id): AxumPath<i64>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let row: (i64, String, String) = state.pool.read(|conn| {
        conn.query_row(
            "SELECT r.camera_id, r.relative_path, v.mount_path \
             FROM recording_segments r \
             JOIN storage_volumes v ON v.id = r.volume_id \
             WHERE r.id = ?1",
            params![seg_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound("Không tìm thấy phân đoạn ghi hình".into()))
    })?;

    let (camera_id, rel_path, mount_path) = row;
    let can_play =
        authorize_camera_action(&state.pool, &user, camera_id, CameraAction::ViewPlayback).is_ok();
    let can_export =
        authorize_camera_action(&state.pool, &user, camera_id, CameraAction::Export).is_ok();
    if !can_play && !can_export {
        return Err(AppError::Forbidden(
            "Không có quyền tải phân đoạn ghi hình của camera này".into(),
        ));
    }

    let abs_path = resolve_inside_base(Path::new(&mount_path), &rel_path)?;
    let mut file = tokio::fs::File::open(&abs_path)
        .await
        .map_err(|_| AppError::NotFound("Tệp video không còn tồn tại trên đĩa".into()))?;
    let total_size = file.metadata().await?.len();

    let filename = abs_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("segment.mp4");

    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && let Some((start, end)) = parse_http_range(range_hdr, total_size)
    {
        let length = end - start + 1;
        file.seek(SeekFrom::Start(start)).await?;
        let limited = file.take(length);
        let stream = ReaderStream::with_capacity(limited, 64 * 1024);
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, "video/mp4")
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, length.to_string())
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total_size}"),
            )
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            )
            .body(Body::from_stream(stream))
            .map_err(|e| AppError::Internal(e.to_string()));
    }

    let stream = ReaderStream::with_capacity(file, 64 * 1024);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, total_size.to_string())
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .body(Body::from_stream(stream))
        .map_err(|e| AppError::Internal(e.to_string()))
}

fn parse_http_range(header_val: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = header_val.strip_prefix("bytes=")?;
    let (s_str, e_str) = spec.split_once('-')?;
    let start = s_str.trim().parse::<u64>().ok()?;
    let end = if e_str.trim().is_empty() {
        total_len - 1
    } else {
        e_str.trim().parse::<u64>().ok()?.min(total_len - 1)
    };
    if start <= end && start < total_len {
        Some((start, end))
    } else {
        None
    }
}

pub async fn handle_pin_segment(
    State(state): State<AppState>,
    user: AuthUser,
    AxumPath(seg_id): AxumPath<i64>,
    Json(req): Json<PinRequest>,
) -> ApiResult<()> {
    let cam_id: i64 = state.pool.read(|conn| {
        conn.query_row(
            "SELECT camera_id FROM recording_segments WHERE id = ?1",
            params![seg_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound("Không tìm thấy phân đoạn".into()))
    })?;
    authorize_camera_action(&state.pool, &user, cam_id, CameraAction::Configure)?;

    let pinned_int = i64::from(req.is_pinned);
    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE recording_segments SET is_pinned = ?1 WHERE id = ?2",
                params![pinned_int, seg_id],
            )?;
            Ok(())
        })
        .await?;

    log_audit_event(
        &state.writer,
        Some(user.user_id),
        user.username,
        "recording",
        if req.is_pinned {
            "segment_pinned"
        } else {
            "segment_unpinned"
        },
        Some(seg_id.to_string()),
        user.client_ip,
        json!({}),
    );

    Ok(ApiResponse::ok((), "Đã cập nhật trạng thái khóa phân đoạn"))
}

pub async fn handle_delete_segment(
    State(state): State<AppState>,
    user: AuthUser,
    AxumPath(seg_id): AxumPath<i64>,
) -> ApiResult<()> {
    let row: (i64, String, String) = state.pool.read(|conn| {
        conn.query_row(
            "SELECT r.camera_id, r.relative_path, v.mount_path \
             FROM recording_segments r JOIN storage_volumes v ON v.id = r.volume_id \
             WHERE r.id = ?1",
            params![seg_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound("Không tìm thấy phân đoạn".into()))
    })?;
    let (cam_id, rel_path, mount_path) = row;
    authorize_camera_action(&state.pool, &user, cam_id, CameraAction::Configure)?;

    if let Ok(abs) = resolve_inside_base(Path::new(&mount_path), &rel_path)
        && abs.exists()
    {
        let _ = fs::remove_file(&abs);
    }

    state
        .writer
        .exec_immediate(move |conn| {
            conn.execute(
                "DELETE FROM recording_segments WHERE id = ?1",
                params![seg_id],
            )?;
            Ok(())
        })
        .await?;

    Ok(ApiResponse::ok((), "Đã xóa phân đoạn"))
}
