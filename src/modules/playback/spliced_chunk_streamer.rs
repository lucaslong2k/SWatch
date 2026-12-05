use std::collections::VecDeque;
use std::io::SeekFrom;
use std::path::PathBuf;
use std::pin::Pin;

use bytes::Bytes;
use futures_util::stream::{self, Stream};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::utils::g711_to_flac::{G711ToFlacRemuxer, GopFlacRemuxSpec};

use super::fragment_stream_splicer::{IO_CHUNK_BYTES, PCMA_SILENCE_64K, PCMU_SILENCE_64K, SplicedSegmentPlan};

pub type BoxedByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

enum StreamPiece {
    Memory(Bytes),
    DiskRange {
        file_path: PathBuf,
        file_offset: u64,
        remaining: usize,
    },
    FlacGopRange {
        file_path: PathBuf,
        spec: GopFlacRemuxSpec,
        skip: usize,
        take: usize,
    },
    StaticSilence {
        silence_byte: u8,
        remaining: usize,
    },
}

struct RangeStreamState {
    pieces: VecDeque<StreamPiece>,
    active_file: Option<(PathBuf, tokio::fs::File)>,
    current_disk: Option<(PathBuf, u64, usize)>,
    current_silence: Option<(u8, usize)>,
}

/// Pass 2 (Full Stream): Streams the complete spliced fMP4 (`init + fragments + mfra`)
/// without creating temp files or buffering whole clips in RAM.
pub fn stream_spliced_plan(
    plan: SplicedSegmentPlan,
    eof_footer: Option<Bytes>,
) -> BoxedByteStream {
    let total = plan.total_byte_len;
    if total == 0 {
        return Box::pin(stream::empty());
    }
    stream_spliced_plan_range(plan, eof_footer, 0, total - 1)
}

