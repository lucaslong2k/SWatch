use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use bytes::{BufMut, Bytes};
use futures_util::StreamExt;

use crate::app_state::AppState;
use crate::utils::api_response::AppError;

use super::fragment_stream_splicer::{
    PlaybackAudioPolicy, SplicedSegmentPlan, VIDEO_TIMESCALE, build_splice_plan_with_policy,
    stream_spliced_plan, stream_spliced_plan_range,
};
use super::virtual_mp4_splicer::{ByteRangeError, parse_single_byte_range};

const MDAT_HEADER_64_LEN: u64 = 16;

macro_rules! put_box {
    ($buf:expr, $tag:expr, $body:block) => {{
        let pos = $buf.len();
        let fourcc: &[u8; 4] = $tag;
        $buf.extend_from_slice(&[0, 0, 0, 0, fourcc[0], fourcc[1], fourcc[2], fourcc[3]]);
        $body;
        let len = ($buf.len() - pos) as u32;
        $buf[pos..pos + 4].copy_from_slice(&len.to_be_bytes());
    }};
}

#[derive(Debug, Clone)]
struct InitTrackTemplate {
    video_stsd_entry: Vec<u8>,
    video_width_fp: u32,
    video_height_fp: u32,
    video_timescale: u32,
    audio_stsd_entry: Option<Vec<u8>>,
    audio_fourcc: Option<[u8; 4]>,
    audio_timescale: u32,
    audio_channels: u16,
}

#[derive(Debug, Default)]
struct ParsedTrunTrack {
    sample_sizes: Vec<u32>,
    sample_durations: Vec<u32>,
    sync_indices_local: Vec<u32>,
    total_bytes: usize,
    total_ticks: u64,
}

