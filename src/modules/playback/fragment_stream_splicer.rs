use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use rusqlite::params;

use crate::app_state::AppState;
use crate::modules::storage::micro_fmp4_writer::build_mfra_box;
use crate::utils::api_response::AppError;
use crate::utils::g711_to_flac::{G711Kind, G711ToFlacRemuxer, GopFlacRemuxSpec};
use crate::utils::path_validator::resolve_inside_base;

pub(super) const IO_CHUNK_BYTES: usize = 64 * 1024;
const INIT_HEADER_SCAN_BYTES: usize = 128 * 1024;
const MAX_MOOF_HEADER_BYTES: usize = 4 * 1024 * 1024;
const MIN_VALID_SEGMENT_BYTES: u64 = 64;
pub(super) const VIDEO_TIMESCALE: u64 = 90_000;
const MAX_VALID_GOP_TICKS_90K: u64 = VIDEO_TIMESCALE * 120;
pub(super) const FALLBACK_VIDEO_SAMPLE_TICKS: u32 = 3_600;
pub(super) const FALLBACK_AUDIO_SAMPLE_TICKS: u32 = 160;

pub(super) static PCMA_SILENCE_64K: [u8; IO_CHUNK_BYTES] = [0xD5; IO_CHUNK_BYTES];
pub(super) static PCMU_SILENCE_64K: [u8; IO_CHUNK_BYTES] = [0xFF; IO_CHUNK_BYTES];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackAudioPolicy {
    Original,
    BrowserFlac,
    StripAudio,
}

#[derive(Debug, Clone)]
pub struct QueuedGopSlice {
    pub file_path: PathBuf,
    pub mdat_payload_offset: u64,
    pub video_payload_len: usize,
    pub keep_payload_len: usize,
    pub flac_remux: Option<GopFlacRemuxSpec>,
    pub g711_silence_tail: Option<(u8, usize)>,
    pub rewritten_prefix: Bytes,
    pub out_frag_size: usize,
    pub video_ticks: u64,
    pub dur_ms: u16,
}

#[derive(Debug)]
pub struct SplicedSegmentPlan {
    pub init_segment: Bytes,
    pub slices: Vec<QueuedGopSlice>,
    pub mfra_footer: Bytes,
    pub total_byte_len: u64,
    pub total_duration_ms: u64,
    pub actual_end_ms: i64,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub audio_mse_stripped: bool,
    pub audio_remuxed_flac: bool,
}

#[derive(Debug)]
struct SegmentDbRow {
    relative_path: String,
    mount_path: String,
    start_time_ms: i64,
    audio_codec: Option<String>,
    video_codec: String,
    gop_index_blob: Vec<u8>,
}

struct CandidateSlice {
    file_path: PathBuf,
    moof_offset: u64,
    dur_ms: u16,
    end_ms: i64,
    video_codec: String,
    audio_codec: Option<String>,
}

struct ValidatedSegment {
    row: SegmentDbRow,
    raw_init: Vec<u8>,
    video_stsd: Option<Vec<u8>>,
    audio_meta: Option<InitAudioMeta>,
    candidates: Vec<CandidateSlice>,
}

#[derive(Debug, Clone)]
pub(super) struct InitAudioMeta {
    pub(super) timescale: u32,
    pub(super) channels: u16,
    pub(super) fourcc: [u8; 4],
}

pub async fn build_splice_plan(
    state: &AppState,
    camera_id: i64,
    from_ms: i64,
    to_ms: i64,
    stream_type: Option<&str>,
    mse_compat: bool,
) -> Result<SplicedSegmentPlan, AppError> {
    let policy = if mse_compat {
        PlaybackAudioPolicy::BrowserFlac
    } else {
        PlaybackAudioPolicy::Original
    };
    build_splice_plan_with_policy(state, camera_id, from_ms, to_ms, stream_type, policy).await
}