/// Pass 2 (Byte-Range Stream): Streams exact inclusive byte range `[range_start..=range_end]`
/// directly over the virtual `SplicedSegmentPlan` layout (`206 Partial Content` with 0 temp files).
pub fn stream_spliced_plan_range(
    mut plan: SplicedSegmentPlan,
    eof_footer: Option<Bytes>,
    range_start: u64,
    range_end: u64,
) -> BoxedByteStream {
    let effective_footer = eof_footer.or_else(|| {
        if plan.mfra_footer.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut plan.mfra_footer))
        }
    });

    if range_start > range_end {
        return Box::pin(stream::empty());
    }

    let req_end_excl = range_end.saturating_add(1);
    let mut pieces = VecDeque::new();
    let mut cursor = 0u64;

    let push_memory_segment = |pieces: &mut VecDeque<StreamPiece>, buf: Bytes, cursor: &mut u64| {
        let len = buf.len() as u64;
        if len == 0 {
            return;
        }
        let seg_start = *cursor;
        let seg_end = seg_start + len;
        *cursor = seg_end;
        if seg_end <= range_start || seg_start >= req_end_excl {
            return;
        }
        let skip = range_start.saturating_sub(seg_start) as usize;
        let end = (req_end_excl.min(seg_end) - seg_start) as usize;
        if end > skip {
            pieces.push_back(StreamPiece::Memory(buf.slice(skip..end)));
        }
    };

    push_memory_segment(&mut pieces, plan.init_segment, &mut cursor);

    for slice in plan.slices {
        push_memory_segment(&mut pieces, slice.rewritten_prefix, &mut cursor);

        let disk_len = if slice.flac_remux.is_some() {
            slice.video_payload_len
        } else {
            slice.keep_payload_len
        } as u64;
        if disk_len > 0 {
            let seg_start = cursor;
            let seg_end = seg_start + disk_len;
            cursor = seg_end;
            if seg_end > range_start && seg_start < req_end_excl {
                let skip = range_start.saturating_sub(seg_start);
                let take = (req_end_excl.min(seg_end) - seg_start.max(range_start)) as usize;
                if take > 0 {
                    pieces.push_back(StreamPiece::DiskRange {
                        file_path: slice.file_path.clone(),
                        file_offset: slice.mdat_payload_offset + skip,
                        remaining: take,
                    });
                }
            }
        }

        if let Some(spec) = slice.flac_remux {
            let flac_len = spec.out_audio_bytes as u64;
            if flac_len > 0 {
                let seg_start = cursor;
                let seg_end = seg_start + flac_len;
                cursor = seg_end;
                if seg_end > range_start && seg_start < req_end_excl {
                    let skip = range_start.saturating_sub(seg_start) as usize;
                    let take = (req_end_excl.min(seg_end) - seg_start.max(range_start)) as usize;
                    if take > 0 {
                        pieces.push_back(StreamPiece::FlacGopRange {
                            file_path: slice.file_path,
                            spec,
                            skip,
                            take,
                        });
                    }
                }
            }
        } else if let Some((silence_byte, tail_len)) = slice.g711_silence_tail {
            let sil_len = tail_len as u64;
            if sil_len > 0 {
                let seg_start = cursor;
                let seg_end = seg_start + sil_len;
                cursor = seg_end;
                if seg_end > range_start && seg_start < req_end_excl {
                    let take = (req_end_excl.min(seg_end) - seg_start.max(range_start)) as usize;
                    if take > 0 {
                        pieces.push_back(StreamPiece::StaticSilence {
                            silence_byte,
                            remaining: take,
                        });
                    }
                }
            }
        }
    }

    if let Some(footer) = effective_footer {
        push_memory_segment(&mut pieces, footer, &mut cursor);
    }

    let st = RangeStreamState {
        pieces,
        active_file: None,
        current_disk: None,
        current_silence: None,
    };

    Box::pin(stream::unfold(st, |mut state| async move {
        loop {
            if let Some((silence_byte, remaining)) = state.current_silence.take() {
                if remaining == 0 {
                    continue;
                }
                let to_emit = remaining.min(IO_CHUNK_BYTES);
                if remaining > to_emit {
                    state.current_silence = Some((silence_byte, remaining - to_emit));
                }
                let table: &'static [u8; IO_CHUNK_BYTES] = if silence_byte == 0xD5 {
                    &PCMA_SILENCE_64K
                } else {
                    &PCMU_SILENCE_64K
                };
                return Some((Ok(Bytes::from_static(&table[..to_emit])), state));
            }

            if let Some((path, offset, remaining)) = state.current_disk.take() {
                if remaining == 0 {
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
                let to_read = remaining.min(IO_CHUNK_BYTES);
                if let Some((_, ref mut file)) = state.active_file {
                    if let Err(e) = file.seek(SeekFrom::Start(offset)).await {
                        return Some((Err(e), state));
                    }
                    let mut buf = vec![0u8; to_read];
                    match file.read_exact(&mut buf).await {
                        Ok(_) => {
                            if remaining > to_read {
                                state.current_disk =
                                    Some((path, offset + to_read as u64, remaining - to_read));
                            }
                            return Some((Ok(Bytes::from(buf)), state));
                        }
                        Err(e) => return Some((Err(e), state)),
                    }
                }
            }

            let next_piece = state.pieces.pop_front()?;

            match next_piece {
                StreamPiece::Memory(bytes) => {
                    if !bytes.is_empty() {
                        return Some((Ok(bytes), state));
                    }
                }
                StreamPiece::DiskRange {
                    file_path,
                    file_offset,
                    remaining,
                } => {
                    state.current_disk = Some((file_path, file_offset, remaining));
                }
                StreamPiece::FlacGopRange {
                    file_path,
                    spec,
                    skip,
                    take,
                } => {
                    let raw_audio = if spec.raw_audio_bytes > 0 {
                        let need_open = state
                            .active_file
                            .as_ref()
                            .is_none_or(|(p, _)| *p != file_path);
                        if need_open {
                            match tokio::fs::File::open(&file_path).await {
                                Ok(f) => state.active_file = Some((file_path.clone(), f)),
                                Err(e) => return Some((Err(e), state)),
                            }
                        }
                        let mut raw_buf = vec![0u8; spec.raw_audio_bytes];
                        if let Some((_, ref mut file)) = state.active_file {
                            if let Err(e) = file.seek(SeekFrom::Start(spec.raw_audio_offset)).await {
                                return Some((Err(e), state));
                            }
                            if let Err(e) = file.read_exact(&mut raw_buf).await {
                                return Some((Err(e), state));
                            }
                        }
                        raw_buf
                    } else {
                        Vec::new()
                    };
                    let flac_bytes = G711ToFlacRemuxer::encode_gop_frames(&spec, &raw_audio);
                    let end = (skip + take).min(flac_bytes.len());
                    if end > skip {
                        return Some((Ok(flac_bytes.slice(skip..end)), state));
                    }
                }
                StreamPiece::StaticSilence {
                    silence_byte,
                    remaining,
                } => {
                    state.current_silence = Some((silence_byte, remaining));
                }
            }
        }
    }))
}

