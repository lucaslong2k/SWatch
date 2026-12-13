use std::fs::File;
use std::io::{Seek, SeekFrom, Write};

use bytes::{BufMut, BytesMut};

use crate::modules::ingest::media_packet::{AudioCodecType, StreamCodecInfo};
use crate::utils::api_response::AppError;

use super::micro_fmp4_writer::GOP_INDEX_ENTRY_LEN;
use super::writer_config::{Fmp4Sample, Fmp4SeekMetadata, InitSegmentLayout};

pub(super) const VIDEO_TIMESCALE: u32 = 90_000;

macro_rules! write_box {
    ($buf:expr, $fourcc:expr, $body:block) => {{
        let pos = $buf.len();
        let tag: &[u8; 4] = $fourcc;
        $buf.extend_from_slice(&[0, 0, 0, 0, tag[0], tag[1], tag[2], tag[3]]);
        $body;
        let len = ($buf.len() - pos) as u32;
        $buf[pos..pos + 4].copy_from_slice(&len.to_be_bytes());
    }};
}

/// Builds the ISO BMFF `ftyp + moov + mvex` initialization segment including a 64-bit `mehd` placeholder
/// with configurable audio track inclusion (set `include_audio = false` for MSE when audio is G.711).
pub fn build_fmp4_init_segment_with_options(
    codec: &StreamCodecInfo,
    include_audio: bool,
) -> InitSegmentLayout {
    let mut buf = Vec::with_capacity(1024);
    write_box!(&mut buf, b"ftyp", {
        buf.extend_from_slice(b"iso6"); // major_brand
        buf.put_u32(0x0000_0200);
        buf.extend_from_slice(b"iso6isomiso5dash");
    });

    let has_audio = include_audio && codec.audio_codec.is_some();
    let next_track_id = if has_audio { 3u32 } else { 2u32 };
    let mvhd_duration_offset: u64;
    let mehd_duration_offset: u64;

    write_box!(&mut buf, b"moov", {
        write_box!(&mut buf, b"mvhd", {
            buf.put_u32(0); // version 0
            buf.put_u32(0); // creation_time
            buf.put_u32(0); // modification_time
            buf.put_u32(VIDEO_TIMESCALE);
            mvhd_duration_offset = buf.len() as u64;
            buf.put_u32(0); // duration (patched on finalize / crash recovery)
            buf.put_u32(0x0001_0000); // rate
            buf.put_u16(0x0100); // volume
            buf.put_u16(0);
            buf.put_u64(0);
            for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
                buf.put_u32(v);
            }
            for _ in 0..6 {
                buf.put_u32(0);
            }
            buf.put_u32(next_track_id);
        });

        write_video_trak(&mut buf, codec);
        if has_audio && let Some(ref audio_kind) = codec.audio_codec {
            write_audio_trak(&mut buf, codec, audio_kind);
        }

        write_box!(&mut buf, b"mvex", {
            write_box!(&mut buf, b"mehd", {
                buf.put_u32(0x0100_0000); // version 1 (64-bit fragment_duration)
                mehd_duration_offset = buf.len() as u64;
                buf.put_u64(0); // placeholder updated on segment close / recovery
            });
            write_trex(&mut buf, 1);
            if has_audio {
                write_trex(&mut buf, 2);
            }
        });
    });

    InitSegmentLayout {
        bytes: buf,
        mvhd_duration_offset,
        mehd_duration_offset,
    }
}

/// Builds the ISO BMFF `ftyp + moov + mvex` initialization segment including all tracks on disk.
pub fn build_fmp4_init_segment_with_offsets(codec: &StreamCodecInfo) -> InitSegmentLayout {
    build_fmp4_init_segment_with_options(codec, true)
}

/// Builds the ISO BMFF `ftyp + moov + mvex` initialization segment bytes.
pub fn build_fmp4_init_segment(codec: &StreamCodecInfo) -> Vec<u8> {
    build_fmp4_init_segment_with_offsets(codec).bytes
}