/// Converts an existing two-pass `SplicedSegmentPlan` (fMP4 fragment plan) into a Standard
/// Unfragmented MP4 (`ftyp + moov(stsd/stts/stss/stsc/stsz/co64) + mdat`, zero `mvex`/`moof`)
/// using zero temporary files and reusing `spliced_chunk_streamer` for bounded 64 KiB streaming.
pub fn convert_plan_to_standard_mp4(mut plan: SplicedSegmentPlan) -> Result<SplicedSegmentPlan, AppError> {
    let tmpl = parse_init_tracks(&plan.init_segment)?;

    let mut video_sizes: Vec<u32> = Vec::new();
    let mut video_stts: Vec<(u32, u32)> = Vec::new();
    let mut video_stss: Vec<u32> = Vec::new();
    let mut video_chunk_counts: Vec<u32> = Vec::new();
    let mut video_chunk_rel_offsets: Vec<u64> = Vec::new();
    let mut total_video_ticks = 0u64;

    let audio_is_raw_g711 = matches!(
        tmpl.audio_fourcc.as_ref(),
        Some(b"alaw") | Some(b"ulaw")
    );
    let mut audio_sizes: Vec<u32> = Vec::new();
    let mut audio_stts: Vec<(u32, u32)> = Vec::new();
    let mut audio_chunk_counts: Vec<u32> = Vec::new();
    let mut audio_chunk_rel_offsets: Vec<u64> = Vec::new();
    let mut total_audio_ticks = 0u64;
    let mut total_audio_pcm_samples = 0u32;

    let mut mdat_cursor = 0u64;

    for slice in &mut plan.slices {
        let (v_trun, a_trun) = parse_moof_truns(&slice.rewritten_prefix);

        // Streamed layout emitted by `spliced_chunk_streamer` when `rewritten_prefix` is empty:
        // 1) `disk_len` bytes starting at `mdat_payload_offset`:
        //    - If `flac_remux.is_some()`: `video_payload_len` bytes of video, then `spec.out_audio_bytes` FLAC.
        //    - Else: `keep_payload_len` bytes (`video_payload_len` video + `keep - video` original audio),
        //      optionally followed by `g711_silence_tail` bytes.
        let disk_len = if slice.flac_remux.is_some() {
            slice.video_payload_len
        } else {
            slice.keep_payload_len
        };
        let extra_audio_len = if let Some(ref spec) = slice.flac_remux {
            spec.out_audio_bytes
        } else if let Some((_, sil_len)) = slice.g711_silence_tail {
            sil_len
        } else {
            0
        };
        let total_slice_payload = disk_len + extra_audio_len;
        let audio_chunk_len = total_slice_payload.saturating_sub(slice.video_payload_len);

        if let Some(vt) = v_trun
            && !vt.sample_sizes.is_empty()
            && slice.video_payload_len > 0
            && vt.total_bytes <= slice.video_payload_len
        {
            let base_sample_idx = video_sizes.len() as u32;
            video_chunk_rel_offsets.push(mdat_cursor);
            video_chunk_counts.push(vt.sample_sizes.len() as u32);
            for local_sync in vt.sync_indices_local {
                video_stss.push(base_sample_idx + local_sync + 1);
            }
            for dur in vt.sample_durations {
                push_stts_run(&mut video_stts, dur.max(1));
            }
            video_sizes.extend_from_slice(&vt.sample_sizes);
            total_video_ticks = total_video_ticks.saturating_add(vt.total_ticks);
        }

        if tmpl.audio_stsd_entry.is_some() && audio_chunk_len > 0 {
            let audio_rel_off = mdat_cursor + slice.video_payload_len as u64;
            if audio_is_raw_g711 {
                let sample_bytes = u32::from(tmpl.audio_channels.max(1));
                let sample_cnt = (audio_chunk_len as u32) / sample_bytes;
                if sample_cnt > 0 {
                    audio_chunk_rel_offsets.push(audio_rel_off);
                    audio_chunk_counts.push(sample_cnt);
                    total_audio_pcm_samples = total_audio_pcm_samples.saturating_add(sample_cnt);
                    total_audio_ticks = total_audio_ticks.saturating_add(u64::from(sample_cnt));
                }
            } else if let Some(at) = a_trun
                && !at.sample_sizes.is_empty()
                && at.total_bytes <= audio_chunk_len
            {
                audio_chunk_rel_offsets.push(audio_rel_off);
                audio_chunk_counts.push(at.sample_sizes.len() as u32);
                for dur in at.sample_durations {
                    push_stts_run(&mut audio_stts, dur.max(1));
                }
                audio_sizes.extend_from_slice(&at.sample_sizes);
                total_audio_ticks = total_audio_ticks.saturating_add(at.total_ticks);
            }
        }

        // Clear per-GOP fMP4 `moof+mdat` header so `spliced_chunk_streamer` streams pure payload bytes
        // straight into our single unfragmented `mdat`.
        slice.rewritten_prefix = Bytes::new();
        slice.out_frag_size = total_slice_payload;
        mdat_cursor = mdat_cursor.saturating_add(total_slice_payload as u64);
    }

    if video_sizes.is_empty() {
        return Err(AppError::Internal(
            "Không thể tạo Standard MP4 vì không tìm thấy mẫu video hợp lệ".into(),
        ));
    }

    let has_audio = tmpl.audio_stsd_entry.is_some() && !audio_chunk_rel_offsets.is_empty();
    let ftyp = build_standard_ftyp();

    let (mut moov, video_co64_pos, audio_co64_pos) = build_standard_moov(
        &tmpl,
        total_video_ticks,
        &video_sizes,
        &video_stts,
        &video_stss,
        &video_chunk_counts,
        video_chunk_rel_offsets.len(),
        has_audio,
        audio_is_raw_g711,
        total_audio_ticks,
        total_audio_pcm_samples,
        &audio_sizes,
        &audio_stts,
        &audio_chunk_counts,
        audio_chunk_rel_offsets.len(),
    );

    let mdat_data_start = (ftyp.len() + moov.len()) as u64 + MDAT_HEADER_64_LEN;
    for (idx, rel_off) in video_chunk_rel_offsets.iter().enumerate() {
        let abs = mdat_data_start + *rel_off;
        let off = video_co64_pos + idx * 8;
        moov[off..off + 8].copy_from_slice(&abs.to_be_bytes());
    }
    if let Some(a_pos) = audio_co64_pos {
        for (idx, rel_off) in audio_chunk_rel_offsets.iter().enumerate() {
            let abs = mdat_data_start + *rel_off;
            let off = a_pos + idx * 8;
            moov[off..off + 8].copy_from_slice(&abs.to_be_bytes());
        }
    }

    let mdat_total_box_size = MDAT_HEADER_64_LEN + mdat_cursor;
    let mut prefix = Vec::with_capacity(ftyp.len() + moov.len() + MDAT_HEADER_64_LEN as usize);
    prefix.extend_from_slice(&ftyp);
    prefix.extend_from_slice(&moov);
    prefix.put_u32(1); // extended 64-bit size marker
    prefix.extend_from_slice(b"mdat");
    prefix.put_u64(mdat_total_box_size);

    let total_byte_len = prefix.len() as u64 + mdat_cursor;
    plan.init_segment = Bytes::from(prefix);
    plan.mfra_footer = Bytes::new();
    plan.total_byte_len = total_byte_len;
    if !has_audio {
        plan.audio_codec = None;
    }
    Ok(plan)
}

