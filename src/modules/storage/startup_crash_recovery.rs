use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use rusqlite::params;

use crate::db::db_batch_writer::DbBatchWriter;
use crate::db::sqlite_pool::SqlitePool;
use crate::events::event_bus::EventBus;
use crate::events::system_event::SystemEvent;
use crate::utils::api_response::AppError;
use crate::utils::path_validator::resolve_inside_base;

use super::micro_fmp4_writer::{
    build_mfra_box, find_moov_duration_offsets, patch_moov_durations_in_file,
};

const VIDEO_TIMESCALE: u64 = 90_000;

#[derive(Debug, Clone)]
pub struct RecoveryReport {
    pub scanned: usize,
    pub recovered: usize,
    pub missing_files: usize,
}

#[derive(Debug, Clone)]
struct OrphanRow {
    id: i64,
    camera_id: i64,
    start_time_ms: i64,
    relative_path: String,
    mount_path: String,
}

#[derive(Debug, Clone)]
struct ParsedMoofInfo {
    moof_offset: u64,
    moof_size: u64,
    video_tfdt: Option<u64>,
    video_ticks: u64,
    video_dur_ms: u16,
    has_sync: bool,
    has_audio: bool,
    audio_tfdt: Option<u64>,
    audio_ticks: u64,
}

#[derive(Debug, Clone)]
struct ParsedTrafInfo {
    track_id: u32,
    tfdt: Option<u64>,
    total_ticks: u64,
    has_sync: bool,
}