fn write_video_trak(buf: &mut Vec<u8>, codec: &StreamCodecInfo) {
    write_box!(buf, b"trak", {
        write_box!(buf, b"tkhd", {
            buf.put_u32(7); // version 0, flags=enabled|in_movie|in_preview
            buf.put_u32(0);
            buf.put_u32(0);
            buf.put_u32(1); // track_id = 1
            buf.put_u32(0);
            buf.put_u32(0);
            buf.put_u64(0);
            buf.put_u16(0);
            buf.put_u16(0);
            buf.put_u16(0);
            buf.put_u16(0);
            for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
                buf.put_u32(v);
            }
            buf.put_u32(codec.width << 16);
            buf.put_u32(codec.height << 16);
        });
        write_box!(buf, b"mdia", {
            write_box!(buf, b"mdhd", {
                buf.put_u32(0);
                buf.put_u32(0);
                buf.put_u32(0);
                buf.put_u32(VIDEO_TIMESCALE);
                buf.put_u32(0);
                buf.put_u32(0x55c4_0000);
            });
            write_box!(buf, b"hdlr", {
                buf.put_u32(0);
                buf.put_u32(0);
                buf.extend_from_slice(b"vide");
                buf.extend_from_slice(&[0u8; 12]);
                buf.extend_from_slice(b"VideoHandler\0");
            });
            write_box!(buf, b"minf", {
                write_box!(buf, b"vmhd", {
                    buf.put_u32(1);
                    buf.put_u64(0);
                });
                write_dinf(buf);
                write_box!(buf, b"stbl", {
                    write_box!(buf, b"stsd", {
                        buf.put_u32(0);
                        buf.put_u32(1);
                        if !codec.video_sample_entry.is_empty() {
                            buf.extend_from_slice(&codec.video_sample_entry);
                        } else {
                            write_fallback_avc1_entry(buf, codec.width as u16, codec.height as u16);
                        }
                    });
                    write_empty_stbl_tail(buf);
                });
            });
        });
    });
}

fn write_audio_trak(buf: &mut Vec<u8>, codec: &StreamCodecInfo, audio_kind: &AudioCodecType) {
    let rate = codec.audio_sample_rate.max(8_000);
    let channels = codec.audio_channels.max(1);
    write_box!(buf, b"trak", {
        write_box!(buf, b"tkhd", {
            buf.put_u32(7);
            buf.put_u32(0);
            buf.put_u32(0);
            buf.put_u32(2); // track_id = 2
            buf.put_u32(0);
            buf.put_u32(0);
            buf.put_u64(0);
            buf.put_u16(0);
            buf.put_u16(0);
            buf.put_u16(0x0100);
            buf.put_u16(0);
            for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
                buf.put_u32(v);
            }
            buf.put_u32(0);
            buf.put_u32(0);
        });
        write_box!(buf, b"mdia", {
            write_box!(buf, b"mdhd", {
                buf.put_u32(0);
                buf.put_u32(0);
                buf.put_u32(0);
                buf.put_u32(rate);
                buf.put_u32(0);
                buf.put_u32(0x55c4_0000);
            });
            write_box!(buf, b"hdlr", {
                buf.put_u32(0);
                buf.put_u32(0);
                buf.extend_from_slice(b"soun");
                buf.extend_from_slice(&[0u8; 12]);
                buf.extend_from_slice(b"SoundHandler\0");
            });
            write_box!(buf, b"minf", {
                write_box!(buf, b"smhd", {
                    buf.put_u32(0);
                    buf.put_u32(0);
                });
                write_dinf(buf);
                write_box!(buf, b"stbl", {
                    write_box!(buf, b"stsd", {
                        buf.put_u32(0);
                        buf.put_u32(1);
                        if let Some(ref entry) = codec.audio_sample_entry {
                            buf.extend_from_slice(entry);
                        } else {
                            let tag: &[u8; 4] = match audio_kind {
                                AudioCodecType::Pcmu => b"ulaw",
                                AudioCodecType::Pcma => b"alaw",
                                AudioCodecType::Opus => b"Opus",
                                AudioCodecType::Aac => b"mp4a",
                            };
                            write_box!(buf, tag, {
                                buf.extend_from_slice(&[0u8; 6]);
                                buf.put_u16(1); // data_reference_index
                                buf.extend_from_slice(&[0u8; 8]);
                                buf.put_u16(channels);
                                buf.put_u16(16);
                                buf.put_u32(0);
                                buf.put_u32(rate << 16);
                                if matches!(audio_kind, AudioCodecType::Opus) {
                                    write_box!(buf, b"dOps", {
                                        buf.put_u8(0); // version
                                        buf.put_u8(channels as u8);
                                        buf.put_u16(3840);
                                        buf.put_u32(48_000);
                                        buf.put_u16(0);
                                        buf.put_u8(0);
                                    });
                                }
                            });
                        }
                    });
                    write_empty_stbl_tail(buf);
                });
            });
        });
    });
}