/// Builds a streaming HTTP response serving a Standard Unfragmented MP4 (`ftyp + moov + mdat`)
/// supporting `Accept-Ranges: bytes` / `206 Partial Content` with zero temporary disk files.
#[allow(clippy::too_many_arguments)]
pub async fn build_standard_mp4_response(
    state: &AppState,
    camera_id: i64,
    from_ms: i64,
    to_ms: i64,
    stream_type: Option<&str>,
    audio_policy: PlaybackAudioPolicy,
    as_attachment: bool,
    req_headers: Option<&HeaderMap>,
) -> Result<Response, AppError> {
    let fmp4_plan = build_splice_plan_with_policy(
        state,
        camera_id,
        from_ms,
        to_ms,
        stream_type,
        audio_policy,
    )
    .await?;
    let plan = convert_plan_to_standard_mp4(fmp4_plan)?;

    let video_codec = plan.video_codec.clone();
    let audio_codec = plan.audio_codec.clone().unwrap_or_else(|| "none".into());
    let total_ms = plan.total_duration_ms;
    let total_byte_len = plan.total_byte_len;
    let stripped = plan.audio_mse_stripped;
    let remuxed_flac = plan.audio_remuxed_flac;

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

    let (status, content_len, content_range, body_stream) = if let Some((start, end)) = parsed_range
    {
        let len = end - start + 1;
        let stream = stream_spliced_plan_range(plan, None, start, end);
        (
            StatusCode::PARTIAL_CONTENT,
            len,
            Some(format!("bytes {start}-{end}/{total_byte_len}")),
            stream,
        )
    } else {
        let stream = stream_spliced_plan(plan, None);
        (StatusCode::OK, total_byte_len, None, stream)
    };

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_len.to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-SWatch-Container", "mp4")
        .header("X-SWatch-Video-Codec", video_codec)
        .header("X-SWatch-Audio-Codec", audio_codec)
        .header("X-SWatch-Duration-Ms", total_ms.to_string())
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
        .map_err(|e| AppError::Internal(format!("Lỗi tạo response Standard MP4: {e}")))
}

