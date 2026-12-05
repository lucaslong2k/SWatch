use std::collections::VecDeque;
use std::io::SeekFrom;
use std::path::PathBuf;

use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use bytes::Bytes;
use futures_util::stream;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::app_state::AppState;
use crate::utils::api_response::AppError;
use crate::utils::g711_decoder::{decode_alaw_to_pcm16_le, decode_ulaw_to_pcm16_le};
use crate::utils::g711_to_flac::G711Kind;

use super::fragment_stream_splicer::{
    PlaybackAudioPolicy, build_splice_plan_with_policy,
};
use super::spliced_chunk_streamer::BoxedByteStream;
use super::virtual_mp4_splicer::{ByteRangeError, parse_single_byte_range};

const WAV_HEADER_BYTES: usize = 44;
const RAW_G711_CHUNK_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone)]
enum WavPiece {
    Header(Bytes),
    DiskG711 {
        file_path: PathBuf,
        file_offset: u64,
        g711_len: usize,
        odd_start: bool,
        take_pcm_bytes: usize,
        kind: G711Kind,
    },
    SilencePcm {
        remaining_pcm_bytes: usize,
    },
}

struct WavStreamState {
    pieces: VecDeque<WavPiece>,
    active_file: Option<(PathBuf, tokio::fs::File)>,
    current_disk: Option<(PathBuf, u64, usize, bool, usize, G711Kind)>,
    current_silence: usize,
}

/// Builds a 44-byte RIFF/WAVE 16-bit PCM header with exact `data_bytes` length.
pub fn build_pcm16_wav_header(sample_rate: u32, channels: u16, data_bytes: u64) -> [u8; WAV_HEADER_BYTES] {
    let mut hdr = [0u8; WAV_HEADER_BYTES];
    let clamped_data = data_bytes.min(u64::from(u32::MAX - 36)) as u32;
    let riff_size = clamped_data.saturating_add(36);
    let block_align = channels.saturating_mul(2);
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));

    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_size.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&16u16.to_le_bytes()); // bits_per_sample
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&clamped_data.to_le_bytes());
    hdr
}

/// Streams a synchronized RIFF/WAVE PCM16LE audio fallback track for G.711 (`pcma`/`pcmu`)
/// recordings, enabling Safari/WebKit browsers without FLAC-in-MP4 support to pair
/// `?audio=strip` video with lossless G.711 -> PCM16LE audio + full `206 Partial Content`.
pub async fn build_pcm_wav_audio_response(
    state: &AppState,
    camera_id: i64,
    from_ms: i64,
    to_ms: i64,
    stream_type: Option<&str>,
    req_headers: Option<&HeaderMap>,
) -> Result<Response, AppError> {
    let plan = build_splice_plan_with_policy(
        state,
        camera_id,
        from_ms,
        to_ms,
        stream_type,
        PlaybackAudioPolicy::Original,
    )
    .await?;

    let g711_kind = plan
        .audio_codec
        .as_deref()
        .and_then(G711Kind::from_codec_str)
        .ok_or_else(|| {
            AppError::NotFound(
                "Đoạn ghi hình không sử dụng âm thanh G.711 (PCMA/PCMU) cần fallback WAV".into(),
            )
        })?;

    let (sample_rate, channels) = extract_wav_audio_meta(&plan.init_segment);

    let mut total_pcm_bytes = 0u64;
    for slice in &plan.slices {
        let raw_audio_len = slice
            .keep_payload_len
            .saturating_sub(slice.video_payload_len);
        let sil_len = slice.g711_silence_tail.map(|(_, n)| n).unwrap_or(0);
        total_pcm_bytes = total_pcm_bytes.saturating_add(((raw_audio_len + sil_len) as u64) * 2);
    }

    if total_pcm_bytes == 0 {
        return Err(AppError::NotFound(
            "Không có dữ liệu âm thanh G.711 trong khoảng thời gian đã chọn".into(),
        ));
    }

    let total_wav_len = WAV_HEADER_BYTES as u64 + total_pcm_bytes;
    let requested_range = req_headers
        .and_then(|h| h.get(header::RANGE))
        .and_then(|v| v.to_str().ok());

    let parsed_range = match requested_range {
        Some(raw) => match parse_single_byte_range(raw, total_wav_len) {
            Ok(r) => r,
            Err(ByteRangeError::Unsatisfiable) => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_RANGE, format!("bytes */{total_wav_len}"))
                    .body(Body::empty())
                    .map_err(|e| AppError::Internal(format!("Lỗi tạo response 416 WAV: {e}")));
            }
        },
        None => None,
    };

    let (range_start, range_end, status, content_range) = match parsed_range {
        Some((s, e)) => (
            s,
            e,
            StatusCode::PARTIAL_CONTENT,
            Some(format!("bytes {s}-{e}/{total_wav_len}")),
        ),
        None => (0, total_wav_len - 1, StatusCode::OK, None),
    };
    let content_len = range_end - range_start + 1;
    let header_bytes = Bytes::copy_from_slice(&build_pcm16_wav_header(
        sample_rate,
        channels,
        total_pcm_bytes,
    ));

    let body_stream = stream_wav_range(
        header_bytes,
        plan.slices,
        g711_kind,
        range_start,
        range_end,
    );

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "audio/wav")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_len.to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-SWatch-Audio-Codec", "pcm_s16le")
        .header("X-SWatch-Sample-Rate", sample_rate.to_string());

    if let Some(cr) = content_range {
        builder = builder.header(header::CONTENT_RANGE, cr);
    }

    builder
        .body(Body::from_stream(body_stream))
        .map_err(|e| AppError::Internal(format!("Lỗi tạo response WAV fallback: {e}")))
}