fn write_dinf(buf: &mut Vec<u8>) {
    write_box!(buf, b"dinf", {
        write_box!(buf, b"dref", {
            buf.put_u32(0);
            buf.put_u32(1);
            write_box!(buf, b"url ", {
                buf.put_u32(1);
            });
        });
    });
}

fn write_empty_stbl_tail(buf: &mut Vec<u8>) {
    for tag in [b"stts", b"stsc", b"stco"] {
        write_box!(buf, tag, {
            buf.put_u64(0);
        });
    }
    write_box!(buf, b"stsz", {
        buf.put_u32(0);
        buf.put_u32(0);
        buf.put_u32(0);
    });
}

fn write_trex(buf: &mut Vec<u8>, track_id: u32) {
    write_box!(buf, b"trex", {
        buf.put_u32(0);
        buf.put_u32(track_id);
        buf.put_u32(1);
        buf.put_u32(0);
        buf.put_u32(0);
        buf.put_u32(0);
    });
}

fn write_fallback_avc1_entry(buf: &mut Vec<u8>, width: u16, height: u16) {
    write_box!(buf, b"avc1", {
        buf.extend_from_slice(&[0u8; 6]);
        buf.put_u16(1);
        buf.extend_from_slice(&[0u8; 16]);
        buf.put_u16(width);
        buf.put_u16(height);
        buf.put_u32(0x0048_0000);
        buf.put_u32(0x0048_0000);
        buf.put_u32(0);
        buf.put_u16(1);
        buf.extend_from_slice(&[0u8; 32]);
        buf.put_u16(0x0018);
        buf.put_i16(-1);
        write_box!(buf, b"avcC", {
            buf.extend_from_slice(&[
                0x01, 0x42, 0x00, 0x1e, 0xff, 0xe1, 0x00, 0x07, 0x67, 0x42, 0x00, 0x1e, 0xf8, 0x41,
                0xa2, 0x01, 0x00, 0x04, 0x68, 0xce, 0x38, 0x80,
            ]);
        });
    });
}

pub fn build_fmp4_fragment(
    seq_num: u32,
    video_decode_time: u64,
    video_samples: &[Fmp4Sample],
    has_audio_track: bool,
    audio_decode_time: u64,
    audio_samples: &[Fmp4Sample],
) -> BytesMut {
    let mut moof = BytesMut::with_capacity(512);
    moof.extend_from_slice(&[0, 0, 0, 0, b'm', b'o', b'o', b'f']);

    // mfhd
    let mfhd_pos = moof.len();
    moof.extend_from_slice(&[0, 0, 0, 16, b'm', b'f', b'h', b'd']);
    moof.put_u32(0);
    moof.put_u32(seq_num);
    let _ = mfhd_pos;

    // Video traf (track_id = 1)
    let video_data_offset_pos = write_traf(&mut moof, 1, video_decode_time, video_samples);
    let video_payload_len: usize = video_samples.iter().map(|s| s.data.len()).sum();

    // Optional Audio traf (track_id = 2)
    let audio_data_offset_pos = if has_audio_track && !audio_samples.is_empty() {
        Some(write_traf(&mut moof, 2, audio_decode_time, audio_samples))
    } else {
        None
    };

    let moof_len = moof.len() as u32;
    moof[0..4].copy_from_slice(&moof_len.to_be_bytes());

    // Patch data_offset fields (relative to start of moof -> mdat header is +8 bytes)
    let video_data_offset = (moof_len + 8) as i32;
    moof[video_data_offset_pos..video_data_offset_pos + 4]
        .copy_from_slice(&video_data_offset.to_be_bytes());
    if let Some(a_pos) = audio_data_offset_pos {
        let audio_data_offset = (moof_len + 8 + video_payload_len as u32) as i32;
        moof[a_pos..a_pos + 4].copy_from_slice(&audio_data_offset.to_be_bytes());
    }

    let audio_payload_len: usize = audio_samples.iter().map(|s| s.data.len()).sum();
    let mdat_len = (8 + video_payload_len + audio_payload_len) as u32;
    moof.reserve(mdat_len as usize);
    moof.put_u32(mdat_len);
    moof.extend_from_slice(b"mdat");
    for s in video_samples {
        moof.extend_from_slice(&s.data);
    }
    if audio_data_offset_pos.is_some() {
        for s in audio_samples {
            moof.extend_from_slice(&s.data);
        }
    }
    moof
}