/// Collects a bounded Standard Unfragmented MP4 clip (`ftyp + moov + mdat`, `<= max_bytes`,
/// zero temp files) for universal playback across Telegram mobile/desktop, QuickTime & Safari.
pub async fn splice_standard_mp4_clip_bounded(
    state: &AppState,
    camera_id: i64,
    from_ms: i64,
    to_ms: i64,
    max_bytes: usize,
) -> Result<Bytes, AppError> {
    let fmp4_plan = build_splice_plan_with_policy(
        state,
        camera_id,
        from_ms,
        to_ms,
        None,
        PlaybackAudioPolicy::BrowserFlac,
    )
    .await?;
    let plan = convert_plan_to_standard_mp4(fmp4_plan)?;
    if plan.total_byte_len as usize > max_bytes {
        return Err(AppError::Unprocessable(format!(
            "Clip MP4 vượt ngưỡng tối đa {} bytes ({} bytes)",
            max_bytes, plan.total_byte_len
        )));
    }
    let mut stream = stream_spliced_plan(plan, None);
    let mut out = Vec::with_capacity(max_bytes.min(1024 * 1024));
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res
            .map_err(|e| AppError::Internal(format!("Lỗi đọc luồng Standard MP4 clip: {e}")))?;
        if out.len() + chunk.len() > max_bytes {
            return Err(AppError::Unprocessable(format!(
                "Clip MP4 vượt ngưỡng tối đa {} bytes",
                max_bytes
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(out))
}

fn push_stts_run(runs: &mut Vec<(u32, u32)>, delta: u32) {
    if let Some(last) = runs.last_mut()
        && last.1 == delta
    {
        last.0 = last.0.saturating_add(1);
        return;
    }
    runs.push((1, delta));
}

fn build_standard_ftyp() -> Vec<u8> {
    let mut buf = Vec::with_capacity(32);
    put_box!(&mut buf, b"ftyp", {
        buf.extend_from_slice(b"isom");
        buf.put_u32(0x0000_0200);
        buf.extend_from_slice(b"isom");
        buf.extend_from_slice(b"iso2");
        buf.extend_from_slice(b"avc1");
        buf.extend_from_slice(b"mp41");
    });
    buf
}

#[allow(clippy::too_many_arguments)]
fn build_standard_moov(
    tmpl: &InitTrackTemplate,
    total_video_ticks: u64,
    video_sizes: &[u32],
    video_stts: &[(u32, u32)],
    video_stss: &[u32],
    video_chunk_counts: &[u32],
    video_chunk_len: usize,
    has_audio: bool,
    audio_is_raw_g711: bool,
    total_audio_ticks: u64,
    total_audio_pcm_samples: u32,
    audio_sizes: &[u32],
    audio_stts: &[(u32, u32)],
    audio_chunk_counts: &[u32],
    audio_chunk_len: usize,
) -> (Vec<u8>, usize, Option<usize>) {
    let mut buf = Vec::with_capacity(4096 + video_sizes.len() * 4 + audio_sizes.len() * 4);
    let video_co64_pos;
    let mut audio_co64_pos = None;
    let video_ts = tmpl.video_timescale.max(1);
    let movie_duration = total_video_ticks.max(1);

    put_box!(&mut buf, b"moov", {
        // mvhd (version 1, 64-bit duration)
        put_box!(&mut buf, b"mvhd", {
            buf.put_u8(1); // version 1
            buf.extend_from_slice(&[0u8; 3]);
            buf.put_u64(0); // creation_time
            buf.put_u64(0); // modification_time
            buf.put_u32(video_ts);
            buf.put_u64(movie_duration);
            buf.put_u32(0x0001_0000); // rate = 1.0
            buf.put_u16(0x0100); // volume = 1.0
            buf.extend_from_slice(&[0u8; 10]);
            write_identity_matrix(&mut buf);
            buf.extend_from_slice(&[0u8; 24]);
            buf.put_u32(if has_audio { 3 } else { 2 });
        });

        // Video Track (track_id = 1)
        put_box!(&mut buf, b"trak", {
            put_box!(&mut buf, b"tkhd", {
                buf.put_u8(1); // version 1
                buf.extend_from_slice(&[0, 0, 3]); // enabled | in_movie
                buf.put_u64(0);
                buf.put_u64(0);
                buf.put_u32(1); // track_id
                buf.put_u32(0);
                buf.put_u64(movie_duration);
                buf.extend_from_slice(&[0u8; 8]);
                buf.put_u16(0);
                buf.put_u16(0);
                buf.put_u16(0); // volume 0 for video
                buf.put_u16(0);
                write_identity_matrix(&mut buf);
                buf.put_u32(tmpl.video_width_fp);
                buf.put_u32(tmpl.video_height_fp);
            });
            put_box!(&mut buf, b"mdia", {
                put_box!(&mut buf, b"mdhd", {
                    buf.put_u8(1);
                    buf.extend_from_slice(&[0u8; 3]);
                    buf.put_u64(0);
                    buf.put_u64(0);
                    buf.put_u32(video_ts);
                    buf.put_u64(movie_duration);
                    buf.put_u16(0x55C4);
                    buf.put_u16(0);
                });
                put_box!(&mut buf, b"hdlr", {
                    buf.put_u32(0);
                    buf.put_u32(0);
                    buf.extend_from_slice(b"vide");
                    buf.extend_from_slice(&[0u8; 12]);
                    buf.extend_from_slice(b"VideoHandler\0");
                });
                put_box!(&mut buf, b"minf", {
                    put_box!(&mut buf, b"vmhd", {
                        buf.put_u32(1);
                        buf.extend_from_slice(&[0u8; 8]);
                    });
                    write_dinf(&mut buf);
                    put_box!(&mut buf, b"stbl", {
                        put_box!(&mut buf, b"stsd", {
                            buf.put_u32(0);
                            buf.put_u32(1);
                            buf.extend_from_slice(&tmpl.video_stsd_entry);
                        });
                        write_stts(&mut buf, video_stts);
                        if !video_stss.is_empty() {
                            put_box!(&mut buf, b"stss", {
                                buf.put_u32(0);
                                buf.put_u32(video_stss.len() as u32);
                                for &idx in video_stss {
                                    buf.put_u32(idx);
                                }
                            });
                        }
                        write_stsc(&mut buf, video_chunk_counts);
                        put_box!(&mut buf, b"stsz", {
                            buf.put_u32(0);
                            buf.put_u32(0);
                            buf.put_u32(video_sizes.len() as u32);
                            for &sz in video_sizes {
                                buf.put_u32(sz);
                            }
                        });
                        put_box!(&mut buf, b"co64", {
                            buf.put_u32(0);
                            buf.put_u32(video_chunk_len as u32);
                            video_co64_pos = buf.len();
                            buf.resize(buf.len() + video_chunk_len * 8, 0);
                        });
                    });
                });
            });
        });

        // Audio Track (track_id = 2)
        if has_audio && let Some(ref audio_entry) = tmpl.audio_stsd_entry {
            let audio_ts = tmpl.audio_timescale.max(8_000);
            let audio_movie_dur = ((total_audio_ticks as u128 * u128::from(video_ts))
                / u128::from(audio_ts)) as u64;
            put_box!(&mut buf, b"trak", {
                put_box!(&mut buf, b"tkhd", {
                    buf.put_u8(1);
                    buf.extend_from_slice(&[0, 0, 3]);
                    buf.put_u64(0);
                    buf.put_u64(0);
                    buf.put_u32(2); // track_id
                    buf.put_u32(0);
                    buf.put_u64(audio_movie_dur.max(1));
                    buf.extend_from_slice(&[0u8; 8]);
                    buf.put_u16(0);
                    buf.put_u16(0);
                    buf.put_u16(0x0100); // volume 1.0
                    buf.put_u16(0);
                    write_identity_matrix(&mut buf);
                    buf.put_u32(0);
                    buf.put_u32(0);
                });
                put_box!(&mut buf, b"mdia", {
                    put_box!(&mut buf, b"mdhd", {
                        buf.put_u8(1);
                        buf.extend_from_slice(&[0u8; 3]);
                        buf.put_u64(0);
                        buf.put_u64(0);
                        buf.put_u32(audio_ts);
                        buf.put_u64(total_audio_ticks.max(1));
                        buf.put_u16(0x55C4);
                        buf.put_u16(0);
                    });
                    put_box!(&mut buf, b"hdlr", {
                        buf.put_u32(0);
                        buf.put_u32(0);
                        buf.extend_from_slice(b"soun");
                        buf.extend_from_slice(&[0u8; 12]);
                        buf.extend_from_slice(b"SoundHandler\0");
                    });
                    put_box!(&mut buf, b"minf", {
                        put_box!(&mut buf, b"smhd", {
                            buf.put_u32(0);
                            buf.put_u32(0);
                        });
                        write_dinf(&mut buf);
                        put_box!(&mut buf, b"stbl", {
                            put_box!(&mut buf, b"stsd", {
                                buf.put_u32(0);
                                buf.put_u32(1);
                                buf.extend_from_slice(audio_entry);
                            });
                            if audio_is_raw_g711 {
                                write_stts(&mut buf, &[(total_audio_pcm_samples, 1)]);
                                write_stsc(&mut buf, audio_chunk_counts);
                                put_box!(&mut buf, b"stsz", {
                                    buf.put_u32(0);
                                    buf.put_u32(u32::from(tmpl.audio_channels.max(1)));
                                    buf.put_u32(total_audio_pcm_samples);
                                });
                            } else {
                                write_stts(&mut buf, audio_stts);
                                write_stsc(&mut buf, audio_chunk_counts);
                                put_box!(&mut buf, b"stsz", {
                                    buf.put_u32(0);
                                    buf.put_u32(0);
                                    buf.put_u32(audio_sizes.len() as u32);
                                    for &sz in audio_sizes {
                                        buf.put_u32(sz);
                                    }
                                });
                            }
                            put_box!(&mut buf, b"co64", {
                                buf.put_u32(0);
                                buf.put_u32(audio_chunk_len as u32);
                                audio_co64_pos = Some(buf.len());
                                buf.resize(buf.len() + audio_chunk_len * 8, 0);
                            });
                        });
                    });
                });
            });
        }
    });

    (buf, video_co64_pos, audio_co64_pos)
}

fn write_identity_matrix(buf: &mut Vec<u8>) {
    let matrix: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
    for v in matrix {
        buf.put_u32(v);
    }
}

fn write_dinf(buf: &mut Vec<u8>) {
    put_box!(buf, b"dinf", {
        put_box!(buf, b"dref", {
            buf.put_u32(0);
            buf.put_u32(1);
            put_box!(buf, b"url ", {
                buf.put_u32(1);
            });
        });
    });
}

fn write_stts(buf: &mut Vec<u8>, runs: &[(u32, u32)]) {
    put_box!(buf, b"stts", {
        buf.put_u32(0);
        buf.put_u32(runs.len() as u32);
        for &(cnt, delta) in runs {
            buf.put_u32(cnt);
            buf.put_u32(delta);
        }
    });
}

fn write_stsc(buf: &mut Vec<u8>, chunk_counts: &[u32]) {
    let mut entries: Vec<(u32, u32)> = Vec::new();
    for (idx, &cnt) in chunk_counts.iter().enumerate() {
        let first_chunk = (idx + 1) as u32;
        if entries.last().is_some_and(|(_, prev_cnt)| *prev_cnt == cnt) {
            continue;
        }
        entries.push((first_chunk, cnt));
    }
    put_box!(buf, b"stsc", {
        buf.put_u32(0);
        buf.put_u32(entries.len() as u32);
        for (first_chunk, spc) in entries {
            buf.put_u32(first_chunk);
            buf.put_u32(spc);
            buf.put_u32(1); // sample_description_index
        }
    });
}

fn iter_boxes(buf: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        let sz = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as usize;
        if sz < 8 || pos + sz > buf.len() {
            break;
        }
        let fourcc = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
        out.push((fourcc, &buf[pos + 8..pos + sz]));
        pos += sz;
    }
    out
}

fn find_box<'a>(buf: &'a [u8], tag: &[u8; 4]) -> Option<&'a [u8]> {
    iter_boxes(buf)
        .into_iter()
        .find(|(t, _)| t == tag)
        .map(|(_, b)| b)
}

