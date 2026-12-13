use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Arc;

use bytes::Bytes;
use rusqlite::params;
use tempfile::TempDir;

use swatch::config::app_config::bootstrap_system;
use swatch::db::db_batch_writer::DbBatchWriter;
use swatch::db::sqlite_pool::SqlitePool;
use swatch::events::event_bus::EventBus;
use swatch::modules::cameras::record_schedule_evaluator::should_record_at;
use swatch::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};
use swatch::modules::ingest::prerecord_ring_buffer::PreRecordRingBuffer;
use swatch::modules::storage::fifo_pruner::enforce_volume_safety_and_prune;
use swatch::modules::storage::micro_fmp4_writer::{
    MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig, count_complete_fragments,
    inspect_fmp4_seek_metadata,
};
use swatch::modules::storage::startup_crash_recovery::{
    recover_single_fmp4_file, run_startup_crash_recovery,
};
use swatch::utils::path_validator::resolve_inside_base;

fn make_codec(width: u32, height: u32, tag: &[u8]) -> StreamCodecInfo {
    let mut fp = Vec::from(tag);
    fp.extend_from_slice(&width.to_be_bytes());
    fp.extend_from_slice(&height.to_be_bytes());
    StreamCodecInfo {
        video_codec: VideoCodecType::H264,
        width,
        height,
        fps: 25,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: fp,
        audio_codec: Some(AudioCodecType::Pcmu),
        audio_sample_rate: 8000,
        audio_channels: 1,
        audio_sample_entry: None,
    }
}

fn make_video_pkt(
    pts_90k: i64,
    wall_ms: i64,
    is_key: bool,
    payload_size: usize,
    codec: Option<StreamCodecInfo>,
) -> MediaPacket {
    MediaPacket {
        track: PacketTrack::Video,
        data: Bytes::from(vec![0xAA; payload_size]),
        pts_90k,
        dts_90k: pts_90k,
        duration_90k: 3600,
        wall_clock_ms: wall_ms,
        is_keyframe: is_key,
        codec_info: codec.map(Arc::new),
        session_epoch: 1,
        rtp_loss: 0,
    }
}

#[test]
fn schedule_evaluator_respects_modes_and_hhmm_windows() {
    // 2026-11-27 12:00:00 UTC is Friday
    let friday_noon = 1_795_780_800;
    assert!(should_record_at("always", "{}", friday_noon));
    assert!(!should_record_at("disabled", "{}", friday_noon));
    assert!(!should_record_at("events_only", "{}", friday_noon));

    let sched = r#"{"fri":["08:00-18:00"],"sat":["00:00-24:00"]}"#;
    assert!(should_record_at("always", sched, friday_noon));
    assert!(!should_record_at("always", sched, friday_noon + 8 * 3600));
}

#[test]
fn prerecord_ring_buffer_uses_duration_and_gops_with_ram_guard() {
    let mut ring = PreRecordRingBuffer::new(6, 15);
    let codec = make_codec(3840, 2160, b"4k-sps-pps");

    // Feed 4 GOPs of 2 seconds each (4K bitrate packets) under healthy RAM (60% free)
    for gop in 0..4i64 {
        let base_ms = 1_700_000_000_000 + gop * 2_000;
        let base_pts = gop * 180_000;
        ring.push(
            Arc::new(make_video_pkt(
                base_pts,
                base_ms,
                true,
                64_000,
                Some(codec.clone()),
            )),
            60.0,
        );
        ring.push(
            Arc::new(make_video_pkt(
                base_pts + 3600,
                base_ms + 500,
                false,
                16_000,
                None,
            )),
            60.0,
        );
    }
    assert!(ring.complete_gop_count() >= 2);
    assert!(ring.snapshot_packets().first().unwrap().is_keyframe);

    // Trigger low free RAM % (below 15% guard) -> ring shrinks to preserve OS stability
    ring.push(
        Arc::new(make_video_pkt(
            800_000,
            1_700_000_009_000,
            true,
            64_000,
            None,
        )),
        8.0,
    );
    assert!(ring.complete_gop_count() <= 1);
}