fn write_traf(
    moof: &mut BytesMut,
    track_id: u32,
    decode_time: u64,
    samples: &[Fmp4Sample],
) -> usize {
    let traf_pos = moof.len();
    moof.extend_from_slice(&[0, 0, 0, 0, b't', b'r', b'a', b'f']);

    let multi_keyframes = track_id == 1 && samples.iter().skip(1).any(|s| s.is_keyframe);
    let default_sample_flags: u32 = if track_id == 1 {
        0x0101_0000 // non-sync predicted frame by default
    } else {
        0x0200_0000 // audio frames are random-access
    };

    // tfhd (0x02_0020 = default-base-is-moof | default-sample-flags-present)
    moof.put_u32(20);
    moof.extend_from_slice(b"tfhd");
    moof.put_u32(0x02_0020);
    moof.put_u32(track_id);
    moof.put_u32(default_sample_flags);

    // tfdt (version 1, 64-bit baseMediaDecodeTime)
    moof.put_u32(20);
    moof.extend_from_slice(b"tfdt");
    moof.put_u32(0x0100_0000);
    moof.put_u64(decode_time);

    // trun: use `first_sample_flags` (0x00_0305) when at most sample 0 is keyframe,
    // or per-sample flags (0x00_0701) if multiple keyframes sit in one fragment.
    let trun_pos = moof.len();
    moof.extend_from_slice(&[0, 0, 0, 0, b't', b'r', b'u', b'n']);
    let use_first_flags = !multi_keyframes;
    let trun_flags: u32 = if use_first_flags {
        0x00_0305
    } else {
        0x00_0701
    };
    moof.put_u32(trun_flags);
    moof.put_u32(samples.len() as u32);
    let data_offset_pos = moof.len();
    moof.put_i32(0); // patched later

    if use_first_flags {
        let first_flags = if samples.first().is_some_and(|s| s.is_keyframe) || track_id != 1 {
            0x0200_0000
        } else {
            0x0101_0000
        };
        moof.put_u32(first_flags);
    }

    for s in samples {
        moof.put_u32(s.duration_ticks.max(1));
        moof.put_u32(s.data.len() as u32);
        if !use_first_flags {
            let flags: u32 = if track_id == 1 && !s.is_keyframe {
                0x0101_0000
            } else {
                0x0200_0000
            };
            moof.put_u32(flags);
        }
    }

    let trun_len = (moof.len() - trun_pos) as u32;
    moof[trun_pos..trun_pos + 4].copy_from_slice(&trun_len.to_be_bytes());
    let traf_len = (moof.len() - traf_pos) as u32;
    moof[traf_pos..traf_pos + 4].copy_from_slice(&traf_len.to_be_bytes());
    data_offset_pos
}

/// Builds an ISO/IEC 14496-12 `mfra` box (`tfra` per track + trailing 16-byte `mfro`) for instant seeking.
pub fn build_mfra_box(video_entries: &[(u64, u64)], audio_entries: &[(u64, u64)]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(128 + (video_entries.len() + audio_entries.len()) * 19);
    let mfro_parent_size_pos: usize;
    write_box!(&mut buf, b"mfra", {
        write_tfra(&mut buf, 1, 1, video_entries);
        if !audio_entries.is_empty() {
            let audio_traf_num = if video_entries.is_empty() { 1 } else { 2 };
            write_tfra(&mut buf, 2, audio_traf_num, audio_entries);
        }
        write_box!(&mut buf, b"mfro", {
            buf.put_u32(0); // version 0, flags 0
            mfro_parent_size_pos = buf.len();
            buf.put_u32(0); // patched immediately below with total mfra size
        });
    });
    let total_len = buf.len() as u32;
    buf[mfro_parent_size_pos..mfro_parent_size_pos + 4].copy_from_slice(&total_len.to_be_bytes());
    buf
}