fn parse_init_tracks(init_bytes: &[u8]) -> Result<InitTrackTemplate, AppError> {
    let moov = find_box(init_bytes, b"moov")
        .ok_or_else(|| AppError::Internal("Init segment thiếu box moov".into()))?;

    let mut video_stsd_entry: Option<Vec<u8>> = None;
    let mut video_width_fp = 1920u32 << 16;
    let mut video_height_fp = 1080u32 << 16;
    let mut video_timescale = VIDEO_TIMESCALE as u32;

    let mut audio_stsd_entry: Option<Vec<u8>> = None;
    let mut audio_fourcc: Option<[u8; 4]> = None;
    let mut audio_timescale = 8_000u32;
    let mut audio_channels = 1u16;

    for (tag, trak) in iter_boxes(moov) {
        if &tag != b"trak" {
            continue;
        }
        let Some(mdia) = find_box(trak, b"mdia") else {
            continue;
        };
        let handler = find_box(mdia, b"hdlr")
            .filter(|h| h.len() >= 12)
            .map(|h| [h[8], h[9], h[10], h[11]]);
        let timescale = find_box(mdia, b"mdhd")
            .and_then(|mdhd| {
                if mdhd.len() < 16 {
                    return None;
                }
                let off = if mdhd[0] == 1 { 20 } else { 12 };
                (off + 4 <= mdhd.len()).then(|| {
                    u32::from_be_bytes([mdhd[off], mdhd[off + 1], mdhd[off + 2], mdhd[off + 3]])
                })
            })
            .unwrap_or(VIDEO_TIMESCALE as u32);
        let stsd_entry = find_box(mdia, b"minf")
            .and_then(|m| find_box(m, b"stbl"))
            .and_then(|s| find_box(s, b"stsd"))
            .and_then(|stsd| {
                if stsd.len() < 16 {
                    return None;
                }
                let esz =
                    u32::from_be_bytes([stsd[8], stsd[9], stsd[10], stsd[11]]) as usize;
                if esz < 8 || 8 + esz > stsd.len() {
                    return None;
                }
                let fourcc = [stsd[12], stsd[13], stsd[14], stsd[15]];
                Some((fourcc, stsd[8..8 + esz].to_vec()))
            });

        match handler.as_ref() {
            Some(b"vide") if video_stsd_entry.is_none() => {
                if let Some(tkhd) = find_box(trak, b"tkhd") {
                    let wh_off = if tkhd.first() == Some(&1) { 88 } else { 76 };
                    if wh_off + 8 <= tkhd.len() {
                        let w = u32::from_be_bytes([
                            tkhd[wh_off],
                            tkhd[wh_off + 1],
                            tkhd[wh_off + 2],
                            tkhd[wh_off + 3],
                        ]);
                        let h = u32::from_be_bytes([
                            tkhd[wh_off + 4],
                            tkhd[wh_off + 5],
                            tkhd[wh_off + 6],
                            tkhd[wh_off + 7],
                        ]);
                        if w > 0 && h > 0 {
                            video_width_fp = w;
                            video_height_fp = h;
                        }
                    }
                }
                video_timescale = timescale.max(1);
                video_stsd_entry = stsd_entry.map(|(_, entry)| entry);
            }
            Some(b"soun") if audio_stsd_entry.is_none() => {
                if let Some((fourcc, entry)) = stsd_entry {
                    audio_fourcc = Some(fourcc);
                    audio_timescale = timescale.max(8_000);
                    if entry.len() >= 26 {
                        audio_channels = u16::from_be_bytes([entry[24], entry[25]]).max(1);
                    }
                    audio_stsd_entry = Some(entry);
                }
            }
            _ => {}
        }
    }

    let video_stsd_entry = video_stsd_entry
        .ok_or_else(|| AppError::Internal("Init segment không chứa video stsd".into()))?;

    Ok(InitTrackTemplate {
        video_stsd_entry,
        video_width_fp,
        video_height_fp,
        video_timescale,
        audio_stsd_entry,
        audio_fourcc,
        audio_timescale,
        audio_channels,
    })
}