#[tokio::test]
async fn micro_fmp4_splits_on_sps_change_recovers_crash_and_enforces_safety_floor() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let bus = EventBus::new(64);

    // Seed 1 camera pointing to default volume
    let (vol_id, vol_uuid, vol_mount): (i64, String, String) = pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes WHERE is_default = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let cam_uuid = "cam-test-uuid-001".to_string();
    let cam_id = writer
        .exec_immediate({
            let cu = cam_uuid.clone();
            move |conn| {
                // Isolate segment creation from host free disk % until explicit 99.9% floor check below
                conn.execute(
                    "UPDATE storage_volumes SET min_free_percent = 0.0, reserved_free_bytes = 0 WHERE id = ?1",
                    params![vol_id],
                )?;
                conn.execute(
                    "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                     VALUES(?1, 'Test Cam', '192.168.1.50', 'rtsp://192.168.1.50/1', ?2, 1000)",
                    params![cu, vol_id],
                )?;
                Ok(conn.last_insert_rowid())
            }
        })
        .await
        .unwrap();

    let cam_cfg = WriterCameraConfig {
        camera_id: cam_id,
        camera_uuid: cam_uuid,
        stream_type: "main".to_string(),
        record_mode: "always".to_string(),
        record_schedule_json: "{}".to_string(),
        rotate_secs: 60,
        rotate_offset_sec: 0,
    };
    let vol_cfg = WriterVolumeConfig {
        volume_id: vol_id,
        volume_uuid: vol_uuid,
        mount_path: vol_mount.clone().into(),
        min_free_percent: 0.0,
        reserved_free_bytes: 0,
    };

    let mut fmp4 = MicroFmp4Writer::new(
        pool.clone(),
        writer.clone(),
        bus.clone(),
        boot.db_uuid.clone(),
        cam_cfg,
        vol_cfg,
    );

    // Segment 1: 1080p codec
    let codec_1080 = make_codec(1920, 1080, b"sps-1080p");
    let t0 = 1_795_780_000_000i64;
    fmp4.write_packet(&make_video_pkt(0, t0, true, 4096, Some(codec_1080.clone())))
        .unwrap();
    fmp4.write_packet(&MediaPacket {
        track: PacketTrack::Audio,
        data: Bytes::from(vec![0x55; 320]),
        pts_90k: 0,
        dts_90k: 0,
        duration_90k: 320,
        wall_clock_ms: t0 + 100,
        is_keyframe: true,
        codec_info: None,
        session_epoch: 1,
        rtp_loss: 0,
    })
    .unwrap();
    fmp4.write_packet(&make_video_pkt(
        180_000,
        t0 + 2_000,
        true,
        4096,
        Some(codec_1080.clone()),
    ))
    .unwrap();
    fmp4.write_packet(&make_video_pkt(
        360_000,
        t0 + 4_000,
        true,
        4096,
        Some(codec_1080),
    ))
    .unwrap();

    // Dynamic Codec / Resolution / SPS-PPS change -> MUST finalize segment 1 immediately and open segment 2!
    let codec_720 = make_codec(1280, 720, b"sps-720p-night");
    fmp4.write_packet(&make_video_pkt(
        540_000,
        t0 + 6_000,
        true,
        2048,
        Some(codec_720.clone()),
    ))
    .unwrap();
    fmp4.write_packet(&make_video_pkt(543_600, t0 + 6_040, false, 1024, None))
        .unwrap();
    fmp4.write_packet(&make_video_pkt(
        720_000,
        t0 + 8_000,
        true,
        2048,
        Some(codec_720.clone()),
    ))
    .unwrap();
    fmp4.write_packet(&make_video_pkt(
        900_000,
        t0 + 10_000,
        true,
        2048,
        Some(codec_720),
    ))
    .unwrap();
    // Do NOT close segment 2 -> simulate power-loss / kill -9 while segment 2 is `in_progress`!
    drop(fmp4);

    // Sync DbBatchWriter
    writer.exec_immediate(|_| Ok(())).await.unwrap();

    let segs: Vec<(i64, String, String, i64)> = pool
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, relative_path, status, width FROM recording_segments ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap();

    assert_eq!(
        segs.len(),
        2,
        "SPS/PPS/resolution change must split into 2 segments"
    );
    assert_eq!(segs[0].2, "completed");
    assert_eq!(segs[0].3, 1920);
    assert_eq!(segs[1].2, "in_progress");
    assert_eq!(segs[1].3, 1280);

    // Verify finalized Segment 1 has non-zero mehd/mvhd duration and valid trailing mfra (tfra + mfro)
    let seg1_abs = resolve_inside_base(std::path::Path::new(&vol_mount), &segs[0].1).unwrap();
    let seg1_bytes = std::fs::read(&seg1_abs).unwrap();
    let (seg1_frags, seg1_valid_end) = count_complete_fragments(&seg1_bytes).unwrap();
    assert_eq!(
        seg1_frags, 3,
        "Segment 1 should contain 3 flushed GOP fragments"
    );
    assert_eq!(seg1_valid_end, seg1_bytes.len());
    let seg1_seek = inspect_fmp4_seek_metadata(&seg1_bytes).expect("Segment 1 seek metadata");
    assert_eq!(seg1_seek.mehd_fragment_duration, 10_800);
    assert_eq!(
        u64::from(seg1_seek.mvhd_duration),
        seg1_seek.mehd_fragment_duration
    );
    assert!(seg1_seek.mfra_box_size > 0);
    assert_eq!(seg1_seek.mfro_parent_size, seg1_seek.mfra_box_size);
    assert_eq!(seg1_seek.tfra_video_entries.len(), seg1_frags);
    assert_eq!(
        seg1_seek.tfra_video_entries[0].0, 0,
        "first tfdt must start at 0"
    );
    assert_eq!(seg1_seek.tfra_video_entries[1].0, 3_600);
    assert_eq!(seg1_seek.tfra_video_entries[2].0, 7_200);
    assert_eq!(seg1_seek.tfra_audio_entries.len(), 1);
    for &(_t, off) in &seg1_seek.tfra_video_entries {
        let idx = off as usize;
        assert_eq!(&seg1_bytes[idx + 4..idx + 8], b"moof");
    }

    // Corrupt tail of segment 2 to simulate interrupted write mid-fragment during `kill -9`
    let seg2_abs = resolve_inside_base(std::path::Path::new(&vol_mount), &segs[1].1).unwrap();
    {
        let mut f = OpenOptions::new().append(true).open(&seg2_abs).unwrap();
        // Partial broken moof box header claiming 9999 bytes
        f.write_all(&[0x00, 0x00, 0x27, 0x0F, b'm', b'o', b'o', b'f', 0xFF, 0xEE])
            .unwrap();
    }

    // Run Startup Crash Recovery
    let rec = run_startup_crash_recovery(&pool, &writer, &bus).unwrap();
    assert_eq!(rec.scanned, 1);
    assert_eq!(rec.recovered, 1);

    let seg2_status: String = pool
        .read(|conn| {
            conn.query_row(
                "SELECT status FROM recording_segments WHERE id = ?1",
                params![segs[1].0],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(seg2_status, "recovered");

    let seg2_bytes = std::fs::read(&seg2_abs).unwrap();
    let (frag_count, valid_end) = count_complete_fragments(&seg2_bytes).unwrap();
    assert!(
        frag_count >= 2,
        "Segment 2 must preserve both pre-crash fragments"
    );
    assert_eq!(valid_end, seg2_bytes.len());
    let seg2_seek =
        inspect_fmp4_seek_metadata(&seg2_bytes).expect("Recovered Segment 2 seek metadata");
    assert!(seg2_seek.mehd_fragment_duration > 0);
    assert_eq!(
        u64::from(seg2_seek.mvhd_duration),
        seg2_seek.mehd_fragment_duration
    );
    assert!(seg2_seek.mfra_box_size > 0);
    assert_eq!(seg2_seek.mfro_parent_size, seg2_seek.mfra_box_size);
    assert_eq!(seg2_seek.tfra_video_entries.len(), frag_count);
    assert_eq!(
        seg2_seek.tfra_video_entries[0].0, 0,
        "recovered tfdt must start at 0"
    );
    assert!(seg2_seek.tfra_video_entries[1].0 > 0);
    for &(_t, off) in &seg2_seek.tfra_video_entries {
        let idx = off as usize;
        assert_eq!(&seg2_bytes[idx + 4..idx + 8], b"moof");
    }
    assert!(recover_single_fmp4_file(&seg2_abs).unwrap().has_valid_init);

    // Test OS Disk Safety Floor: Pin segment 1, leave segment 2 unpinned, set min_free_percent = 99.9
    let pinned_seg_id = segs[0].0;
    writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE recording_segments SET is_pinned = 1 WHERE id = ?1",
                params![pinned_seg_id],
            )?;
            conn.execute(
                "UPDATE storage_volumes SET min_free_percent = 99.9 WHERE id = ?1",
                params![vol_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let prune_res =
        enforce_volume_safety_and_prune(&pool, &writer, &bus, vol_id, &boot.db_uuid).unwrap();
    assert_eq!(prune_res.deleted_segments, 1);
    assert!(prune_res.paused_for_safety_floor);

    let remaining_ids: Vec<i64> = pool
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT id FROM recording_segments")?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(
        remaining_ids,
        vec![pinned_seg_id],
        "Pinned segment must never be pruned"
    );

    writer.shutdown().await;
}

#[tokio::test]
async fn micro_fmp4_pads_g711_silence_to_prevent_av_drift_on_packet_loss() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let bus = EventBus::new(16);

    let (vol_id, vol_uuid, vol_mount): (i64, String, String) = pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes WHERE is_default = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();

    let cam_uuid = "cam-av-sync-16k";
    let cam_id = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE storage_volumes SET min_free_percent = 0.0, reserved_free_bytes = 0 WHERE id = ?1",
                params![vol_id],
            )?;
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                 VALUES(?1, 'Drift Guard Cam', '192.168.1.55', 'rtsp://192.168.1.55/1', ?2, 1000)",
                params![cam_uuid, vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let mut fmp4 = MicroFmp4Writer::new(
        pool.clone(),
        writer.clone(),
        bus,
        boot.db_uuid,
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: cam_uuid.to_string(),
            stream_type: "main".into(),
            record_mode: "always".into(),
            record_schedule_json: "{}".into(),
            rotate_secs: 60,
            rotate_offset_sec: 0,
        },
        WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: vol_uuid,
            mount_path: vol_mount.clone().into(),
            min_free_percent: 0.0,
            reserved_free_bytes: 0,
        },
    );

    let codec = Arc::new(StreamCodecInfo {
        video_codec: VideoCodecType::H265,
        width: 1920,
        height: 1080,
        fps: 15,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"h265-pcma-16k-drift".to_vec(),
        audio_codec: Some(AudioCodecType::Pcma),
        audio_sample_rate: 16_000,
        audio_channels: 1,
        audio_sample_entry: None,
    });

    // Simulate 4 GOPs of 2.0s video (30 frames @ 6000 ticks/frame = 180_000 ticks)
    // while camera only delivers 50 audio packets of 512 samples = 25_600 samples = 1.6s audio/GOP (-400ms/GOP!)
    let t0 = 1_795_800_000_000i64;
    for gop in 0..4i64 {
        let g_ms = t0 + gop * 2_000;
        let g_pts = gop * 180_000;
        for f in 0..30i64 {
            fmp4.write_packet(&MediaPacket {
                track: PacketTrack::Video,
                data: Bytes::from(vec![0xAA; 512]),
                pts_90k: g_pts + f * 6_000,
                dts_90k: g_pts + f * 6_000,
                duration_90k: 6_000,
                wall_clock_ms: g_ms + (f * 2_000) / 30,
                is_keyframe: f == 0,
                codec_info: if f == 0 { Some(codec.clone()) } else { None },
                session_epoch: 1,
                rtp_loss: 0,
            })
            .unwrap();
        }
        for a in 0..50i64 {
            fmp4.write_packet(&MediaPacket {
                track: PacketTrack::Audio,
                data: Bytes::from(vec![0x55; 512]),
                pts_90k: g_pts + a * 2_880,
                dts_90k: g_pts + a * 2_880,
                duration_90k: 512,
                wall_clock_ms: g_ms + a * 32,
                is_keyframe: true,
                codec_info: Some(codec.clone()),
                session_epoch: 1,
                rtp_loss: if a == 10 { 3 } else { 0 },
            })
            .unwrap();
        }
    }
    fmp4.flush_and_close().unwrap();

    let rel_path: String = pool
        .read(|conn| {
            conn.query_row(
                "SELECT relative_path FROM recording_segments ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    let abs = resolve_inside_base(std::path::Path::new(&vol_mount), &rel_path).unwrap();
    let mp4 = std::fs::read(&abs).unwrap();
    let seek = inspect_fmp4_seek_metadata(&mp4).expect("seek metadata");
    assert_eq!(seek.tfra_video_entries.len(), 4);
    assert_eq!(seek.tfra_audio_entries.len(), 4);

    for (v, a) in seek
        .tfra_video_entries
        .iter()
        .zip(seek.tfra_audio_entries.iter())
    {
        let v_sec = v.0 as f64 / 90_000.0;
        let a_sec = a.0 as f64 / 16_000.0;
        let drift_ms = (v_sec - a_sec).abs() * 1000.0;
        assert!(
            drift_ms <= 50.0,
            "A/V drift exceeded 50ms: v={v_sec:.3}s a={a_sec:.3}s drift={drift_ms:.1}ms"
        );
    }
    writer.shutdown().await;
}

/// Sums total `trun` sample durations for video (track 1, 90 kHz) and audio (track 2) across all `moof` boxes.
fn sum_moof_track_durations(mp4: &[u8]) -> (u64, u64, usize, usize) {
    let mut pos = 0usize;
    let mut v_ticks = 0u64;
    let mut a_ticks = 0u64;
    let mut v_moofs = 0usize;
    let mut a_moofs = 0usize;
    while pos + 8 <= mp4.len() {
        let sz = u32::from_be_bytes(mp4[pos..pos + 4].try_into().unwrap()) as usize;
        if sz < 8 || pos + sz > mp4.len() {
            break;
        }
        if &mp4[pos + 4..pos + 8] == b"moof" {
            let m = &mp4[pos + 8..pos + sz];
            let mut mp = 0usize;
            while mp + 8 <= m.len() {
                let csz = u32::from_be_bytes(m[mp..mp + 4].try_into().unwrap()) as usize;
                if csz < 8 || mp + csz > m.len() {
                    break;
                }
                if &m[mp + 4..mp + 8] == b"traf" {
                    let t = &m[mp + 8..mp + csz];
                    let mut tp = 0usize;
                    let mut tid = 0u32;
                    let mut tdur = 0u64;
                    while tp + 8 <= t.len() {
                        let tsz = u32::from_be_bytes(t[tp..tp + 4].try_into().unwrap()) as usize;
                        if tsz < 8 || tp + tsz > t.len() {
                            break;
                        }
                        let tb = &t[tp + 8..tp + tsz];
                        if &t[tp + 4..tp + 8] == b"tfhd" && tb.len() >= 8 {
                            tid = u32::from_be_bytes(tb[4..8].try_into().unwrap());
                        } else if &t[tp + 4..tp + 8] == b"trun" && tb.len() >= 8 {
                            let flags =
                                u32::from_be_bytes(tb[0..4].try_into().unwrap()) & 0x00FF_FFFF;
                            let cnt = u32::from_be_bytes(tb[4..8].try_into().unwrap()) as usize;
                            let mut off = 8
                                + if flags & 0x1 != 0 { 4 } else { 0 }
                                + if flags & 0x4 != 0 { 4 } else { 0 };
                            let step = if flags & 0x100 != 0 { 4 } else { 0 }
                                + if flags & 0x200 != 0 { 4 } else { 0 }
                                + if flags & 0x400 != 0 { 4 } else { 0 }
                                + if flags & 0x800 != 0 { 4 } else { 0 };
                            for _ in 0..cnt {
                                if off + 4 <= tb.len() && (flags & 0x100 != 0) {
                                    tdur += u64::from(u32::from_be_bytes(
                                        tb[off..off + 4].try_into().unwrap(),
                                    ));
                                }
                                off += step;
                            }
                        }
                        tp += tsz;
                    }
                    if tid == 1 {
                        v_ticks += tdur;
                        v_moofs += 1;
                    } else if tid == 2 {
                        a_ticks += tdur;
                        a_moofs += 1;
                    }
                }
                mp += csz;
            }
        }
        pos += sz;
    }
    (v_ticks, a_ticks, v_moofs, a_moofs)
}

#[tokio::test]
async fn micro_fmp4_splits_on_live_seg_186_audio_dropout_and_handles_29s_gop() {
    let dir = TempDir::new().unwrap();
    let pool = Arc::new(SqlitePool::open(dir.path()).unwrap());
    let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
    let boot = bootstrap_system(&pool, &writer, dir.path(), 8080)
        .await
        .unwrap();
    let bus = EventBus::new(64);

    let (vol_id, vol_uuid, vol_mount): (i64, String, String) = pool
        .read(|conn| {
            conn.query_row(
                "SELECT id, uuid, mount_path FROM storage_volumes WHERE is_default = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(Into::into)
        })
        .unwrap();
    let cam_id = writer
        .exec_immediate(move |conn| {
            conn.execute(
                "UPDATE storage_volumes SET min_free_percent = 0.0, reserved_free_bytes = 0 WHERE id = ?1",
                params![vol_id],
            )?;
            conn.execute(
                "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                 VALUES('cam-live-seg-186', 'UDP Cam 186', '192.168.1.86', 'rtsp://192.168.1.86/1', ?1, 1000)",
                params![vol_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();

    let mut fmp4 = MicroFmp4Writer::new(
        pool.clone(),
        writer.clone(),
        bus.clone(),
        boot.db_uuid.clone(),
        WriterCameraConfig {
            camera_id: cam_id,
            camera_uuid: "cam-live-seg-186".to_string(),
            stream_type: "main".to_string(),
            record_mode: "always".to_string(),
            record_schedule_json: "{}".to_string(),
            rotate_secs: 300,
            rotate_offset_sec: 0,
        },
        WriterVolumeConfig {
            volume_id: vol_id,
            volume_uuid: vol_uuid,
            mount_path: vol_mount.clone().into(),
            min_free_percent: 0.0,
            reserved_free_bytes: 0,
        },
    );

    let codec = Arc::new(StreamCodecInfo {
        video_codec: VideoCodecType::H265,
        width: 1920,
        height: 2160,
        fps: 10,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"h265-pcma-16k-seg186".to_vec(),
        audio_codec: Some(AudioCodecType::Pcma),
        audio_sample_rate: 16_000,
        audio_channels: 1,
        audio_sample_entry: None,
    });

    // Variant A: Exact LIVE_SEG 186 pattern on single-ADC camera:
    // - 3 GOPs (~6.5s each = 19.5s) with sparse PCMA 16kHz audio
    // - 5 GOPs (~6.0s each = 30.0s) with ZERO audio packets (stolen by sub stream)
    // - 2 GOPs (~6.5s each = 13.0s) after audio recovers
    let mut cur_ms = 1_796_010_000_000i64;
    let mut cur_pts = 0i64;
    let gop_plan = [
        (65u32, true),
        (65, true),
        (65, true),
        (60, false),
        (60, false),
        (60, false),
        (60, false),
        (60, false),
        (65, true),
        (65, true),
    ];
    for (frames, has_audio) in gop_plan {
        for f in 0..i64::from(frames) {
            fmp4.write_packet(&MediaPacket {
                track: PacketTrack::Video,
                data: Bytes::from(vec![0xBB; 256]),
                pts_90k: cur_pts + f * 9_000,
                dts_90k: cur_pts + f * 9_000,
                duration_90k: 9_000,
                wall_clock_ms: cur_ms + f * 100,
                is_keyframe: f == 0,
                codec_info: if f == 0 { Some(codec.clone()) } else { None },
                session_epoch: 1,
                rtp_loss: 0,
            })
            .unwrap();
        }
        if has_audio {
            // ~15% sparse audio (512 samples = 32ms per packet, ~175 pkts for 6.5s GOP)
            let pkts = ((i64::from(frames) * 100) / 37).max(1);
            for a in 0..pkts {
                fmp4.write_packet(&MediaPacket {
                    track: PacketTrack::Audio,
                    data: Bytes::from(vec![0x55; 512]),
                    pts_90k: cur_pts + a * 3_330,
                    dts_90k: cur_pts + a * 3_330,
                    duration_90k: 512,
                    wall_clock_ms: cur_ms + a * 37,
                    is_keyframe: true,
                    codec_info: Some(codec.clone()),
                    session_epoch: 1,
                    rtp_loss: 0,
                })
                .unwrap();
            }
        }
        cur_pts += i64::from(frames) * 9_000;
        cur_ms += i64::from(frames) * 100;
    }
    fmp4.flush_and_close().unwrap();

    // Variant B: Single 29.0s mega-GOP where audio dies at 8.0s (21.0s mid-GOP silent tail > 5s),
    // followed by a 15.0s silent GOP -> MUST complete 29.0s GOP with 0 drift and split to video-only!
    let mega_start = cur_ms + 2_000;
    let mut mega_pts = 0i64;
    for f in 0..290i64 {
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from(vec![0xCC; 256]),
            pts_90k: mega_pts + f * 9_000,
            dts_90k: mega_pts + f * 9_000,
            duration_90k: 9_000,
            wall_clock_ms: mega_start + f * 100,
            is_keyframe: f == 0,
            codec_info: if f == 0 { Some(codec.clone()) } else { None },
            session_epoch: 2,
            rtp_loss: 0,
        })
        .unwrap();
        // Audio only during first 8.0s (250 packets * 32ms = 8.0s)
        if f < 80 {
            for k in 0..3i64 {
                let a_ms = mega_start + f * 100 + k * 32;
                let a_pts = mega_pts + (f * 100 + k * 32) * 90;
                fmp4.write_packet(&MediaPacket {
                    track: PacketTrack::Audio,
                    data: Bytes::from(vec![0x55; 512]),
                    pts_90k: a_pts,
                    dts_90k: a_pts,
                    duration_90k: 512,
                    wall_clock_ms: a_ms,
                    is_keyframe: true,
                    codec_info: Some(codec.clone()),
                    session_epoch: 2,
                    rtp_loss: 0,
                })
                .unwrap();
            }
        }
    }
    mega_pts += 290 * 9_000;
    let seg5_start = mega_start + 29_000;
    for f in 0..150i64 {
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from(vec![0xDD; 256]),
            pts_90k: mega_pts + f * 9_000,
            dts_90k: mega_pts + f * 9_000,
            duration_90k: 9_000,
            wall_clock_ms: seg5_start + f * 100,
            is_keyframe: f == 0,
            codec_info: if f == 0 { Some(codec.clone()) } else { None },
            session_epoch: 2,
            rtp_loss: 0,
        })
        .unwrap();
    }
    fmp4.flush_and_close().unwrap();

    // Variant C: Real-hardware video RTP freeze (`seg 180`: video stops at 8.0s while PCMA audio
    // continues to 10.0s within wall-clock span) -> last video frame holds so drift_ms <= 20ms and
    // zero real audio samples are discarded.
    let vfreeze_start = seg5_start + 20_000;
    for f in 0..80i64 {
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from(vec![0xEE; 256]),
            pts_90k: f * 9_000,
            dts_90k: f * 9_000,
            duration_90k: 9_000,
            wall_clock_ms: vfreeze_start + f * 100,
            is_keyframe: f == 0,
            codec_info: if f == 0 { Some(codec.clone()) } else { None },
            session_epoch: 3,
            rtp_loss: 0,
        })
        .unwrap();
    }
    for a in 0..312i64 {
        let a_ms = vfreeze_start + a * 32;
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Audio,
            data: Bytes::from(vec![0x55; 512]),
            pts_90k: a * 2_880,
            dts_90k: a * 2_880,
            duration_90k: 512,
            wall_clock_ms: a_ms,
            is_keyframe: true,
            codec_info: Some(codec.clone()),
            session_epoch: 3,
            rtp_loss: 0,
        })
        .unwrap();
    }
    fmp4.flush_and_close().unwrap();

    writer.exec_immediate(|_| Ok(())).await.unwrap();
    let rows: Vec<(i64, Option<String>, String, String)> = pool
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, audio_codec, status, relative_path FROM recording_segments ORDER BY id ASC",
            )?;
            let out = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
        .unwrap();

    assert_eq!(
        rows.len(),
        6,
        "Expected 3 segments for Variant A + 2 for Variant B + 1 for Variant C: {rows:?}"
    );
    let expected_audio = [
        Some("pcma"),
        None,
        Some("pcma"),
        Some("pcma"),
        None,
        Some("pcma"),
    ];
    for (idx, ((sid, ac, status, rel), exp_ac)) in
        rows.iter().zip(expected_audio.iter()).enumerate()
    {
        assert_eq!(status, "completed");
        assert_eq!(
            ac.as_deref(),
            *exp_ac,
            "segment #{idx} (id={sid}) audio_codec mismatch"
        );
        let abs = resolve_inside_base(std::path::Path::new(&vol_mount), rel).unwrap();
        let mp4 = std::fs::read(&abs).unwrap();
        let (v_ticks, a_ticks, v_moofs, a_moofs) = sum_moof_track_durations(&mp4);
        assert!(v_moofs > 0);
        if exp_ac.is_some() {
            assert_eq!(
                v_moofs, a_moofs,
                "audio segment #{idx} must NEVER have missing traf(2) boxes"
            );
            let v_sec = v_ticks as f64 / 90_000.0;
            let a_sec = a_ticks as f64 / 16_000.0;
            let drift_ms = (v_sec - a_sec).abs() * 1000.0;
            assert!(
                drift_ms <= 25.0,
                "segment #{idx} A/V drift exceeded 25ms: v={v_sec:.3}s a={a_sec:.3}s drift={drift_ms:.2}ms"
            );
        } else {
            assert_eq!(
                a_moofs, 0,
                "video-only segment #{idx} must not emit traf(2)"
            );
            assert!(
                !mp4.windows(4).any(|w| w == b"soun"),
                "video-only segment #{idx} must not declare soun track in moov"
            );
        }
    }

    writer.shutdown().await;
}