fn write_tfra(buf: &mut Vec<u8>, track_id: u32, traf_num: u8, entries: &[(u64, u64)]) {
    write_box!(buf, b"tfra", {
        buf.put_u32(0x0100_0000); // version 1 (64-bit time + moof_offset), flags 0
        buf.put_u32(track_id);
        buf.put_u32(0); // 1 byte each for traf_number, trun_number, sample_number
        buf.put_u32(entries.len() as u32);
        for &(time, moof_offset) in entries {
            buf.put_u64(time);
            buf.put_u64(moof_offset);
            buf.put_u8(traf_num);
            buf.put_u8(1); // trun_number = 1
            buf.put_u8(1); // sample_number = 1 (keyframe at start of GOP)
        }
    });
}

/// Patches `mvhd.duration` (32-bit BE) and `mehd.fragment_duration` (64-bit BE) in-place via `seek + write`.
pub fn patch_moov_durations_in_file(
    file: &mut File,
    mvhd_offset: Option<u64>,
    mehd_offset: Option<u64>,
    duration_90k: u64,
) -> Result<(), AppError> {
    if let Some(off) = mvhd_offset {
        let dur32 = duration_90k.min(u64::from(u32::MAX)) as u32;
        file.seek(SeekFrom::Start(off))?;
        file.write_all(&dur32.to_be_bytes())?;
    }
    if let Some(off) = mehd_offset {
        file.seek(SeekFrom::Start(off))?;
        file.write_all(&duration_90k.to_be_bytes())?;
    }
    Ok(())
}

/// Locates file offsets of `mvhd.duration` (v0) and `mvex -> mehd.fragment_duration` (v1) inside `moov`.
pub fn find_moov_duration_offsets(
    moov_body: &[u8],
    moov_file_offset: u64,
) -> (Option<u64>, Option<u64>) {
    let mut mvhd_offset = None;
    let mut mehd_offset = None;
    let body_base = moov_file_offset + 8;
    let mut pos = 0usize;

    while pos + 8 <= moov_body.len() {
        let sz = u32::from_be_bytes([
            moov_body[pos],
            moov_body[pos + 1],
            moov_body[pos + 2],
            moov_body[pos + 3],
        ]) as usize;
        if sz < 8 || pos + sz > moov_body.len() {
            break;
        }
        let tag = &moov_body[pos + 4..pos + 8];
        let child = &moov_body[pos + 8..pos + sz];
        let child_file_base = body_base + pos as u64 + 8;

        if tag == b"mvhd" && child.len() >= 20 && child[0] == 0 {
            mvhd_offset = Some(child_file_base + 16);
        } else if tag == b"mvex" {
            let mut mpos = 0usize;
            while mpos + 8 <= child.len() {
                let msz = u32::from_be_bytes([
                    child[mpos],
                    child[mpos + 1],
                    child[mpos + 2],
                    child[mpos + 3],
                ]) as usize;
                if msz < 8 || mpos + msz > child.len() {
                    break;
                }
                if &child[mpos + 4..mpos + 8] == b"mehd" && msz >= 20 && child[mpos + 8] == 1 {
                    mehd_offset = Some(child_file_base + mpos as u64 + 12);
                }
                mpos += msz;
            }
        }
        pos += sz;
    }

    (mvhd_offset, mehd_offset)
}

/// Validates that raw bytes start with an ISO BMFF `ftyp` + `moov` header and counts valid `moof+mdat` pairs.
pub fn count_complete_fragments(data: &[u8]) -> Option<(usize, usize)> {
    if data.len() < 16 || &data[4..8] != b"ftyp" {
        return None;
    }
    let mut offset = 0usize;
    let mut saw_moov = false;
    let mut frag_count = 0usize;
    let mut pending_moof = false;
    let mut valid_end = 0usize;

    while offset + 8 <= data.len() {
        let size = u32::from_be_bytes(data[offset..offset + 4].try_into().ok()?) as usize;
        if size < 8 || offset + size > data.len() {
            break;
        }
        let fourcc = &data[offset + 4..offset + 8];
        if fourcc == b"moov" {
            saw_moov = true;
            valid_end = offset + size;
        } else if fourcc == b"moof" {
            pending_moof = true;
        } else if fourcc == b"mdat" && pending_moof {
            pending_moof = false;
            frag_count += 1;
            valid_end = offset + size;
        } else if !pending_moof && (fourcc == b"ftyp" || (saw_moov && fourcc == b"mfra")) {
            valid_end = offset + size;
        }
        offset += size;
    }

    if saw_moov {
        Some((frag_count, valid_end))
    } else {
        None
    }
}

