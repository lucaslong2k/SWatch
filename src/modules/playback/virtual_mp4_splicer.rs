use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use bytes::Bytes;

use crate::app_state::AppState;
use crate::utils::api_response::AppError;

use super::fragment_stream_splicer::{
    PlaybackAudioPolicy, build_splice_plan_with_policy, stream_spliced_plan,
    stream_spliced_plan_range,
};
use super::standard_mp4_muxer::splice_standard_mp4_clip_bounded;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRangeError {
    Unsatisfiable,
}

pub fn parse_single_byte_range(
    raw: &str,
    total_len: u64,
) -> Result<Option<(u64, u64)>, ByteRangeError> {
    if total_len == 0 {
        return Err(ByteRangeError::Unsatisfiable);
    }
    let trimmed = raw.trim();
    let Some(spec) = trimmed.strip_prefix("bytes=") else {
        return Ok(None);
    };
    let first = spec.split(',').next().map(str::trim).unwrap_or("");
    let Some((start_str, end_str)) = first.split_once('-') else {
        return Err(ByteRangeError::Unsatisfiable);
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().map_err(|_| ByteRangeError::Unsatisfiable)?;
        if suffix == 0 {
            return Err(ByteRangeError::Unsatisfiable);
        }
        let start = total_len.saturating_sub(suffix);
        return Ok(Some((start, total_len - 1)));
    }

    let start: u64 = start_str.parse().map_err(|_| ByteRangeError::Unsatisfiable)?;
    if start >= total_len {
        return Err(ByteRangeError::Unsatisfiable);
    }
    let end = if end_str.is_empty() {
        total_len - 1
    } else {
        let parsed_end: u64 = end_str.parse().map_err(|_| ByteRangeError::Unsatisfiable)?;
        if parsed_end < start {
            return Err(ByteRangeError::Unsatisfiable);
        }
        parsed_end.min(total_len - 1)
    };
    Ok(Some((start, end)))
}

pub async fn build_playback_or_export_response(
    state: &AppState,
    camera_id: i64,
    from_ms: i64,
    to_ms: i64,
    stream_type: Option<&str>,
    mse_compat: bool,
    as_attachment: bool,
) -> Result<Response, AppError> {
    let policy = if mse_compat {
        PlaybackAudioPolicy::BrowserFlac
    } else {
        PlaybackAudioPolicy::Original
    };
    build_playback_or_export_response_with_options(
        state,
        camera_id,
        from_ms,
        to_ms,
        stream_type,
        policy,
        as_attachment,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn build_playback_or_export_response_with_options(
    state: &AppState,
    camera_id: i64,
    from_ms: i64,
    to_ms: i64,
    stream_type: Option<&str>,
    audio_policy: PlaybackAudioPolicy,
    as_attachment: bool,
    req_headers: Option<&HeaderMap>,
) -> Result<Response, AppError> {
    let plan = build_splice_plan_with_policy(
        state,
        camera_id,
        from_ms,
        to_ms,
        stream_type,
        audio_policy,
    )
    .await?;

    let video_codec = plan.video_codec.clone();
    let audio_codec = plan.audio_codec.clone().unwrap_or_else(|| "none".into());
    let total_ms = plan.total_duration_ms;
    let actual_end_ms = plan.actual_end_ms;
    let total_byte_len = plan.total_byte_len;
    let stripped = plan.audio_mse_stripped;
    let remuxed_flac = plan.audio_remuxed_flac;
    let footer = plan.mfra_footer.clone();

    let requested_range = req_headers
        .and_then(|h| h.get(header::RANGE))
        .and_then(|v| v.to_str().ok());

    let parsed_range = match requested_range {
        Some(raw) => match parse_single_byte_range(raw, total_byte_len) {
            Ok(r) => r,
            Err(ByteRangeError::Unsatisfiable) => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_RANGE, format!("bytes */{total_byte_len}"))
                    .body(Body::empty())
                    .map_err(|e| AppError::Internal(format!("Lỗi tạo response 416: {e}")));
            }
        },
        None => None,
    };

    let (status, content_len, content_range, body_stream) = if let Some((start, end)) = parsed_range {
        let len = end - start + 1;
        let stream = stream_spliced_plan_range(plan, Some(footer), start, end);
        (
            StatusCode::PARTIAL_CONTENT,
            len,
            Some(format!("bytes {start}-{end}/{total_byte_len}")),
            stream,
        )
    } else {
        let stream = stream_spliced_plan(plan, Some(footer));
        (StatusCode::OK, total_byte_len, None, stream)
    };

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_len.to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-SWatch-Container", "fmp4")
        .header("X-SWatch-Video-Codec", video_codec)
        .header("X-SWatch-Audio-Codec", audio_codec)
        .header("X-SWatch-Duration-Ms", total_ms.to_string())
        .header("X-SWatch-Actual-End-Ms", actual_end_ms.to_string())
        .header("X-SWatch-G711-Stripped", if stripped { "1" } else { "0" })
        .header(
            "X-SWatch-G711-Remuxed",
            if remuxed_flac { "flac" } else { "0" },
        );

    if let Some(cr) = content_range {
        builder = builder.header(header::CONTENT_RANGE, cr);
    }

    if as_attachment {
        let filename = format!("swatch_cam{camera_id}_{from_ms}_{to_ms}.mp4");
        builder = builder.header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        );
    }

    builder
        .body(Body::from_stream(body_stream))
        .map_err(|e| AppError::Internal(format!("Lỗi tạo response MP4 stream: {e}")))
}

pub async fn splice_clip_bytes_bounded(
    state: &AppState,
    camera_id: i64,
    from_ms: i64,
    to_ms: i64,
    max_bytes: usize,
) -> Result<Bytes, AppError> {
    splice_standard_mp4_clip_bounded(state, camera_id, from_ms, to_ms, max_bytes).await
}