fn query_splice_rows(
    conn: &rusqlite::Connection,
    camera_id: i64,
    stream_type: Option<&str>,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<SegmentDbRow>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT r.relative_path, v.mount_path, r.start_time_ms, r.audio_codec, r.video_codec, r.gop_index_blob \
         FROM recording_segments r \
         JOIN storage_volumes v ON v.id = r.volume_id \
         WHERE r.camera_id = ?1 \
           AND (?2 IS NULL OR r.stream_type = ?2) \
           AND r.end_time_ms >= ?3 AND r.start_time_ms <= ?4 \
         ORDER BY r.start_time_ms ASC",
    )?;
    let out = stmt
        .query_map(params![camera_id, stream_type, from_ms, to_ms], |r| {
            Ok(SegmentDbRow {
                relative_path: r.get(0)?,
                mount_path: r.get(1)?,
                start_time_ms: r.get(2)?,
                audio_codec: r.get(3)?,
                video_codec: r.get(4)?,
                gop_index_blob: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(out)
}

pub async fn build_splice_plan_with_policy(
    state: &AppState,
    camera_id: i64,
    from_ms: i64,
    to_ms: i64,
    stream_type: Option<&str>,
    audio_policy: PlaybackAudioPolicy,
) -> Result<SplicedSegmentPlan, AppError> {
    if to_ms <= from_ms {
        return Err(AppError::BadRequest("'to' phải lớn hơn 'from'".into()));
    }
    let stype = stream_type.map(ToString::to_string);
    let alt_stype = stype
        .as_deref()
        .map(|s| if s == "sub" { "main" } else { "sub" }.to_string());

    let (primary_rows, fallback_rows) = state.pool.read(move |conn| {
        let primary = query_splice_rows(conn, camera_id, stype.as_deref(), from_ms, to_ms)?;
        let fallback = if let Some(ref alt) = alt_stype {
            query_splice_rows(conn, camera_id, Some(alt.as_str()), from_ms, to_ms)?
        } else {
            Vec::new()
        };
        Ok((primary, fallback))
    })?;

    if primary_rows.is_empty() && fallback_rows.is_empty() {
        return Err(AppError::NotFound(
            "Không tìm thấy dữ liệu ghi hình trong khoảng thời gian đã chọn".into(),
        ));
    }

    state
        .task_manager
        .run_limited(async move {
            tokio::task::spawn_blocking(move || {
                if !primary_rows.is_empty() {
                    match build_splice_plan_blocking(primary_rows, from_ms, to_ms, audio_policy) {
                        Ok(plan) => return Ok(plan),
                        Err(AppError::NotFound(_)) if !fallback_rows.is_empty() => {}
                        Err(err) => return Err(err),
                    }
                }
                build_splice_plan_blocking(fallback_rows, from_ms, to_ms, audio_policy)
            })
            .await
            .map_err(|e| AppError::Internal(format!("Lỗi tác vụ ghép luồng MP4: {e}")))?
        })
        .await
}

fn collect_file_candidates(
    row: &SegmentDbRow,
    safe_path: &Path,
    from_ms: i64,
    to_ms: i64,
    force_scan: bool,
) -> Vec<CandidateSlice> {
    let mut out = Vec::new();
    let gop_tuples = parse_gop_index_tuples(&row.gop_index_blob);
    if !force_scan && !gop_tuples.is_empty() {
        let mut cursor_ms = row.start_time_ms;
        for (moof_off, frag_sz, dur_ms) in gop_tuples {
            let dur = dur_ms.max(1);
            let gop_end = cursor_ms.saturating_add(i64::from(dur));
            if gop_end >= from_ms && cursor_ms <= to_ms && frag_sz > 16 {
                out.push(CandidateSlice {
                    file_path: safe_path.to_path_buf(),
                    moof_offset: moof_off,
                    dur_ms: dur,
                    end_ms: gop_end,
                    video_codec: row.video_codec.clone(),
                    audio_codec: row.audio_codec.clone(),
                });
            }
            cursor_ms = gop_end;
        }
        return out;
    }

    if let Ok(scanned) = scan_file_moof_mdat_slices_sync(safe_path)
        && !scanned.is_empty()
    {
        for (idx, (off, _sz)) in scanned.into_iter().enumerate() {
            let gop_end = row
                .start_time_ms
                .saturating_add(((idx as i64) + 1).saturating_mul(2_000));
            out.push(CandidateSlice {
                file_path: safe_path.to_path_buf(),
                moof_offset: off,
                dur_ms: 2_000,
                end_ms: gop_end,
                video_codec: row.video_codec.clone(),
                audio_codec: row.audio_codec.clone(),
            });
        }
    }
    out
}

fn build_splice_plan_blocking(
    rows: Vec<SegmentDbRow>,
    from_ms: i64,
    to_ms: i64,
    audio_policy: PlaybackAudioPolicy,
) -> Result<SplicedSegmentPlan, AppError> {
    let mut existing_rows: Vec<(SegmentDbRow, PathBuf)> = Vec::with_capacity(rows.len());
    for row in rows {
        let base_dir = PathBuf::from(&row.mount_path);
        let safe_path = resolve_inside_base(&base_dir, &row.relative_path)?;
        let valid_file = std::fs::metadata(&safe_path)
            .ok()
            .is_some_and(|m| m.is_file() && m.len() > MIN_VALID_SEGMENT_BYTES);
        if valid_file {
            existing_rows.push((row, safe_path));
        }
    }
    if existing_rows.is_empty() {
        return Err(AppError::NotFound(
            "Không tìm thấy tệp ghi hình hợp lệ trên đĩa trong khoảng thời gian yêu cầu".into(),
        ));
    }

    let mut validated: Vec<ValidatedSegment> = Vec::with_capacity(existing_rows.len());
    for (row, safe_path) in &existing_rows {
        let cands = collect_file_candidates(row, safe_path, from_ms, to_ms, false);
        if cands.is_empty() {
            continue;
        }
        let Ok(raw_init) = read_ftyp_moov_prefix_sync(safe_path) else {
            continue;
        };
        let video_stsd = extract_init_video_stsd(&raw_init);
        let audio_meta = extract_init_audio_meta(&raw_init);
        validated.push(ValidatedSegment {
            row: SegmentDbRow {
                relative_path: row.relative_path.clone(),
                mount_path: row.mount_path.clone(),
                start_time_ms: row.start_time_ms,
                audio_codec: row.audio_codec.clone(),
                video_codec: row.video_codec.clone(),
                gop_index_blob: Vec::new(),
            },
            raw_init,
            video_stsd,
            audio_meta,
            candidates: cands,
        });
    }

    if validated.is_empty() {
        for (row, safe_path) in &existing_rows {
            let cands = collect_file_candidates(row, safe_path, from_ms, to_ms, true);
            if cands.is_empty() {
                continue;
            }
            let Ok(raw_init) = read_ftyp_moov_prefix_sync(safe_path) else {
                continue;
            };
            let video_stsd = extract_init_video_stsd(&raw_init);
            let audio_meta = extract_init_audio_meta(&raw_init);
            validated.push(ValidatedSegment {
                row: SegmentDbRow {
                    relative_path: row.relative_path.clone(),
                    mount_path: row.mount_path.clone(),
                    start_time_ms: row.start_time_ms,
                    audio_codec: row.audio_codec.clone(),
                    video_codec: row.video_codec.clone(),
                    gop_index_blob: Vec::new(),
                },
                raw_init,
                video_stsd,
                audio_meta,
                candidates: cands,
            });
        }
    }

    if validated.is_empty() {
        return Err(AppError::NotFound(
            "Không có đoạn GOP nào khả dụng trong khoảng thời gian yêu cầu".into(),
        ));
    }

    let first_video_codec = validated[0].row.video_codec.clone();
    let first_video_stsd = validated[0].video_stsd.clone();
    let mut locked_audio_sig: Option<([u8; 4], u32, u16)> = None;
    let mut compat_run: Vec<ValidatedSegment> = Vec::with_capacity(validated.len());

    for seg in validated {
        if seg.row.video_codec != first_video_codec || seg.video_stsd != first_video_stsd {
            break;
        }
        if audio_policy != PlaybackAudioPolicy::StripAudio
            && let Some(ref am) = seg.audio_meta
        {
            let sig = (am.fourcc, am.timescale, am.channels);
            if let Some(expected) = locked_audio_sig {
                if sig != expected {
                    break;
                }
            } else {
                locked_audio_sig = Some(sig);
            }
        }
        compat_run.push(seg);
    }

    let dominant_audio_codec = if audio_policy == PlaybackAudioPolicy::StripAudio {
        None
    } else {
        compat_run
            .iter()
            .find(|s| s.row.audio_codec.is_some() && s.audio_meta.is_some())
            .and_then(|s| s.row.audio_codec.clone())
            .or_else(|| {
                compat_run
                    .iter()
                    .find(|s| s.row.audio_codec.is_some())
                    .and_then(|s| s.row.audio_codec.clone())
            })
    };

    let header_idx = compat_run
        .iter()
        .position(|s| {
            dominant_audio_codec.is_some()
                && s.row.audio_codec == dominant_audio_codec
                && s.audio_meta.is_some()
        })
        .or_else(|| {
            compat_run
                .iter()
                .position(|s| dominant_audio_codec.is_some() && s.audio_meta.is_some())
        })
        .unwrap_or(0);

    let raw_init = compat_run[header_idx].raw_init.clone();
    let init_audio_meta = compat_run[header_idx].audio_meta.clone();

    let g711_init_kind = init_audio_meta
        .as_ref()
        .and_then(|m| G711Kind::from_codec_str(&String::from_utf8_lossy(&m.fourcc)))
        .or_else(|| {
            dominant_audio_codec
                .as_deref()
                .and_then(G711Kind::from_codec_str)
        });

    let remux_to_flac = audio_policy == PlaybackAudioPolicy::BrowserFlac
        && init_audio_meta.is_some()
        && g711_init_kind.is_some();
    let strip_all_audio =
        audio_policy == PlaybackAudioPolicy::StripAudio || init_audio_meta.is_none();

    let mut candidates: Vec<CandidateSlice> = Vec::new();
    for seg in compat_run {
        candidates.extend(seg.candidates);
    }

    if candidates.is_empty() {
        return Err(AppError::NotFound(
            "Không có đoạn GOP nào khả dụng trong khoảng thời gian yêu cầu".into(),
        ));
    }

    let audio_timescale = init_audio_meta
        .as_ref()
        .map(|m| m.timescale.max(8_000))
        .unwrap_or(8_000);
    let audio_channels = init_audio_meta
        .as_ref()
        .map(|m| m.channels.clamp(1, 8))
        .unwrap_or(1);

    let mut slices = Vec::with_capacity(candidates.len());
    let mut seq_num = 1u32;
    let mut video_decode_time = 0u64;
    let mut audio_decode_time = 0u64;
    let mut fallback_dur_ms = 0u64;
    let mut max_slice_end_ms: Option<i64> = None;
    let mut slice_timelines: Vec<(u64, Option<u64>)> = Vec::with_capacity(candidates.len());
    let mut cached_reader: Option<(PathBuf, std::fs::File, u64)> = None;

    for cand in candidates {
        if cand.video_codec != first_video_codec {
            continue;
        }
        let reopen = cached_reader
            .as_ref()
            .is_none_or(|(p, _, _)| *p != cand.file_path);
        if reopen {
            let Ok(f) = std::fs::File::open(&cand.file_path) else {
                continue;
            };
            let Ok(file_len) = f.metadata().map(|m| m.len()) else {
                continue;
            };
            cached_reader = Some((cand.file_path.clone(), f, file_len));
        }
        let Some((_, ref mut file, file_len)) = cached_reader else {
            continue;
        };

        if cand.moof_offset + 16 > file_len {
            continue;
        }
        if file.seek(SeekFrom::Start(cand.moof_offset)).is_err() {
            continue;
        }
        let mut hdr = [0u8; 8];
        if file.read_exact(&mut hdr).is_err() {
            continue;
        }
        let moof_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        if &hdr[4..8] != b"moof"
            || !(16..=MAX_MOOF_HEADER_BYTES).contains(&moof_len)
            || cand.moof_offset + moof_len as u64 + 8 > file_len
        {
            continue;
        }

        let mut moof_buf = vec![0u8; moof_len];
        moof_buf[..8].copy_from_slice(&hdr);
        if file.read_exact(&mut moof_buf[8..]).is_err() {
            continue;
        }

        let mut mdat_hdr = [0u8; 8];
        if file.read_exact(&mut mdat_hdr).is_err() {
            continue;
        }
        let mdat_len =
            u32::from_be_bytes([mdat_hdr[0], mdat_hdr[1], mdat_hdr[2], mdat_hdr[3]]) as u64;
        if &mdat_hdr[4..8] != b"mdat" || mdat_len < 8 {
            continue;
        }
        let avail_payload = file_len.saturating_sub(cand.moof_offset + moof_len as u64 + 8);
        let mdat_payload_len = (mdat_len.saturating_sub(8)).min(avail_payload) as usize;
        let mdat_payload_offset = cand.moof_offset + moof_len as u64 + 8;
        let fallback_v_ticks = ((u64::from(cand.dur_ms.max(1)) * VIDEO_TIMESCALE) / 1_000).max(1);

        if remux_to_flac && let Some(default_g711) = g711_init_kind {
            let cand_g711 = cand
                .audio_codec
                .as_deref()
                .and_then(G711Kind::from_codec_str)
                .unwrap_or(default_g711);
            let parsed = inspect_moof_for_flac(
                &moof_buf,
                mdat_payload_len,
                seq_num,
                video_decode_time,
            );
            let Some(parsed) = parsed else {
                continue;
            };
            let effective_v_ticks = if parsed.video_ticks > 0 {
                parsed.video_ticks
            } else {
                fallback_v_ticks
            };
            let next_video_90k = video_decode_time.saturating_add(effective_v_ticks);
            let expected_next_audio = scale_ticks(next_video_90k, u64::from(audio_timescale));
            let expected_this_gop = expected_next_audio.saturating_sub(audio_decode_time);
            let raw_audio_bytes = if cand.audio_codec.is_some() && parsed.has_audio {
                parsed
                    .audio_bytes
                    .min(mdat_payload_len.saturating_sub(parsed.video_bytes))
            } else {
                0
            };
            let raw_samples_per_ch =
                (raw_audio_bytes / usize::from(audio_channels.max(1))) as u64;

            let min_gap = u64::from(audio_timescale) / 25;
            let valid_gop_timeline = effective_v_ticks <= MAX_VALID_GOP_TICKS_90K;
            let total_samples_per_ch = if !valid_gop_timeline {
                raw_samples_per_ch
            } else if raw_samples_per_ch == 0 {
                expected_this_gop
            } else if expected_this_gop > raw_samples_per_ch {
                let deficit = expected_this_gop - raw_samples_per_ch;
                if deficit >= min_gap {
                    expected_this_gop
                } else {
                    raw_samples_per_ch
                }
            } else if raw_samples_per_ch
                > expected_this_gop.saturating_add(u64::from(audio_timescale) * 5)
            {
                expected_this_gop
            } else {
                raw_samples_per_ch
            };

            let (spec, frame_sizes) = G711ToFlacRemuxer::plan_gop_spec(
                cand_g711,
                audio_timescale,
                audio_channels,
                audio_decode_time,
                mdat_payload_offset + parsed.video_bytes as u64,
                raw_audio_bytes,
                total_samples_per_ch,
            );
            let actual_flac_samples: u64 = spec.block_samples.iter().map(|&b| u64::from(b)).sum();
            let rewritten_prefix = build_flac_moof_and_mdat_prefix(
                &parsed,
                audio_decode_time,
                &spec.block_samples,
                &frame_sizes,
                spec.out_audio_bytes,
            );
            let out_frag_size = rewritten_prefix.len() + parsed.video_bytes + spec.out_audio_bytes;

            slice_timelines.push((
                video_decode_time,
                if !spec.block_samples.is_empty() {
                    Some(audio_decode_time)
                } else {
                    None
                },
            ));

            seq_num = seq_num.saturating_add(1);
            video_decode_time = next_video_90k;
            audio_decode_time = if valid_gop_timeline {
                audio_decode_time.saturating_add(actual_flac_samples)
            } else {
                expected_next_audio
            };
            fallback_dur_ms += u64::from(cand.dur_ms.max(1));
            max_slice_end_ms = Some(max_slice_end_ms.map_or(cand.end_ms, |p| p.max(cand.end_ms)));

            slices.push(QueuedGopSlice {
                file_path: cand.file_path,
                mdat_payload_offset,
                video_payload_len: parsed.video_bytes,
                keep_payload_len: parsed.video_bytes,
                flac_remux: Some(spec),
                g711_silence_tail: None,
                rewritten_prefix: Bytes::from(rewritten_prefix),
                out_frag_size,
                video_ticks: effective_v_ticks,
                dur_ms: cand.dur_ms,
            });
            continue;
        }

        let audio_incompatible =
            dominant_audio_codec.is_some() && cand.audio_codec != dominant_audio_codec;
        let strip_this = strip_all_audio || audio_incompatible;
        let (rewritten_prefix, keep_payload_len, v_ticks, a_ticks, has_audio, video_bytes) =
            rewrite_moof_and_mdat_prefix(
                &moof_buf,
                mdat_payload_len,
                seq_num,
                video_decode_time,
                audio_decode_time,
                strip_this,
            );
        if rewritten_prefix.is_empty() {
            continue;
        }
        let effective_v_ticks = if v_ticks > 0 { v_ticks } else { fallback_v_ticks };
        let next_video_90k = video_decode_time.saturating_add(effective_v_ticks);

        if !strip_all_audio
            && !has_audio
            && effective_v_ticks <= MAX_VALID_GOP_TICKS_90K
            && let Some(default_g711) = g711_init_kind
            && let Some(parsed) =
                inspect_moof_for_flac(&moof_buf, mdat_payload_len, seq_num, video_decode_time)
        {
            let expected_next_audio = scale_ticks(next_video_90k, u64::from(audio_timescale));
            let expected_this_gop = expected_next_audio.saturating_sub(audio_decode_time);
            if expected_this_gop > 0 {
                let ch = usize::from(audio_channels.max(1));
                let max_samples_chunk = (1024 / ch).max(1) as u64;
                let mut block_samples = Vec::new();
                let mut frame_sizes = Vec::new();
                let mut rem = expected_this_gop;
                let mut out_audio_bytes = 0usize;
                while rem > 0 {
                    let s = rem.min(max_samples_chunk) as u32;
                    let sz = (s as usize) * ch;
                    block_samples.push(s);
                    frame_sizes.push(sz as u32);
                    out_audio_bytes += sz;
                    rem -= u64::from(s);
                }
                let synth_prefix = build_flac_moof_and_mdat_prefix(
                    &parsed,
                    audio_decode_time,
                    &block_samples,
                    &frame_sizes,
                    out_audio_bytes,
                );
                let out_frag_size = synth_prefix.len() + parsed.video_bytes + out_audio_bytes;
                let silence_byte = match default_g711 {
                    G711Kind::Alaw => 0xD5u8,
                    G711Kind::Ulaw => 0xFFu8,
                };
                slice_timelines.push((video_decode_time, Some(audio_decode_time)));
                seq_num = seq_num.saturating_add(1);
                video_decode_time = next_video_90k;
                audio_decode_time = audio_decode_time.saturating_add(expected_this_gop);
                fallback_dur_ms += u64::from(cand.dur_ms.max(1));
                max_slice_end_ms =
                    Some(max_slice_end_ms.map_or(cand.end_ms, |p| p.max(cand.end_ms)));
                slices.push(QueuedGopSlice {
                    file_path: cand.file_path,
                    mdat_payload_offset,
                    video_payload_len: parsed.video_bytes,
                    keep_payload_len: parsed.video_bytes,
                    flac_remux: None,
                    g711_silence_tail: Some((silence_byte, out_audio_bytes)),
                    rewritten_prefix: Bytes::from(synth_prefix),
                    out_frag_size,
                    video_ticks: effective_v_ticks,
                    dur_ms: cand.dur_ms,
                });
                continue;
            }
        }

        let out_frag_size = rewritten_prefix.len() + keep_payload_len;

        slice_timelines.push((
            video_decode_time,
            if has_audio {
                Some(audio_decode_time)
            } else {
                None
            },
        ));

        let mut next_audio_time = audio_decode_time.saturating_add(a_ticks);
        if !strip_all_audio {
            let expected_next_audio = scale_ticks(next_video_90k, u64::from(audio_timescale));
            let min_gap = u64::from(audio_timescale) / 25;
            if !has_audio
                || expected_next_audio.saturating_sub(next_audio_time) >= min_gap
                || next_audio_time.saturating_sub(expected_next_audio)
                    > u64::from(audio_timescale) * 5
            {
                next_audio_time = expected_next_audio;
            }
        }

        seq_num = seq_num.saturating_add(1);
        video_decode_time = next_video_90k;
        audio_decode_time = next_audio_time;
        fallback_dur_ms += u64::from(cand.dur_ms.max(1));
        max_slice_end_ms = Some(max_slice_end_ms.map_or(cand.end_ms, |p| p.max(cand.end_ms)));

        slices.push(QueuedGopSlice {
            file_path: cand.file_path,
            mdat_payload_offset,
            video_payload_len: video_bytes.min(keep_payload_len),
            keep_payload_len,
            flac_remux: None,
            g711_silence_tail: None,
            rewritten_prefix: Bytes::from(rewritten_prefix),
            out_frag_size,
            video_ticks: effective_v_ticks,
            dur_ms: cand.dur_ms,
        });
    }

    if slices.is_empty() {
        return Err(AppError::NotFound(
            "Không có đoạn GOP hợp lệ nào để xuất MP4".into(),
        ));
    }

    let total_ticks_90k = video_decode_time.max(1);
    let flac_init_target = if remux_to_flac {
        Some((audio_timescale, audio_channels))
    } else {
        None
    };
    let mut init_bytes = rewrite_init_segment_inner(
        &raw_init,
        strip_all_audio,
        flac_init_target,
        Some(total_ticks_90k),
    );
    let sidx = build_sidx_box(&slices);
    init_bytes.extend_from_slice(&sidx);
    let init_segment = Bytes::from(init_bytes);

    let mut cur_out_offset = init_segment.len() as u64;
    let mut video_tfra_entries = Vec::with_capacity(slices.len());
    let mut audio_tfra_entries = Vec::with_capacity(slices.len());
    for (slice, (v_tfdt, a_tfdt_opt)) in slices.iter().zip(slice_timelines.iter()) {
        video_tfra_entries.push((*v_tfdt, cur_out_offset));
        if let Some(a_tfdt) = a_tfdt_opt {
            audio_tfra_entries.push((*a_tfdt, cur_out_offset));
        }
        cur_out_offset = cur_out_offset.saturating_add(slice.out_frag_size as u64);
    }

    let mfra_footer = Bytes::from(build_mfra_box(&video_tfra_entries, &audio_tfra_entries));
    let total_byte_len = cur_out_offset.saturating_add(mfra_footer.len() as u64);
    let total_duration_ms = ((total_ticks_90k * 1_000) / VIDEO_TIMESCALE).max(fallback_dur_ms);
    let actual_end_ms =
        max_slice_end_ms.unwrap_or_else(|| from_ms.saturating_add(total_duration_ms as i64));

    let effective_audio_codec = if strip_all_audio {
        None
    } else if remux_to_flac {
        Some("flac".to_string())
    } else {
        dominant_audio_codec
    };

    Ok(SplicedSegmentPlan {
        init_segment,
        slices,
        mfra_footer,
        total_byte_len,
        total_duration_ms,
        actual_end_ms,
        video_codec: first_video_codec,
        audio_codec: effective_audio_codec,
        audio_mse_stripped: audio_policy == PlaybackAudioPolicy::StripAudio
            && init_audio_meta.is_some(),
        audio_remuxed_flac: remux_to_flac,
    })
}

fn parse_gop_index_tuples(blob: &[u8]) -> Vec<(u64, u32, u16)> {
    blob.as_chunks::<16>()
        .0
        .iter()
        .map(|c| {
            let off = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
            let sz = u32::from_le_bytes([c[8], c[9], c[10], c[11]]);
            let dur_ms = u16::from_le_bytes([c[12], c[13]]);
            (off, sz, dur_ms)
        })
        .collect()
}

fn read_ftyp_moov_prefix_sync(path: &Path) -> Result<Vec<u8>, AppError> {
    let mut f = std::fs::File::open(path)?;
    let mut head = vec![0u8; INIT_HEADER_SCAN_BYTES];
    let n = f.read(&mut head)?;
    head.truncate(n);

    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= head.len() {
        let len = u32::from_be_bytes([head[pos], head[pos + 1], head[pos + 2], head[pos + 3]])
            as usize;
        if len < 8 || pos + len > head.len() {
            break;
        }
        let tag = &head[pos + 4..pos + 8];
        if tag == b"ftyp" || tag == b"moov" {
            out.extend_from_slice(&head[pos..pos + len]);
            if tag == b"moov" {
                break;
            }
        }
        pos += len;
    }
    if out.is_empty() {
        return Err(AppError::Internal(
            "Không đọc được header ftyp+moov từ tệp ghi hình".into(),
        ));
    }
    Ok(out)
}

fn scan_file_moof_mdat_slices_sync(path: &Path) -> Result<Vec<(u64, usize)>, AppError> {
    let mut f = std::fs::File::open(path)?;
    let file_len = f.metadata()?.len();
    let mut pos = 0u64;
    let mut hdr = [0u8; 8];
    let mut pending_moof: Option<(u64, u64)> = None;
    let mut out = Vec::new();

    while pos + 8 <= file_len {
        f.seek(SeekFrom::Start(pos))?;
        if f.read_exact(&mut hdr).is_err() {
            break;
        }
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        if len < 8 || pos + len > file_len {
            break;
        }
        let tag = &hdr[4..8];
        if tag == b"moof" {
            pending_moof = Some((pos, len));
        } else if tag == b"mdat" {
            if let Some((moof_off, moof_len)) = pending_moof.take() {
                out.push((moof_off, (moof_len + len) as usize));
            }
        } else {
            pending_moof = None;
        }
        pos += len;
    }
    Ok(out)
}

use super::fmp4_box_rewriter::{
    build_flac_moof_and_mdat_prefix, extract_init_audio_meta, extract_init_video_stsd,
    inspect_moof_for_flac, rewrite_init_segment_inner, rewrite_moof_and_mdat_prefix, scale_ticks,
};
pub use super::fmp4_box_rewriter::{build_sidx_box, rewrite_fmp4_fragment, rewrite_init_segment};
pub use super::spliced_chunk_streamer::{
    BoxedByteStream, stream_spliced_plan, stream_spliced_plan_range,
};