fn stream_wav_range(
    header_bytes: Bytes,
    slices: Vec<super::fragment_stream_splicer::QueuedGopSlice>,
    kind: G711Kind,
    range_start: u64,
    range_end: u64,
) -> BoxedByteStream {
    let req_end_excl = range_end.saturating_add(1);
    let mut pieces = VecDeque::new();
    let mut cursor = 0u64;

    // Header piece [0..44)
    let hdr_len = header_bytes.len() as u64;
    if hdr_len > range_start && 0 < req_end_excl {
        let skip = range_start as usize;
        let end = req_end_excl.min(hdr_len) as usize;
        if end > skip {
            pieces.push_back(WavPiece::Header(header_bytes.slice(skip..end)));
        }
    }
    cursor += hdr_len;

    for slice in slices {
        let raw_audio_len = slice
            .keep_payload_len
            .saturating_sub(slice.video_payload_len);
        if raw_audio_len > 0 {
            let pcm_len = (raw_audio_len as u64) * 2;
            let seg_start = cursor;
            let seg_end = seg_start + pcm_len;
            cursor = seg_end;
            if seg_end > range_start && seg_start < req_end_excl {
                let skip_pcm = range_start.saturating_sub(seg_start);
                let take_pcm = (req_end_excl.min(seg_end) - seg_start.max(range_start)) as usize;
                let skip_g711 = skip_pcm / 2;
                let odd_start = (skip_pcm & 1) == 1;
                let g711_needed = (take_pcm + usize::from(odd_start)).div_ceil(2);
                if take_pcm > 0 && g711_needed > 0 {
                    pieces.push_back(WavPiece::DiskG711 {
                        file_path: slice.file_path.clone(),
                        file_offset: slice.mdat_payload_offset
                            + slice.video_payload_len as u64
                            + skip_g711,
                        g711_len: g711_needed,
                        odd_start,
                        take_pcm_bytes: take_pcm,
                        kind,
                    });
                }
            }
        }

        if let Some((_, sil_len)) = slice.g711_silence_tail
            && sil_len > 0
        {
            let pcm_len = (sil_len as u64) * 2;
            let seg_start = cursor;
            let seg_end = seg_start + pcm_len;
            cursor = seg_end;
            if seg_end > range_start && seg_start < req_end_excl {
                let take_pcm = (req_end_excl.min(seg_end) - seg_start.max(range_start)) as usize;
                if take_pcm > 0 {
                    pieces.push_back(WavPiece::SilencePcm {
                        remaining_pcm_bytes: take_pcm,
                    });
                }
            }
        }
    }

    let st = WavStreamState {
        pieces,
        active_file: None,
        current_disk: None,
        current_silence: 0,
    };

    Box::pin(stream::unfold(st, |mut state| async move {
        loop {
            if state.current_silence > 0 {
                let n = state.current_silence.min(RAW_G711_CHUNK_BYTES * 2);
                state.current_silence -= n;
                return Some((Ok(Bytes::from(vec![0u8; n])), state));
            }

            if let Some((path, offset, rem_g711, odd_start, rem_pcm, kind)) =
                state.current_disk.take()
            {
                if rem_g711 == 0 || rem_pcm == 0 {
                    continue;
                }
                let need_open = state
                    .active_file
                    .as_ref()
                    .is_none_or(|(p, _)| *p != path);
                if need_open {
                    match tokio::fs::File::open(&path).await {
                        Ok(f) => state.active_file = Some((path.clone(), f)),
                        Err(e) => return Some((Err(e), state)),
                    }
                }
                let Some((_, ref mut file)) = state.active_file else {
                    continue;
                };
                if let Err(e) = file.seek(SeekFrom::Start(offset)).await {
                    return Some((Err(e), state));
                }
                let read_g711 = rem_g711.min(RAW_G711_CHUNK_BYTES);
                let mut raw_buf = vec![0u8; read_g711];
                match file.read_exact(&mut raw_buf).await {
                    Ok(_) => {
                        let decoded = match kind {
                            G711Kind::Alaw => decode_alaw_to_pcm16_le(&raw_buf),
                            G711Kind::Ulaw => decode_ulaw_to_pcm16_le(&raw_buf),
                        };
                        let start_idx = usize::from(odd_start);
                        let avail = decoded.len().saturating_sub(start_idx);
                        let emit = avail.min(rem_pcm);
                        let chunk = Bytes::copy_from_slice(&decoded[start_idx..start_idx + emit]);
                        let next_g711 = rem_g711 - read_g711;
                        let next_pcm = rem_pcm - emit;
                        if next_g711 > 0 && next_pcm > 0 {
                            state.current_disk = Some((
                                path,
                                offset + read_g711 as u64,
                                next_g711,
                                false,
                                next_pcm,
                                kind,
                            ));
                        }
                        return Some((Ok(chunk), state));
                    }
                    Err(e) => return Some((Err(e), state)),
                }
            }

            match state.pieces.pop_front() {
                None => return None,
                Some(WavPiece::Header(b)) => return Some((Ok(b), state)),
                Some(WavPiece::DiskG711 {
                    file_path,
                    file_offset,
                    g711_len,
                    odd_start,
                    take_pcm_bytes,
                    kind,
                }) => {
                    state.current_disk = Some((
                        file_path,
                        file_offset,
                        g711_len,
                        odd_start,
                        take_pcm_bytes,
                        kind,
                    ));
                }
                Some(WavPiece::SilencePcm {
                    remaining_pcm_bytes,
                }) => {
                    state.current_silence = remaining_pcm_bytes;
                }
            }
        }
    }))
}