/// Scans `recording_segments` with `status = 'in_progress'`, sequentially walks valid ISO BMFF
/// `moof + mdat` boxes from the beginning of each `.mp4` file, truncates incomplete trailing bytes
/// via `set_len()` (`ftruncate`), appends a seekable `mfra` (`tfra` + `mfro`) index box, patches
/// `mvhd` & `mvex -> mehd` durations, recalculates DB metadata, and marks each segment `'recovered'`.
pub fn run_startup_crash_recovery(
    pool: &SqlitePool,
    writer: &DbBatchWriter,
    event_bus: &EventBus,
) -> Result<RecoveryReport, AppError> {
    let orphans = pool.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT r.id, r.camera_id, r.start_time_ms, r.relative_path, v.mount_path \
             FROM recording_segments r \
             JOIN storage_volumes v ON v.id = r.volume_id \
             WHERE r.status = 'in_progress' \
             ORDER BY r.id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(OrphanRow {
                    id: r.get(0)?,
                    camera_id: r.get(1)?,
                    start_time_ms: r.get(2)?,
                    relative_path: r.get(3)?,
                    mount_path: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;

    let mut report = RecoveryReport {
        scanned: orphans.len(),
        recovered: 0,
        missing_files: 0,
    };

    for row in orphans {
        let mount_path = Path::new(&row.mount_path);
        let Ok(abs_path) = resolve_inside_base(mount_path, &row.relative_path) else {
            report.missing_files += 1;
            continue;
        };
        if !abs_path.exists() {
            report.missing_files += 1;
            let seg_id = row.id;
            writer.exec_blocking(move |conn| {
                conn.execute(
                    "DELETE FROM recording_segments WHERE id = ?1",
                    params![seg_id],
                )?;
                Ok(())
            })?;
            continue;
        }

        let summary = recover_single_fmp4_file(&abs_path)?;
        if !summary.has_valid_init {
            let _ = fs::remove_file(&abs_path);
            let seg_id = row.id;
            writer.exec_blocking(move |conn| {
                conn.execute(
                    "DELETE FROM recording_segments WHERE id = ?1",
                    params![seg_id],
                )?;
                Ok(())
            })?;
            report.missing_files += 1;
            continue;
        }

        let end_time_ms = row.start_time_ms + summary.total_duration_ms;
        let seg_id = row.id;
        let cam_id = row.camera_id;
        let dur_ms = summary.total_duration_ms;
        let size_bytes = summary.valid_bytes as i64;
        let gop_blob = summary.gop_index_blob;

        writer.exec_blocking(move |conn| {
            conn.execute(
                "UPDATE recording_segments \
                 SET end_time_ms = ?1, duration_ms = ?2, size_bytes = ?3, status = 'recovered', \
                     gop_index_blob = ?4 \
                 WHERE id = ?5",
                params![end_time_ms, dur_ms, size_bytes, gop_blob, seg_id],
            )?;
            Ok(())
        })?;

        event_bus.publish(SystemEvent::SegmentRecovered {
            camera_id: cam_id,
            segment_id: seg_id,
            duration_ms: dur_ms,
        });
        report.recovered += 1;
    }

    Ok(report)
}

#[derive(Debug, Clone)]
pub struct FileRecoverySummary {
    pub has_valid_init: bool,
    pub valid_bytes: u64,
    pub total_duration_ms: i64,
    pub gop_count: usize,
    pub gop_index_blob: Vec<u8>,
}

/// Inspects an `.mp4` file from byte 0, verifies complete `ftyp + moov` + `moof + mdat` pairs,
/// truncates trailing incomplete bytes using `File::set_len` (`ftruncate`), appends a seekable
/// `mfra` (`tfra` + `mfro`) index, patches `mvhd`/`mehd` durations, and rebuilds `gop_index_blob`.
pub fn recover_single_fmp4_file(path: &Path) -> Result<FileRecoverySummary, AppError> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let file_len = file.metadata()?.len();

    let mut offset = 0u64;
    let mut saw_ftyp = false;
    let mut saw_moov = false;
    let mut mvhd_duration_offset: Option<u64> = None;
    let mut mehd_duration_offset: Option<u64> = None;
    let mut last_valid_end = 0u64;
    let mut pending_moof: Option<ParsedMoofInfo> = None;
    let mut total_video_ticks = 0u64;
    let mut total_audio_ticks = 0u64;
    let mut total_duration_ms = 0i64;
    let mut gop_count = 0usize;
    let mut gop_index_blob = Vec::new();
    let mut video_tfra_entries: Vec<(u64, u64)> = Vec::new();
    let mut audio_tfra_entries: Vec<(u64, u64)> = Vec::new();

    while offset + 8 <= file_len {
        file.seek(SeekFrom::Start(offset))?;
        let mut hdr = [0u8; 8];
        if file.read_exact(&mut hdr).is_err() {
            break;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let fourcc = [hdr[4], hdr[5], hdr[6], hdr[7]];

        let (hdr_len, box_size) = if size32 == 1 {
            if offset + 16 > file_len {
                break;
            }
            let mut ext = [0u8; 8];
            if file.read_exact(&mut ext).is_err() {
                break;
            }
            (16u64, u64::from_be_bytes(ext))
        } else {
            (8u64, u64::from(size32))
        };

        if box_size < hdr_len || offset.saturating_add(box_size) > file_len {
            break;
        }

        if fourcc == *b"ftyp" {
            saw_ftyp = true;
            last_valid_end = offset + box_size;
        } else if fourcc == *b"moov" {
            saw_moov = true;
            last_valid_end = offset + box_size;
            let body_len = (box_size - hdr_len) as usize;
            let mut moov_body = vec![0u8; body_len];
            file.seek(SeekFrom::Start(offset + hdr_len))?;
            if file.read_exact(&mut moov_body).is_ok() {
                let (mvhd_off, mehd_off) = find_moov_duration_offsets(&moov_body, offset);
                mvhd_duration_offset = mvhd_off;
                mehd_duration_offset = mehd_off;
            }
        } else if fourcc == *b"moof" && saw_ftyp && saw_moov {
            let mut moof_buf = vec![0u8; box_size as usize];
            file.seek(SeekFrom::Start(offset))?;
            if file.read_exact(&mut moof_buf).is_err() {
                break;
            }
            pending_moof = Some(parse_moof_track_info(&moof_buf, offset, box_size));
        } else if fourcc == *b"mdat" && saw_ftyp && saw_moov {
            if let Some(info) = pending_moof.take() {
                let total_frag_size = info.moof_size + box_size;
                let end_pos = offset + box_size;
                last_valid_end = end_pos;

                let video_pts = info.video_tfdt.unwrap_or(total_video_ticks);
                video_tfra_entries.push((video_pts, info.moof_offset));
                if info.has_audio {
                    let audio_pts = info.audio_tfdt.unwrap_or(total_audio_ticks);
                    audio_tfra_entries.push((audio_pts, info.moof_offset));
                }

                total_video_ticks += info.video_ticks;
                total_audio_ticks += info.audio_ticks;
                total_duration_ms += i64::from(info.video_dur_ms);
                gop_count += 1;
                gop_index_blob.extend_from_slice(&info.moof_offset.to_le_bytes());
                gop_index_blob.extend_from_slice(&(total_frag_size as u32).to_le_bytes());
                gop_index_blob.extend_from_slice(&info.video_dur_ms.to_le_bytes());
                let flags: u16 = if info.has_sync { 1 } else { 0 };
                gop_index_blob.extend_from_slice(&flags.to_le_bytes());
            }
        } else if pending_moof.is_some() {
            // Unexpected box between moof and mdat -> stop before the incomplete moof
            break;
        }

        offset += box_size;
    }

    let has_valid_init = saw_ftyp && saw_moov;
    if has_valid_init {
        if last_valid_end != file_len {
            file.set_len(last_valid_end)?;
        }
        if !video_tfra_entries.is_empty() {
            let mfra = build_mfra_box(&video_tfra_entries, &audio_tfra_entries);
            file.seek(SeekFrom::Start(last_valid_end))?;
            file.write_all(&mfra)?;
            last_valid_end += mfra.len() as u64;
            patch_moov_durations_in_file(
                &mut file,
                mvhd_duration_offset,
                mehd_duration_offset,
                total_video_ticks,
            )?;
        }
        file.sync_data()?;
    }

    Ok(FileRecoverySummary {
        has_valid_init,
        valid_bytes: last_valid_end,
        total_duration_ms,
        gop_count,
        gop_index_blob,
    })
}

fn parse_moof_track_info(moof: &[u8], moof_offset: u64, moof_size: u64) -> ParsedMoofInfo {
    let mut video_tfdt = None;
    let mut video_ticks = 0u64;
    let mut has_sync = false;
    let mut has_audio = false;
    let mut audio_tfdt = None;
    let mut audio_ticks = 0u64;

    if moof.len() >= 16 {
        let mut pos = 8usize;
        while pos + 8 <= moof.len() {
            let sz = u32::from_be_bytes([moof[pos], moof[pos + 1], moof[pos + 2], moof[pos + 3]])
                as usize;
            if sz < 8 || pos + sz > moof.len() {
                break;
            }
            if &moof[pos + 4..pos + 8] == b"traf"
                && let Some(traf) = parse_traf_info(&moof[pos + 8..pos + sz])
            {
                if traf.track_id == 1 {
                    video_tfdt = traf.tfdt;
                    video_ticks = traf.total_ticks;
                    has_sync = traf.has_sync;
                } else if traf.track_id == 2 {
                    has_audio = true;
                    audio_tfdt = traf.tfdt;
                    audio_ticks = traf.total_ticks;
                }
            }
            pos += sz;
        }
    }

    let video_dur_ms = ((video_ticks * 1_000) / VIDEO_TIMESCALE).min(u64::from(u16::MAX)) as u16;
    ParsedMoofInfo {
        moof_offset,
        moof_size,
        video_tfdt,
        video_ticks,
        video_dur_ms,
        has_sync,
        has_audio,
        audio_tfdt,
        audio_ticks,
    }
}

fn parse_traf_info(traf_body: &[u8]) -> Option<ParsedTrafInfo> {
    let mut pos = 0usize;
    let mut track_id = 0u32;
    let mut tfdt = None;
    let mut total_ticks = 0u64;
    let mut has_sync = false;

    while pos + 8 <= traf_body.len() {
        let sz = u32::from_be_bytes([
            traf_body[pos],
            traf_body[pos + 1],
            traf_body[pos + 2],
            traf_body[pos + 3],
        ]) as usize;
        if sz < 8 || pos + sz > traf_body.len() {
            break;
        }
        let tag = &traf_body[pos + 4..pos + 8];
        let body = &traf_body[pos + 8..pos + sz];
        if tag == b"tfhd" && body.len() >= 8 {
            track_id = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
        } else if tag == b"tfdt" && body.len() >= 8 {
            let version = body[0];
            if version == 1 && body.len() >= 12 {
                tfdt = Some(u64::from_be_bytes([
                    body[4], body[5], body[6], body[7], body[8], body[9], body[10], body[11],
                ]));
            } else if version == 0 {
                tfdt = Some(u64::from(u32::from_be_bytes([
                    body[4], body[5], body[6], body[7],
                ])));
            }
        } else if tag == b"trun" && body.len() >= 8 {
            let flags = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
            let sample_count = u32::from_be_bytes([body[4], body[5], body[6], body[7]]) as usize;
            let mut cursor = 8usize;
            if (flags & 0x000001) != 0 {
                cursor += 4;
            }
            if (flags & 0x000004) != 0 && cursor + 4 <= body.len() {
                let first_flags = u32::from_be_bytes([
                    body[cursor],
                    body[cursor + 1],
                    body[cursor + 2],
                    body[cursor + 3],
                ]);
                if sample_count > 0 && (first_flags & 0x0001_0000) == 0 {
                    has_sync = true;
                }
                cursor += 4;
            }
            let has_dur = (flags & 0x000100) != 0;
            let has_size = (flags & 0x000200) != 0;
            let has_flags = (flags & 0x000400) != 0;
            let has_cts = (flags & 0x000800) != 0;

            for _ in 0..sample_count {
                if has_dur {
                    if cursor + 4 > body.len() {
                        break;
                    }
                    let d = u32::from_be_bytes([
                        body[cursor],
                        body[cursor + 1],
                        body[cursor + 2],
                        body[cursor + 3],
                    ]);
                    total_ticks += u64::from(d);
                    cursor += 4;
                }
                if has_size {
                    if cursor + 4 > body.len() {
                        break;
                    }
                    cursor += 4;
                }
                if has_flags {
                    if cursor + 4 > body.len() {
                        break;
                    }
                    let f = u32::from_be_bytes([
                        body[cursor],
                        body[cursor + 1],
                        body[cursor + 2],
                        body[cursor + 3],
                    ]);
                    // sample_is_non_sync_sample flag is bit 16 (0x00010000)
                    if (f & 0x0001_0000) == 0 {
                        has_sync = true;
                    }
                    cursor += 4;
                }
                if has_cts {
                    cursor += 4;
                }
            }
        }
        pos += sz;
    }

    if track_id > 0 {
        Some(ParsedTrafInfo {
            track_id,
            tfdt,
            total_ticks,
            has_sync,
        })
    } else {
        None
    }
}