/// Inspects an MP4 buffer and extracts `mvhd`/`mehd` durations and `mfra` (`tfra` + `mfro`) seek index details.
pub fn inspect_fmp4_seek_metadata(data: &[u8]) -> Option<Fmp4SeekMetadata> {
    let mut offset = 0usize;
    let mut mvhd_duration = None;
    let mut mehd_duration = None;
    let mut mfra_box_size = 0u32;
    let mut mfro_parent_size = 0u32;
    let mut tfra_video_entries = Vec::new();
    let mut tfra_audio_entries = Vec::new();

    while offset + 8 <= data.len() {
        let size = u32::from_be_bytes(data[offset..offset + 4].try_into().ok()?) as usize;
        if size < 8 || offset + size > data.len() {
            break;
        }
        let tag = &data[offset + 4..offset + 8];
        let body = &data[offset + 8..offset + size];

        if tag == b"moov" {
            let (mvhd_off, mehd_off) = find_moov_duration_offsets(body, offset as u64);
            if let Some(off) = mvhd_off.map(|v| v as usize)
                && off + 4 <= data.len()
            {
                mvhd_duration = Some(u32::from_be_bytes(data[off..off + 4].try_into().ok()?));
            }
            if let Some(off) = mehd_off.map(|v| v as usize)
                && off + 8 <= data.len()
            {
                mehd_duration = Some(u64::from_be_bytes(data[off..off + 8].try_into().ok()?));
            }
        } else if tag == b"mfra" {
            mfra_box_size = size as u32;
            let mut mpos = 0usize;
            while mpos + 8 <= body.len() {
                let csz = u32::from_be_bytes(body[mpos..mpos + 4].try_into().ok()?) as usize;
                if csz < 8 || mpos + csz > body.len() {
                    break;
                }
                let ctag = &body[mpos + 4..mpos + 8];
                let cbody = &body[mpos + 8..mpos + csz];
                if ctag == b"tfra" && cbody.len() >= 16 {
                    let version = cbody[0];
                    let track_id = u32::from_be_bytes(cbody[4..8].try_into().ok()?);
                    let ls = u32::from_be_bytes(cbody[8..12].try_into().ok()?);
                    let traf_len = (((ls >> 4) & 0x03) + 1) as usize;
                    let trun_len = (((ls >> 2) & 0x03) + 1) as usize;
                    let samp_len = ((ls & 0x03) + 1) as usize;
                    let count = u32::from_be_bytes(cbody[12..16].try_into().ok()?) as usize;
                    let mut cur = 16usize;
                    let mut entries = Vec::with_capacity(count);
                    for _ in 0..count {
                        let (time, moof_off) = if version == 1 {
                            if cur + 16 > cbody.len() {
                                break;
                            }
                            let t = u64::from_be_bytes(cbody[cur..cur + 8].try_into().ok()?);
                            let o = u64::from_be_bytes(cbody[cur + 8..cur + 16].try_into().ok()?);
                            cur += 16;
                            (t, o)
                        } else {
                            if cur + 8 > cbody.len() {
                                break;
                            }
                            let t =
                                u64::from(u32::from_be_bytes(cbody[cur..cur + 4].try_into().ok()?));
                            let o = u64::from(u32::from_be_bytes(
                                cbody[cur + 4..cur + 8].try_into().ok()?,
                            ));
                            cur += 8;
                            (t, o)
                        };
                        let step = traf_len + trun_len + samp_len;
                        if cur + step > cbody.len() {
                            break;
                        }
                        cur += step;
                        entries.push((time, moof_off));
                    }
                    if track_id == 1 {
                        tfra_video_entries = entries;
                    } else if track_id == 2 {
                        tfra_audio_entries = entries;
                    }
                } else if ctag == b"mfro" && cbody.len() >= 8 {
                    mfro_parent_size = u32::from_be_bytes(cbody[4..8].try_into().ok()?);
                }
                mpos += csz;
            }
        }
        offset += size;
    }

    Some(Fmp4SeekMetadata {
        mvhd_duration: mvhd_duration?,
        mehd_fragment_duration: mehd_duration?,
        mfra_box_size,
        mfro_parent_size,
        tfra_video_entries,
        tfra_audio_entries,
    })
}

pub fn build_gop_index_entry_count(blob: &[u8]) -> usize {
    blob.len() / GOP_INDEX_ENTRY_LEN
}