fn extract_wav_audio_meta(init_bytes: &[u8]) -> (u32, u16) {
    let mut pos = 0usize;
    while pos + 8 <= init_bytes.len() {
        let sz = u32::from_be_bytes([
            init_bytes[pos],
            init_bytes[pos + 1],
            init_bytes[pos + 2],
            init_bytes[pos + 3],
        ]) as usize;
        if sz < 8 || pos + sz > init_bytes.len() {
            break;
        }
        if &init_bytes[pos + 4..pos + 8] == b"moov" {
            let moov = &init_bytes[pos + 8..pos + sz];
            let mut tp = 0usize;
            while tp + 8 <= moov.len() {
                let tsz = u32::from_be_bytes([moov[tp], moov[tp + 1], moov[tp + 2], moov[tp + 3]])
                    as usize;
                if tsz < 8 || tp + tsz > moov.len() {
                    break;
                }
                if &moov[tp + 4..tp + 8] == b"trak" {
                    let trak = &moov[tp + 8..tp + tsz];
                    if trak.windows(4).any(|w| w == b"soun") {
                        let sr = find_mdhd_timescale_in_trak(trak).unwrap_or(8_000);
                        return (sr.max(8_000), 1);
                    }
                }
                tp += tsz;
            }
        }
        pos += sz;
    }
    (8_000, 1)
}

fn find_mdhd_timescale_in_trak(trak: &[u8]) -> Option<u32> {
    let idx = trak.windows(4).position(|w| w == b"mdhd")?;
    let body = trak.get(idx + 4..)?;
    if body.len() < 16 {
        return None;
    }
    let off = if body[0] == 1 { 20 } else { 12 };
    let b = body.get(off..off + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}