fn parse_moof_truns(prefix: &[u8]) -> (Option<ParsedTrunTrack>, Option<ParsedTrunTrack>) {
    let Some(moof) = find_box(prefix, b"moof") else {
        return (None, None);
    };
    let mut video = None;
    let mut audio = None;

    for (tag, traf) in iter_boxes(moof) {
        if &tag != b"traf" {
            continue;
        }
        let Some(tfhd) = find_box(traf, b"tfhd") else {
            continue;
        };
        let Some(trun) = find_box(traf, b"trun") else {
            continue;
        };
        if tfhd.len() < 8 || trun.len() < 8 {
            continue;
        }
        let tfhd_flags = u32::from_be_bytes([0, tfhd[1], tfhd[2], tfhd[3]]);
        let track_id = u32::from_be_bytes([tfhd[4], tfhd[5], tfhd[6], tfhd[7]]);
        let mut p = 8usize;
        if tfhd_flags & 0x01 != 0 {
            p += 8;
        }
        if tfhd_flags & 0x02 != 0 {
            p += 4;
        }
        let def_dur = if tfhd_flags & 0x08 != 0 && p + 4 <= tfhd.len() {
            let v = u32::from_be_bytes([tfhd[p], tfhd[p + 1], tfhd[p + 2], tfhd[p + 3]]);
            p += 4;
            v
        } else {
            0
        };
        let def_sz = if tfhd_flags & 0x10 != 0 && p + 4 <= tfhd.len() {
            let v = u32::from_be_bytes([tfhd[p], tfhd[p + 1], tfhd[p + 2], tfhd[p + 3]]);
            p += 4;
            v
        } else {
            0
        };
        let def_flags = if tfhd_flags & 0x20 != 0 && p + 4 <= tfhd.len() {
            u32::from_be_bytes([tfhd[p], tfhd[p + 1], tfhd[p + 2], tfhd[p + 3]])
        } else {
            0
        };

        let trun_flags = u32::from_be_bytes([0, trun[1], trun[2], trun[3]]);
        let sample_count = u32::from_be_bytes([trun[4], trun[5], trun[6], trun[7]]) as usize;
        let mut tp = 8usize;
        if trun_flags & 0x01 != 0 {
            tp += 4;
        }
        let first_flags = if trun_flags & 0x04 != 0 && tp + 4 <= trun.len() {
            let v = u32::from_be_bytes([trun[tp], trun[tp + 1], trun[tp + 2], trun[tp + 3]]);
            tp += 4;
            Some(v)
        } else {
            None
        };
        let has_dur = trun_flags & 0x100 != 0;
        let has_sz = trun_flags & 0x200 != 0;
        let has_fl = trun_flags & 0x400 != 0;
        let has_cto = trun_flags & 0x800 != 0;

        let mut parsed = ParsedTrunTrack::default();
        for idx in 0..sample_count {
            let dur = if has_dur && tp + 4 <= trun.len() {
                let v = u32::from_be_bytes([trun[tp], trun[tp + 1], trun[tp + 2], trun[tp + 3]]);
                tp += 4;
                v
            } else {
                def_dur
            };
            let sz = if has_sz && tp + 4 <= trun.len() {
                let v = u32::from_be_bytes([trun[tp], trun[tp + 1], trun[tp + 2], trun[tp + 3]]);
                tp += 4;
                v
            } else {
                def_sz
            };
            let fl = if has_fl && tp + 4 <= trun.len() {
                let v = u32::from_be_bytes([trun[tp], trun[tp + 1], trun[tp + 2], trun[tp + 3]]);
                tp += 4;
                v
            } else if idx == 0 {
                first_flags.unwrap_or(def_flags)
            } else {
                def_flags
            };
            if has_cto && tp + 4 <= trun.len() {
                tp += 4;
            }
            if track_id == 1 && (fl & 0x0001_0000) == 0 {
                parsed.sync_indices_local.push(idx as u32);
            }
            parsed.sample_sizes.push(sz);
            parsed.sample_durations.push(dur);
            parsed.total_bytes = parsed.total_bytes.saturating_add(sz as usize);
            parsed.total_ticks = parsed.total_ticks.saturating_add(u64::from(dur));
        }

        if track_id == 1 && parsed.sync_indices_local.is_empty() && !parsed.sample_sizes.is_empty()
        {
            parsed.sync_indices_local.push(0);
        }
        if track_id == 1 {
            video = Some(parsed);
        } else if track_id == 2 {
            audio = Some(parsed);
        }
    }

    (video, audio)
}
