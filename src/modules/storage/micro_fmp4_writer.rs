use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::params;

use crate::db::db_batch_writer::DbBatchWriter;
use crate::db::sqlite_pool::SqlitePool;
use crate::events::event_bus::EventBus;
use crate::events::system_event::SystemEvent;
use crate::modules::cameras::record_schedule_evaluator::should_record_at;
use crate::modules::ingest::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo,
};
use crate::modules::storage::fifo_pruner::enforce_volume_safety_and_prune_segments;
use crate::modules::storage::recording_io_worker::RecordingIoShared;
use crate::modules::storage::storage_pool::{check_volume_health, probe_mount_dev_id};
use crate::utils::api_response::AppError;
use crate::utils::path_validator::resolve_inside_base;
use crate::utils::time_formatter::{format_segment_date_time, unix_now_ms};

const VIDEO_TIMESCALE: u32 = 90_000;
const GOP_FLUSH_MIN_MS: i64 = 1_500;
const VOLUME_HEALTH_CACHE_TTL_MS: i64 = 10_000;
pub(super) const GOP_INDEX_ENTRY_LEN: usize = 16;
const AUDIO_DISCONTINUITY_THRESHOLD_MS: u64 = 5_000;
const MAX_VALID_GOP_VIDEO_MS: u64 = 120_000;
const INTRA_GOP_LOSS_MIN_TICKS_90K: i64 = 3_600;
const INTRA_GOP_LOSS_MAX_TICKS_90K: i64 = 180_000;

static PCMA_SILENCE_1024: [u8; 1024] = [0xD5; 1024];
static PCMU_SILENCE_1024: [u8; 1024] = [0xFF; 1024];

fn append_static_g711_silence(
    out: &mut Vec<PendingSample>,
    kind: &AudioCodecType,
    missing_samples: u64,
    channels: usize,
) -> u64 {
    let ch = channels.max(1);
    let max_samples_per_chunk = (1024 / ch).max(1) as u64;
    let table: &'static [u8; 1024] = match kind {
        AudioCodecType::Pcma => &PCMA_SILENCE_1024,
        _ => &PCMU_SILENCE_1024,
    };
    let mut rem = missing_samples;
    let mut added = 0u64;
    while rem > 0 {
        let chunk_samples = rem.min(max_samples_per_chunk);
        let byte_len = (chunk_samples as usize) * ch;
        out.push(PendingSample {
            data: bytes::Bytes::from_static(&table[..byte_len]),
            duration_ticks: chunk_samples as u32,
            is_keyframe: true,
        });
        added = added.saturating_add(chunk_samples);
        rem -= chunk_samples;
    }
    added
}

pub use super::fmp4_box_builder::{
    build_fmp4_fragment, build_fmp4_init_segment, build_fmp4_init_segment_with_offsets,
    build_fmp4_init_segment_with_options, build_gop_index_entry_count, build_mfra_box,
    count_complete_fragments, find_moov_duration_offsets, inspect_fmp4_seek_metadata,
    patch_moov_durations_in_file,
};
pub use super::writer_config::{
    Fmp4Sample, Fmp4SeekMetadata, InitSegmentLayout, WriterCameraConfig, WriterVolumeConfig,
};

type PendingSample = Fmp4Sample;

struct ActiveSegment {
    segment_id: i64,
    relative_path: String,
    abs_path: PathBuf,
    file: BufWriter<File>,
    codec: StreamCodecInfo,
    start_time_ms: i64,
    last_packet_ms: i64,
    rotate_deadline_ms: i64,
    next_seq: u32,
    bytes_written: u64,
    mvhd_duration_offset: u64,
    mehd_duration_offset: u64,
    video_decode_time_90k: u64,
    audio_decode_time: u64,
    gop_index_blob: Vec<u8>,
    video_tfra_entries: Vec<(u64, u64)>,
    audio_tfra_entries: Vec<(u64, u64)>,
}

pub struct MicroFmp4Writer {
    pool: Arc<SqlitePool>,
    writer: DbBatchWriter,
    event_bus: EventBus,
    db_uuid: String,
    camera: WriterCameraConfig,
    volume: WriterVolumeConfig,
    active: Option<ActiveSegment>,
    gop_video: Vec<PendingSample>,
    gop_audio: Vec<PendingSample>,
    gop_start_ms: Option<i64>,
    gop_end_ms: Option<i64>,
    last_video_pts_90k: Option<i64>,
    last_video_wall_ms: Option<i64>,
    last_audio_pts: Option<i64>,
    last_audio_wall_ms: Option<i64>,
    last_audio_dur_samples: u32,
    pending_audio_discontinuity: bool,
    active_codec: Option<Arc<StreamCodecInfo>>,
    safety_paused: bool,
    event_trigger_until_ms: i64,
    last_disk_write_ms: i64,
    last_volume_check_ms: i64,
    last_mount_dev: Option<u64>,
    cached_volume_healthy: bool,
    #[cfg(test)]
    injected_io_errno: Option<i32>,
    shared_io: Option<Arc<RecordingIoShared>>,
}

impl MicroFmp4Writer {
    pub fn new(
        pool: Arc<SqlitePool>,
        writer: DbBatchWriter,
        event_bus: EventBus,
        db_uuid: String,
        camera: WriterCameraConfig,
        volume: WriterVolumeConfig,
    ) -> Self {
        Self {
            pool,
            writer,
            event_bus,
            db_uuid,
            camera,
            volume,
            active: None,
            gop_video: Vec::new(),
            gop_audio: Vec::new(),
            gop_start_ms: None,
            gop_end_ms: None,
            last_video_pts_90k: None,
            last_video_wall_ms: None,
            last_audio_pts: None,
            last_audio_wall_ms: None,
            last_audio_dur_samples: 0,
            pending_audio_discontinuity: false,
            active_codec: None,
            safety_paused: false,
            event_trigger_until_ms: 0,
            last_disk_write_ms: 0,
            last_volume_check_ms: 0,
            last_mount_dev: None,
            cached_volume_healthy: false,
            #[cfg(test)]
            injected_io_errno: None,
            shared_io: None,
        }
    }

    pub fn attach_shared(&mut self, shared: Arc<RecordingIoShared>) {
        if self.last_disk_write_ms > 0 {
            shared
                .last_disk_write_ms
                .store(self.last_disk_write_ms, portable_atomic::Ordering::Relaxed);
        }
        self.shared_io = Some(shared);
    }

    pub fn last_disk_write_ms(&self) -> i64 {
        self.last_disk_write_ms
    }

    fn mark_disk_write(&mut self) {
        let now = unix_now_ms();
        self.last_disk_write_ms = now;
        if let Some(ref shared) = self.shared_io {
            shared
                .last_disk_write_ms
                .store(now, portable_atomic::Ordering::Relaxed);
        }
    }

    pub fn update_configs(&mut self, camera: WriterCameraConfig, volume: WriterVolumeConfig) {
        self.camera = camera;
        self.volume = volume;
        self.safety_paused = false;
        self.last_volume_check_ms = 0;
        self.last_mount_dev = None;
        self.cached_volume_healthy = false;
    }

    pub fn set_event_trigger_until(&mut self, until_ms: i64) {
        if until_ms > self.event_trigger_until_ms {
            self.event_trigger_until_ms = until_ms;
        }
    }

    pub fn has_active_segment(&self) -> bool {
        self.active.is_some()
    }

    pub fn active_segment_id(&self) -> Option<i64> {
        self.active.as_ref().map(|s| s.segment_id)
    }

    pub fn is_safety_paused(&self) -> bool {
        self.safety_paused
    }

    pub fn camera_id(&self) -> i64 {
        self.camera.camera_id
    }

    pub fn record_mode(&self) -> &str {
        &self.camera.record_mode
    }

    pub fn discard_incomplete_gop(&mut self) {
        self.clear_pending_gop();
    }

    pub fn write_prerecord_packets(
        &mut self,
        packets: &[Arc<MediaPacket>],
        until_ms: i64,
    ) -> Result<(), AppError> {
        self.set_event_trigger_until(until_ms);
        for pkt in packets {
            self.write_packet(pkt)?;
        }
        Ok(())
    }

    pub fn write_packet(&mut self, pkt: &MediaPacket) -> Result<(), AppError> {
        let now_secs = pkt.wall_clock_ms / 1_000;
        let event_active = self.camera.record_mode == "events_only"
            && pkt.wall_clock_ms <= self.event_trigger_until_ms;
        if !event_active
            && !should_record_at(
                &self.camera.record_mode,
                &self.camera.record_schedule_json,
                now_secs,
            )
        {
            if self.active.is_some() {
                self.flush_gop_if_non_empty()?;
                self.finalize_active()?;
            }
            self.clear_pending_gop();
            return Ok(());
        }

        if let Some(ref incoming_codec) = pkt.codec_info {
            let codec_changed = self
                .active_codec
                .as_ref()
                .map(|cur| {
                    !Arc::ptr_eq(cur, incoming_codec)
                        && cur.param_fingerprint != incoming_codec.param_fingerprint
                })
                .unwrap_or(false);

            if codec_changed {
                if self.active.is_some() {
                    self.flush_gop_if_non_empty()?;
                    self.finalize_active()?;
                }
                self.clear_pending_gop();
                self.active_codec = Some(incoming_codec.clone());
            } else if self.active_codec.is_none() {
                self.active_codec = Some(incoming_codec.clone());
            }
        }

        if pkt.track == PacketTrack::Video && pkt.is_keyframe {
            let gop_span_ms = self
                .gop_start_ms
                .map(|s| pkt.wall_clock_ms.saturating_sub(s))
                .unwrap_or(0);
            let should_rotate = self
                .active
                .as_ref()
                .map(|seg| pkt.wall_clock_ms >= seg.rotate_deadline_ms)
                .unwrap_or(false);

            if !self.gop_video.is_empty() && (should_rotate || gop_span_ms >= GOP_FLUSH_MIN_MS) {
                self.check_and_update_safety_floor()?;
                if !self.safety_paused {
                    self.flush_gop_if_non_empty()?;
                }
            }
            if should_rotate && self.active.is_some() {
                self.finalize_active()?;
            }
            if self.active.is_none() && !self.safety_paused {
                self.check_and_update_safety_floor()?;
            }
        }

        if self.active_codec.is_none() {
            return Ok(());
        }
        if self.safety_paused {
            if pkt.track == PacketTrack::Video
                && pkt.is_keyframe
                && unix_now_ms().saturating_sub(self.last_volume_check_ms)
                    >= VOLUME_HEALTH_CACHE_TTL_MS
            {
                self.check_and_update_safety_floor()?;
            }
            if self.safety_paused {
                self.clear_pending_gop();
                return Ok(());
            }
        }
        if self.gop_video.is_empty() && !(pkt.track == PacketTrack::Video && pkt.is_keyframe) {
            return Ok(());
        }

        if self.gop_start_ms.is_none() {
            self.gop_start_ms = Some(pkt.wall_clock_ms);
        }
        self.gop_end_ms = Some(
            self.gop_end_ms
                .map_or(pkt.wall_clock_ms, |prev| prev.max(pkt.wall_clock_ms)),
        );

        match pkt.track {
            PacketTrack::Video => {
                let default_ticks = self
                    .active_codec
                    .as_ref()
                    .map(|c| (VIDEO_TIMESCALE / c.fps.max(1)).max(1))
                    .unwrap_or(3600);
                let dur = if pkt.duration_90k > 0 {
                    pkt.duration_90k
                } else if let Some(prev) = self.last_video_pts_90k {
                    let delta = pkt.pts_90k.saturating_sub(prev);
                    if delta > 0 && delta < i64::from(VIDEO_TIMESCALE * 5) {
                        delta as u32
                    } else if delta >= i64::from(VIDEO_TIMESCALE * 5)
                        && delta <= i64::from(VIDEO_TIMESCALE * 30)
                        && self.last_video_wall_ms.is_some_and(|prev_wall| {
                            let delta_ms = (delta * 1_000) / i64::from(VIDEO_TIMESCALE);
                            let wall_delta_ms = pkt.wall_clock_ms.saturating_sub(prev_wall).max(0);
                            (delta_ms - wall_delta_ms).abs() <= 3_000
                        })
                    {
                        tracing::warn!(
                            "Camera #{}: phát hiện khoảng trễ/mất gói video RTP {}ms — giữ nguyên nhịp PTS thực và đánh dấu tách phân đoạn",
                            self.camera.camera_id,
                            (delta * 1_000) / i64::from(VIDEO_TIMESCALE)
                        );
                        self.pending_audio_discontinuity = true;
                        let delta_u32 = delta as u32;
                        if let Some(prev_sample) = self.gop_video.last_mut() {
                            prev_sample.duration_ticks = prev_sample
                                .duration_ticks
                                .saturating_add(delta_u32.saturating_sub(default_ticks));
                            default_ticks
                        } else {
                            delta_u32
                        }
                    } else {
                        default_ticks
                    }
                } else {
                    default_ticks
                };
                self.last_video_pts_90k = Some(pkt.pts_90k);
                self.last_video_wall_ms = Some(pkt.wall_clock_ms);
                self.gop_video.push(PendingSample {
                    data: pkt.data.clone(),
                    duration_ticks: dur.max(1),
                    is_keyframe: pkt.is_keyframe,
                });
            }
            PacketTrack::Audio => {
                if let Some(ref audio_kind) = self
                    .active_codec
                    .as_ref()
                    .and_then(|c| c.audio_codec.clone())
                {
                    let (rate, channels) = self
                        .active_codec
                        .as_ref()
                        .map(|c| {
                            (
                                c.audio_sample_rate.max(8_000),
                                usize::from(c.audio_channels.max(1)),
                            )
                        })
                        .unwrap_or((8_000, 1));
                    let default_audio_ticks = (rate / 50).max(160);
                    let dur = if pkt.duration_90k > 0 {
                        pkt.duration_90k
                    } else if let Some(prev) = self.last_audio_pts {
                        let d90 = pkt.pts_90k.saturating_sub(prev);
                        if d90 > 0 && d90 < i64::from(VIDEO_TIMESCALE * 2) {
                            let samples = ((i128::from(d90) * i128::from(rate))
                                / i128::from(VIDEO_TIMESCALE))
                                as i64;
                            samples.clamp(1, i64::from(rate * 2)) as u32
                        } else {
                            default_audio_ticks
                        }
                    } else {
                        default_audio_ticks
                    };

                    if let (Some(prev_pts), Some(prev_wall)) =
                        (self.last_audio_pts, self.last_audio_wall_ms)
                    {
                        let d90 = pkt.pts_90k.saturating_sub(prev_pts);
                        let wall_delta_ms = pkt.wall_clock_ms.saturating_sub(prev_wall).max(0);
                        let prev_dur_90k = ((i128::from(self.last_audio_dur_samples)
                            * i128::from(VIDEO_TIMESCALE))
                            / i128::from(rate)) as i64;
                        let discont_ticks = i64::from(VIDEO_TIMESCALE)
                            * (AUDIO_DISCONTINUITY_THRESHOLD_MS as i64 / 1_000);
                        if d90 < -i64::from(VIDEO_TIMESCALE)
                            || d90 > discont_ticks
                            || wall_delta_ms > AUDIO_DISCONTINUITY_THRESHOLD_MS as i64
                        {
                            tracing::warn!(
                                "Camera #{}: phát hiện gián đoạn timestamp audio (d90={}, wall_delta_ms={}, rtp_loss={}) — đánh dấu tách phân đoạn",
                                self.camera.camera_id,
                                d90,
                                wall_delta_ms,
                                pkt.rtp_loss
                            );
                            self.pending_audio_discontinuity = true;
                        } else if matches!(audio_kind, AudioCodecType::Pcma | AudioCodecType::Pcmu)
                            && !self.gop_audio.is_empty()
                        {
                            let gap_90k = d90.saturating_sub(prev_dur_90k);
                            if (pkt.rtp_loss > 0 || gap_90k >= INTRA_GOP_LOSS_MIN_TICKS_90K)
                                && (INTRA_GOP_LOSS_MIN_TICKS_90K..=INTRA_GOP_LOSS_MAX_TICKS_90K)
                                    .contains(&gap_90k)
                                && wall_delta_ms <= 2_500
                            {
                                let gap_ms =
                                    ((gap_90k as u64) * 1_000) / u64::from(VIDEO_TIMESCALE);
                                let max_wall_gap_ms = (wall_delta_ms as u64).saturating_add(300);
                                let current_gop_audio_ms: u64 = self
                                    .gop_audio
                                    .iter()
                                    .map(|s| {
                                        (u64::from(s.duration_ticks) * 1_000) / u64::from(rate)
                                    })
                                    .sum();
                                let current_gop_wall_ms = self
                                    .gop_start_ms
                                    .map(|s| pkt.wall_clock_ms.saturating_sub(s).max(0) as u64)
                                    .unwrap_or(0);
                                let plausible_gap_ms = if pkt.rtp_loss > 0 {
                                    gap_ms.min(max_wall_gap_ms)
                                } else if gap_ms <= max_wall_gap_ms {
                                    gap_ms
                                } else {
                                    0
                                };
                                let headroom_ms = current_gop_wall_ms
                                    .saturating_add(300)
                                    .saturating_sub(current_gop_audio_ms);
                                let bounded_gap_ms = plausible_gap_ms.min(headroom_ms);
                                let missing_samples = (bounded_gap_ms * u64::from(rate)) / 1_000;
                                if missing_samples >= u64::from(rate / 25) {
                                    append_static_g711_silence(
                                        &mut self.gop_audio,
                                        audio_kind,
                                        missing_samples,
                                        channels,
                                    );
                                }
                            }
                        }
                    }

                    self.last_audio_pts = Some(pkt.pts_90k);
                    self.last_audio_wall_ms = Some(pkt.wall_clock_ms);
                    self.last_audio_dur_samples = dur.max(1);
                    self.gop_audio.push(PendingSample {
                        data: pkt.data.clone(),
                        duration_ticks: dur.max(1),
                        is_keyframe: true,
                    });
                }
            }
        }

        Ok(())
    }

    pub fn flush_and_close(&mut self) -> Result<(), AppError> {
        if !self.gop_video.is_empty() && !self.safety_paused {
            self.flush_gop_if_non_empty()?;
        }
        if self.active.is_some() {
            self.finalize_active()?;
        }
        self.clear_pending_gop();
        Ok(())
    }

    fn clear_pending_gop(&mut self) {
        self.gop_video.clear();
        self.gop_audio.clear();
        self.gop_start_ms = None;
        self.gop_end_ms = None;
        self.pending_audio_discontinuity = false;
        if self.active.is_none() {
            self.last_video_pts_90k = None;
            self.last_video_wall_ms = None;
            self.last_audio_pts = None;
            self.last_audio_wall_ms = None;
            self.last_audio_dur_samples = 0;
        }
    }

    fn is_disk_full_io(err: &std::io::Error) -> bool {
        err.raw_os_error() == Some(libc::ENOSPC)
    }

    fn is_readonly_or_unmounted_io(err: &std::io::Error) -> bool {
        matches!(
            err.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
        ) || matches!(
            err.raw_os_error(),
            Some(libc::EROFS | libc::EIO | libc::ENOENT | libc::EACCES)
        )
    }

    fn handle_disk_write_io_error(
        &mut self,
        segment_id: i64,
        err: std::io::Error,
    ) -> Result<(), AppError> {
        self.cached_volume_healthy = false;
        self.last_mount_dev = None;
        self.active.take();

        if Self::is_disk_full_io(&err) {
            tracing::warn!(
                "Camera #{}: hết dung lượng ổ đĩa (ENOSPC) khi ghi seg={} — tạm dừng ghi và kích hoạt dọn FIFO",
                self.camera.camera_id,
                segment_id
            );
            let _ = enforce_volume_safety_and_prune_segments(
                &self.pool,
                &self.writer,
                &self.event_bus,
                self.volume.volume_id,
                &self.db_uuid,
            );
            self.safety_paused = true;
            return Ok(());
        }
        if Self::is_readonly_or_unmounted_io(&err) {
            tracing::warn!(
                "Camera #{}: phân vùng chỉ đọc hoặc bị ngắt kết nối ({err}) khi ghi seg={} — tạm dừng ghi an toàn",
                self.camera.camera_id,
                segment_id
            );
            self.safety_paused = true;
            let _ = enforce_volume_safety_and_prune_segments(
                &self.pool,
                &self.writer,
                &self.event_bus,
                self.volume.volume_id,
                &self.db_uuid,
            );
            return Ok(());
        }
        Err(AppError::from(err))
    }

    fn check_and_update_safety_floor(&mut self) -> Result<(), AppError> {
        let now_ms = unix_now_ms();
        let cur_dev = probe_mount_dev_id(&self.volume.mount_path);
        if !self.safety_paused
            && self.cached_volume_healthy
            && cur_dev.is_some()
            && cur_dev == self.last_mount_dev
            && now_ms.saturating_sub(self.last_volume_check_ms) < VOLUME_HEALTH_CACHE_TTL_MS
        {
            return Ok(());
        }

        let health = check_volume_health(
            &self.volume.mount_path,
            &self.volume.volume_uuid,
            &self.db_uuid,
            self.volume.min_free_percent,
            self.volume.reserved_free_bytes,
        )?;
        if !health.mount_accessible || !health.meta_valid || health.safety_floor_reached {
            let outcome = enforce_volume_safety_and_prune_segments(
                &self.pool,
                &self.writer,
                &self.event_bus,
                self.volume.volume_id,
                &self.db_uuid,
            )?;
            if outcome.volume_offline || outcome.meta_missing || outcome.paused_for_safety_floor {
                self.safety_paused = true;
                self.cached_volume_healthy = false;
                self.last_mount_dev = None;
                self.last_volume_check_ms = now_ms;
                return Ok(());
            }
        }
        self.safety_paused = false;
        self.cached_volume_healthy = true;
        self.last_mount_dev = cur_dev;
        self.last_volume_check_ms = now_ms;
        Ok(())
    }

    fn ensure_segment_opened(
        &mut self,
        start_ms: i64,
        include_audio: bool,
    ) -> Result<(), AppError> {
        if self.active.is_some() {
            self.safety_paused = false;
            return Ok(());
        }
        let Some(codec_arc) = self.active_codec.clone() else {
            return Ok(());
        };
        let mut codec = codec_arc.as_ref().clone();
        if !include_audio {
            codec.audio_codec = None;
            codec.audio_sample_entry = None;
        }

        self.check_and_update_safety_floor()?;
        if self.safety_paused {
            return Ok(());
        }

        let init_layout = build_fmp4_init_segment_with_offsets(&codec);
        let init_len = init_layout.bytes.len() as u64;
        let (date_dir, time_stem) = format_segment_date_time(start_ms);
        let cam_id = self.camera.camera_id;
        let vol_id = self.volume.volume_id;
        let stream_type = self.camera.stream_type.clone();
        let v_codec = codec.video_codec.as_str().to_string();
        let a_codec = codec.audio_codec.as_ref().map(|a| a.as_str().to_string());
        let width = codec.width as i64;
        let height = codec.height as i64;
        let fps = f64::from(codec.fps);
        let now_ms = unix_now_ms();
        let cam_uuid = self.camera.camera_uuid.clone();
        let placeholder_path = format!("{cam_uuid}/{date_dir}/{time_stem}_pending.mp4");

        let (segment_id, rel_path) = self.writer.exec_blocking(move |conn| {
            conn.execute(
                "INSERT INTO recording_segments(\
                 camera_id, volume_id, stream_type, relative_path, start_time_ms, end_time_ms, \
                 duration_ms, size_bytes, video_codec, audio_codec, width, height, fps, \
                 has_events, max_event_severity, is_pinned, status, gop_index_blob, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?5, 0, 0, ?6, ?7, ?8, ?9, ?10, 0, 0, 0, 'in_progress', x'', ?11)",
                params![
                    cam_id,
                    vol_id,
                    stream_type,
                    placeholder_path,
                    start_ms,
                    v_codec,
                    a_codec,
                    width,
                    height,
                    fps,
                    now_ms
                ],
            )?;
            let id = conn.last_insert_rowid();
            let final_rel = format!("{cam_uuid}/{date_dir}/{time_stem}_{id}.mp4");
            conn.execute(
                "UPDATE recording_segments SET relative_path = ?1, size_bytes = ?2 WHERE id = ?3",
                params![final_rel, init_len as i64, id],
            )?;
            Ok((id, final_rel))
        })?;

        let abs_path = resolve_inside_base(&self.volume.mount_path, &rel_path)?;
        let open_res: std::io::Result<File> = (|| {
            #[cfg(test)]
            if let Some(errno) = self.injected_io_errno.take() {
                return Err(std::io::Error::from_raw_os_error(errno));
            }
            if let Some(parent) = abs_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut raw_file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&abs_path)?;
            raw_file.write_all(&init_layout.bytes)?;
            raw_file.flush()?;
            Ok(raw_file)
        })();
        let raw_file = match open_res {
            Ok(f) => f,
            Err(err) => {
                let _ = fs::remove_file(&abs_path);
                self.writer.enqueue_batch(move |conn| {
                    conn.execute(
                        "DELETE FROM recording_segments WHERE id = ?1",
                        params![segment_id],
                    )?;
                    Ok(())
                });
                return self.handle_disk_write_io_error(segment_id, err);
            }
        };
        self.mark_disk_write();

        let rotate_ms = (self.camera.rotate_secs.max(10)) * 1_000;
        let offset_ms = (self
            .camera
            .rotate_offset_sec
            .rem_euclid(self.camera.rotate_secs.max(10)))
            * 1_000;
        let aligned = ((start_ms - offset_ms) / rotate_ms + 1) * rotate_ms + offset_ms;
        let rotate_deadline_ms = if aligned - start_ms < 5_000 {
            aligned + rotate_ms
        } else {
            aligned
        };

        self.active = Some(ActiveSegment {
            segment_id,
            relative_path: rel_path,
            abs_path,
            file: BufWriter::with_capacity(64 * 1024, raw_file),
            codec,
            start_time_ms: start_ms,
            last_packet_ms: start_ms,
            rotate_deadline_ms,
            next_seq: 1,
            bytes_written: init_len,
            mvhd_duration_offset: init_layout.mvhd_duration_offset,
            mehd_duration_offset: init_layout.mehd_duration_offset,
            video_decode_time_90k: 0,
            audio_decode_time: 0,
            gop_index_blob: Vec::new(),
            video_tfra_entries: Vec::new(),
            audio_tfra_entries: Vec::new(),
        });
        Ok(())
    }

    fn flush_gop_if_non_empty(&mut self) -> Result<(), AppError> {
        if self.gop_video.is_empty() {
            return Ok(());
        }
        let cur_dev = probe_mount_dev_id(&self.volume.mount_path);
        let mount_ok = match (cur_dev, self.last_mount_dev) {
            (Some(d), Some(prev)) if d == prev && self.cached_volume_healthy => true,
            (Some(d), _) => {
                let meta_ok = crate::config::app_config::read_volume_meta(&self.volume.mount_path)
                    .map(|m| m.volume_uuid == self.volume.volume_uuid && m.db_uuid == self.db_uuid)
                    .unwrap_or(false);
                if meta_ok {
                    self.last_mount_dev = Some(d);
                    self.cached_volume_healthy = true;
                    if self.last_volume_check_ms == 0 {
                        self.last_volume_check_ms = unix_now_ms();
                    }
                }
                meta_ok
            }
            (None, _) => false,
        };
        if !mount_ok {
            self.cached_volume_healthy = false;
            self.last_mount_dev = None;
            self.safety_paused = true;
            self.active.take();
            let _ = enforce_volume_safety_and_prune_segments(
                &self.pool,
                &self.writer,
                &self.event_bus,
                self.volume.volume_id,
                &self.db_uuid,
            );
            return Ok(());
        }

        let gop_start = self.gop_start_ms.unwrap_or_else(unix_now_ms);
        let gop_end = self.gop_end_ms.unwrap_or(gop_start).max(gop_start);
        let gop_wall_ms = gop_end.saturating_sub(gop_start) as u64;
        let video_total_ticks: u64 = self
            .gop_video
            .iter()
            .map(|s| u64::from(s.duration_ticks))
            .sum();
        let gop_video_ms = (video_total_ticks * 1_000) / u64::from(VIDEO_TIMESCALE);
        let codec_supports_audio = self
            .active_codec
            .as_ref()
            .and_then(|c| c.audio_codec.as_ref())
            .is_some();
        let gop_has_audio = !self.gop_audio.is_empty();

        if let Some(ref seg) = self.active {
            let active_has_audio = seg.codec.audio_codec.is_some();
            if active_has_audio
                && !gop_has_audio
                && (gop_video_ms >= 1_500 || self.pending_audio_discontinuity)
            {
                tracing::warn!(
                    "Camera #{}: mất hoàn toàn gói RTP audio trong GOP {}ms (wall={}ms) — chốt phân đoạn #{} có audio và tách sang phân đoạn video-only",
                    self.camera.camera_id,
                    gop_video_ms,
                    gop_wall_ms,
                    seg.segment_id
                );
                self.finalize_active()?;
                self.ensure_segment_opened(gop_start, false)?;
            } else if !active_has_audio && gop_has_audio && codec_supports_audio {
                tracing::info!(
                    "Camera #{}: luồng âm thanh RTP đã phục hồi — chốt phân đoạn video-only #{} và mở phân đoạn video+audio mới",
                    self.camera.camera_id,
                    seg.segment_id
                );
                self.finalize_active()?;
                self.ensure_segment_opened(gop_start, true)?;
            }
        } else {
            self.ensure_segment_opened(gop_start, codec_supports_audio && gop_has_audio)?;
        }

        if self.safety_paused {
            return Ok(());
        }
        let Some(ref mut seg) = self.active else {
            return Ok(());
        };
        let mut video_samples = std::mem::take(&mut self.gop_video);
        let mut audio_samples = std::mem::take(&mut self.gop_audio);
        let _ = self.gop_start_ms.take();
        let _ = self.gop_end_ms.take();
        let had_discontinuity = std::mem::take(&mut self.pending_audio_discontinuity);

        let mut audio_total_ticks: u64 = audio_samples
            .iter()
            .map(|s| u64::from(s.duration_ticks))
            .sum();
        let mut gop_dur_ms = gop_video_ms.min(u64::from(u16::MAX)) as u16;
        let has_keyframe = video_samples.iter().any(|s| s.is_keyframe);
        let silent_tail_ms = self
            .last_audio_wall_ms
            .map(|w| gop_end.saturating_sub(w).max(0) as u64)
            .unwrap_or(0);
        let mut split_after_this_gop = had_discontinuity;

        let mut next_video_90k = seg.video_decode_time_90k.saturating_add(video_total_ticks);
        let mut next_audio_decode_time = seg.audio_decode_time.saturating_add(audio_total_ticks);
        if let Some(ref audio_kind) = seg.codec.audio_codec {
            let rate = u64::from(seg.codec.audio_sample_rate.max(8_000));
            let expected_next_audio = ((u128::from(next_video_90k) * u128::from(rate))
                / u128::from(VIDEO_TIMESCALE)) as u64;
            let min_gap = rate / 25;
            let max_gap = rate * (AUDIO_DISCONTINUITY_THRESHOLD_MS / 1_000);
            let valid_gop_timeline = gop_video_ms <= MAX_VALID_GOP_VIDEO_MS
                && (gop_wall_ms == 0 || gop_video_ms <= gop_wall_ms.saturating_add(15_000));

            if silent_tail_ms > AUDIO_DISCONTINUITY_THRESHOLD_MS && !audio_samples.is_empty() {
                split_after_this_gop = true;
            }

            if expected_next_audio > next_audio_decode_time {
                let deficit = expected_next_audio - next_audio_decode_time;
                let can_pad_g711 =
                    matches!(audio_kind, AudioCodecType::Pcma | AudioCodecType::Pcmu)
                        && (!audio_samples.is_empty()
                            || (!seg.audio_tfra_entries.is_empty() && gop_dur_ms >= 500));
                if can_pad_g711 && deficit >= min_gap && valid_gop_timeline {
                    if deficit > max_gap || split_after_this_gop {
                        tracing::warn!(
                            "Camera #{}: thiếu {}ms mẫu audio trong GOP {}ms (silent_tail={}ms, seg={}) — bù khoảng lặng tĩnh cho GOP hiện tại{}",
                            self.camera.camera_id,
                            (deficit * 1_000) / rate,
                            gop_video_ms,
                            silent_tail_ms,
                            seg.segment_id,
                            if split_after_this_gop {
                                " và tách phân đoạn tại keyframe kế tiếp"
                            } else {
                                ""
                            }
                        );
                    }
                    let channels = usize::from(seg.codec.audio_channels.max(1));
                    let added = append_static_g711_silence(
                        &mut audio_samples,
                        audio_kind,
                        deficit,
                        channels,
                    );
                    audio_total_ticks = audio_total_ticks.saturating_add(added);
                    next_audio_decode_time =
                        seg.audio_decode_time.saturating_add(audio_total_ticks);
                } else if audio_samples.is_empty() || deficit > max_gap || deficit >= min_gap {
                    if deficit > max_gap {
                        tracing::warn!(
                            "Camera #{}: lệch audio {}ms vượt ngưỡng {}ms trong GOP {}ms (seg={}) — tái neo audio_decode_time và tách phân đoạn",
                            self.camera.camera_id,
                            (deficit * 1_000) / rate,
                            AUDIO_DISCONTINUITY_THRESHOLD_MS,
                            gop_video_ms,
                            seg.segment_id
                        );
                        split_after_this_gop = true;
                    }
                    next_audio_decode_time = expected_next_audio;
                }
            } else if next_audio_decode_time > expected_next_audio.saturating_add(min_gap) {
                let excess_audio = next_audio_decode_time - expected_next_audio;
                let excess_video_90k = ((u128::from(excess_audio) * u128::from(VIDEO_TIMESCALE))
                    / u128::from(rate)) as u64;
                let extended_v_ms = ((video_total_ticks.saturating_add(excess_video_90k)) * 1_000)
                    / u64::from(VIDEO_TIMESCALE);
                let excess_audio_ms = (excess_audio * 1_000) / rate;
                if !video_samples.is_empty()
                    && (excess_audio <= rate / 2
                        || excess_audio_ms <= gop_wall_ms.saturating_add(2_500))
                {
                    if let Some(last_v) = video_samples.last_mut() {
                        last_v.duration_ticks = last_v
                            .duration_ticks
                            .saturating_add(excess_video_90k.min(u64::from(u32::MAX)) as u32);
                    }
                    next_video_90k = seg
                        .video_decode_time_90k
                        .saturating_add(video_total_ticks.saturating_add(excess_video_90k));
                    gop_dur_ms = extended_v_ms.min(u64::from(u16::MAX)) as u16;
                    if excess_audio > max_gap {
                        tracing::warn!(
                            "Camera #{}: video đóng băng {}ms trong khi audio vẫn tiếp tục (seg={}) — giữ nguyên khung hình cuối để bảo toàn âm thanh và tách phân đoạn",
                            self.camera.camera_id,
                            (excess_audio * 1_000) / rate,
                            seg.segment_id
                        );
                        split_after_this_gop = true;
                    }
                } else {
                    tracing::warn!(
                        "Camera #{}: audio vượt trước video {}ms vượt quá wall-clock GOP ({}ms) trong seg={} — cắt phần dư và tách phân đoạn",
                        self.camera.camera_id,
                        (excess_audio * 1_000) / rate,
                        gop_wall_ms,
                        seg.segment_id
                    );
                    let target_audio = expected_next_audio.saturating_sub(seg.audio_decode_time);
                    let mut kept = 0u64;
                    let channels = usize::from(seg.codec.audio_channels.max(1));
                    let is_g711 = matches!(audio_kind, AudioCodecType::Pcma | AudioCodecType::Pcmu);
                    let mut trimmed = Vec::with_capacity(audio_samples.len());
                    for mut sample in audio_samples {
                        let d = u64::from(sample.duration_ticks);
                        if kept.saturating_add(d) <= target_audio {
                            kept += d;
                            trimmed.push(sample);
                        } else if is_g711 && kept < target_audio {
                            let rem = (target_audio - kept) as usize;
                            let byte_len = rem.saturating_mul(channels).min(sample.data.len());
                            if byte_len > 0 {
                                sample.data = sample.data.slice(0..byte_len);
                                sample.duration_ticks = (byte_len / channels.max(1)) as u32;
                                kept += u64::from(sample.duration_ticks);
                                trimmed.push(sample);
                            }
                            break;
                        } else {
                            break;
                        }
                    }
                    audio_samples = trimmed;
                    next_audio_decode_time = seg.audio_decode_time.saturating_add(kept);
                    split_after_this_gop = true;
                }
            }
        }

        let fragment = build_fmp4_fragment(
            seg.next_seq,
            seg.video_decode_time_90k,
            &video_samples,
            seg.codec.audio_codec.is_some(),
            seg.audio_decode_time,
            &audio_samples,
        );
        let frag_offset = seg.bytes_written;
        let frag_size = fragment.len() as u32;
        let wrote_audio_frag = seg.codec.audio_codec.is_some() && !audio_samples.is_empty();
        let seg_id_for_err = seg.segment_id;

        #[cfg(test)]
        let injected = self.injected_io_errno.take();
        #[cfg(not(test))]
        let injected: Option<i32> = None;

        let write_res: std::io::Result<()> = if let Some(errno) = injected {
            Err(std::io::Error::from_raw_os_error(errno))
        } else {
            seg.file.write_all(&fragment).and_then(|_| seg.file.flush())
        };
        if let Err(err) = write_res {
            return self.handle_disk_write_io_error(seg_id_for_err, err);
        }
        let write_now_ms = unix_now_ms();
        self.last_disk_write_ms = write_now_ms;
        if let Some(ref shared) = self.shared_io {
            shared
                .last_disk_write_ms
                .store(write_now_ms, portable_atomic::Ordering::Relaxed);
        }

        seg.video_tfra_entries
            .push((seg.video_decode_time_90k, frag_offset));
        if wrote_audio_frag {
            seg.audio_tfra_entries
                .push((seg.audio_decode_time, frag_offset));
        }

        seg.next_seq += 1;
        seg.bytes_written += u64::from(frag_size);
        seg.last_packet_ms = seg.last_packet_ms.max(gop_end);
        seg.video_decode_time_90k = next_video_90k;
        seg.audio_decode_time = next_audio_decode_time;

        seg.gop_index_blob
            .extend_from_slice(&frag_offset.to_le_bytes());
        seg.gop_index_blob
            .extend_from_slice(&frag_size.to_le_bytes());
        seg.gop_index_blob
            .extend_from_slice(&gop_dur_ms.to_le_bytes());
        let flags: u16 = if has_keyframe { 1 } else { 0 };
        seg.gop_index_blob.extend_from_slice(&flags.to_le_bytes());

        if seg.next_seq == 2 || (seg.next_seq - 1).is_multiple_of(4) {
            let seg_id = seg.segment_id;
            let total_dur_ms = seg.last_packet_ms.saturating_sub(seg.start_time_ms).max(0);
            let end_ms = seg.start_time_ms + total_dur_ms;
            let size_bytes = seg.bytes_written as i64;
            let gop_blob = seg.gop_index_blob.clone();
            self.writer.enqueue_batch(move |conn| {
                conn.execute(
                    "UPDATE recording_segments \
                     SET end_time_ms = ?1, duration_ms = ?2, size_bytes = ?3, gop_index_blob = ?4 \
                     WHERE id = ?5",
                    params![end_ms, total_dur_ms, size_bytes, gop_blob, seg_id],
                )?;
                Ok(())
            });
        }

        if split_after_this_gop {
            self.finalize_active()?;
        }

        Ok(())
    }

    fn finalize_active(&mut self) -> Result<(), AppError> {
        let Some(mut seg) = self.active.take() else {
            return Ok(());
        };
        let seg_id = seg.segment_id;
        let duration_90k = seg.video_decode_time_90k;
        let mfra_res: std::io::Result<()> = (|| {
            if !seg.video_tfra_entries.is_empty() {
                let mfra = build_mfra_box(&seg.video_tfra_entries, &seg.audio_tfra_entries);
                seg.file.write_all(&mfra)?;
                seg.bytes_written += mfra.len() as u64;
            }
            seg.file.flush()
        })();
        if let Err(io_err) = mfra_res {
            self.last_video_pts_90k = None;
            self.last_video_wall_ms = None;
            self.last_audio_pts = None;
            self.last_audio_wall_ms = None;
            self.last_audio_dur_samples = 0;
            self.pending_audio_discontinuity = false;
            return self.handle_disk_write_io_error(seg_id, io_err);
        }

        if let Err(err) = patch_moov_durations_in_file(
            seg.file.get_mut(),
            Some(seg.mvhd_duration_offset),
            Some(seg.mehd_duration_offset),
            duration_90k,
        ) {
            self.cached_volume_healthy = false;
            self.last_mount_dev = None;
            self.safety_paused = true;
            self.last_video_pts_90k = None;
            self.last_video_wall_ms = None;
            self.last_audio_pts = None;
            self.last_audio_wall_ms = None;
            self.last_audio_dur_samples = 0;
            self.pending_audio_discontinuity = false;
            tracing::warn!(
                "Camera #{}: lỗi cập nhật moov duration seg={}: {err}",
                self.camera.camera_id,
                seg_id
            );
            return Ok(());
        }
        if let Err(io_err) = seg.file.get_mut().sync_data() {
            self.last_video_pts_90k = None;
            self.last_video_wall_ms = None;
            self.last_audio_pts = None;
            self.last_audio_wall_ms = None;
            self.last_audio_dur_samples = 0;
            self.pending_audio_discontinuity = false;
            return self.handle_disk_write_io_error(seg_id, io_err);
        }
        self.mark_disk_write();

        let total_dur_ms = ((duration_90k * 1_000) / u64::from(VIDEO_TIMESCALE)) as i64;
        let total_dur_ms = total_dur_ms.max(seg.last_packet_ms.saturating_sub(seg.start_time_ms));
        let end_ms = seg.start_time_ms + total_dur_ms;
        let size_bytes = seg.bytes_written as i64;
        let gop_blob = seg.gop_index_blob;
        let cam_id = self.camera.camera_id;
        let _rel = seg.relative_path;
        let _abs = seg.abs_path;

        self.last_video_pts_90k = None;
        self.last_video_wall_ms = None;
        self.last_audio_pts = None;
        self.last_audio_wall_ms = None;
        self.last_audio_dur_samples = 0;
        self.pending_audio_discontinuity = false;

        self.writer.exec_blocking(move |conn| {
            conn.execute(
                "UPDATE recording_segments \
                 SET end_time_ms = ?1, duration_ms = ?2, size_bytes = ?3, status = 'completed', gop_index_blob = ?4 \
                 WHERE id = ?5",
                params![end_ms, total_dur_ms, size_bytes, gop_blob, seg_id],
            )?;
            Ok(())
        })?;

        self.event_bus.publish(SystemEvent::SegmentFinalized {
            camera_id: cam_id,
            segment_id: seg_id,
            duration_ms: total_dur_ms,
            size_bytes,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bytes::Bytes;
    use rusqlite::params;
    use tempfile::TempDir;

    use super::{MicroFmp4Writer, WriterCameraConfig, WriterVolumeConfig};
    use crate::config::app_config::write_volume_meta;
    use crate::db::db_batch_writer::DbBatchWriter;
    use crate::db::sqlite_pool::SqlitePool;
    use crate::events::event_bus::EventBus;
    use crate::modules::ingest::media_packet::{
        AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
    };

    fn test_codec_pcma_8k() -> Arc<StreamCodecInfo> {
        Arc::new(StreamCodecInfo {
            video_codec: VideoCodecType::H264,
            width: 1280,
            height: 720,
            fps: 15,
            video_sample_entry: Vec::new(),
            pixel_aspect_ratio: None,
            param_fingerprint: b"h264-pcma-8k-test".to_vec(),
            audio_codec: Some(AudioCodecType::Pcma),
            audio_sample_rate: 8_000,
            audio_channels: 1,
            audio_sample_entry: None,
        })
    }

    async fn setup_writer_fixture() -> (TempDir, Arc<SqlitePool>, DbBatchWriter, MicroFmp4Writer) {
        let dir = TempDir::new().unwrap();
        let rec_dir = dir.path().join("rec");
        std::fs::create_dir_all(&rec_dir).unwrap();
        let db_uuid = "db-m2-writer".to_string();
        let vol_uuid = "vol-m2-writer".to_string();
        write_volume_meta(&rec_dir, &vol_uuid, &db_uuid, 1).unwrap();

        let pool = Arc::new(SqlitePool::open_with_ram_mb(dir.path(), 956).unwrap());
        let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());
        let bus = EventBus::new(32);

        let rec_str = rec_dir.to_string_lossy().to_string();
        let (vol_id, cam_id): (i64, i64) = writer
            .exec_immediate(move |conn| {
                conn.execute(
                    "INSERT INTO storage_volumes(uuid, name, mount_path, min_free_percent, reserved_free_bytes, status, is_default, created_at) \
                     VALUES(?1, 'Vol', ?2, 0.0, 0, 'online', 1, 1000)",
                    params![vol_uuid, rec_str],
                )?;
                let vid = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO cameras(uuid, name, ip_address, main_rtsp_url, storage_volume_id, created_at) \
                     VALUES('cam-m2-w', 'CamM2', '10.0.0.2', 'rtsp://10.0.0.2/1', ?1, 1000)",
                    params![vid],
                )?;
                let cid = conn.last_insert_rowid();
                Ok((vid, cid))
            })
            .await
            .unwrap();

        let fmp4 = MicroFmp4Writer::new(
            pool.clone(),
            writer.clone(),
            bus,
            db_uuid,
            WriterCameraConfig {
                camera_id: cam_id,
                camera_uuid: "cam-m2-w".to_string(),
                stream_type: "main".to_string(),
                record_mode: "always".to_string(),
                record_schedule_json: "{}".to_string(),
                rotate_secs: 300,
                rotate_offset_sec: 0,
            },
            WriterVolumeConfig {
                volume_id: vol_id,
                volume_uuid: "vol-m2-writer".to_string(),
                mount_path: rec_dir,
                min_free_percent: 0.0,
                reserved_free_bytes: 0,
            },
        );
        (dir, pool, writer, fmp4)
    }

    #[tokio::test]
    async fn micro_fmp4_avoids_spurious_split_on_rtp_audio_clock_jump_and_small_burst_offset() {
        let (_dir, pool, writer, mut fmp4) = setup_writer_fixture().await;
        let codec = test_codec_pcma_8k();
        let t0 = 1_797_000_000_000i64;

        // GOP 1: 30 frames (2000ms video PTS) arriving in compressed 1300ms wall-clock burst,
        // with audio RTP jump of 1.8s when wall_delta_ms is only 70ms (must NOT inject phantom silence!)
        // plus ~196ms audio-ahead offset (must absorb cleanly without splitting segment!).
        for gop in 0..3i64 {
            let g_pts = gop * 180_000;
            let g_wall = t0 + gop * 2_000;
            for f in 0..30i64 {
                fmp4.write_packet(&MediaPacket {
                    track: PacketTrack::Video,
                    data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
                    pts_90k: g_pts + f * 6_000,
                    dts_90k: g_pts + f * 6_000,
                    duration_90k: 6_000,
                    wall_clock_ms: g_wall + (f * 1_300) / 30,
                    is_keyframe: f == 0,
                    codec_info: if f == 0 { Some(codec.clone()) } else { None },
                    session_epoch: 1,
                    rtp_loss: 0,
                })
                .unwrap();
            }
            // 31 packets * 560 samples = 17,360 samples = 2170ms (+170ms over 2000ms video)
            for a in 0..31i64 {
                // Inject a cumulative 1.5s RTP forward jump at GOP 0 packet #10 while wall time advances 40ms
                let jump = if gop > 0 || a >= 10 { 135_000 } else { 0 };
                fmp4.write_packet(&MediaPacket {
                    track: PacketTrack::Audio,
                    data: Bytes::from(vec![0xD5; 560]),
                    pts_90k: g_pts + a * 6_300 + jump,
                    dts_90k: g_pts + a * 6_300 + jump,
                    duration_90k: 560,
                    wall_clock_ms: g_wall + a * 40,
                    is_keyframe: true,
                    codec_info: Some(codec.clone()),
                    session_epoch: 1,
                    rtp_loss: 0,
                })
                .unwrap();
            }
        }
        fmp4.flush_and_close().unwrap();

        let seg_count: i64 = pool
            .read(|c| {
                c.query_row("SELECT COUNT(*) FROM recording_segments", [], |r| r.get(0))
                    .map_err(Into::into)
            })
            .unwrap();
        assert_eq!(
            seg_count, 1,
            "RTP audio clock jump & 170ms burst offset must stay in 1 continuous segment"
        );
        writer.shutdown().await;
    }

    #[tokio::test]
    async fn micro_fmp4_caches_volume_health_and_pauses_gracefully_on_enospc_or_erofs() {
        let (dir, _pool, writer, mut fmp4) = setup_writer_fixture().await;
        let codec = test_codec_pcma_8k();
        let t0 = 1_797_100_000_000i64;

        // First GOP opens segment and populates cached_volume_healthy + last_mount_dev.
        for gop in 0..2i64 {
            for f in 0..25i64 {
                fmp4.write_packet(&MediaPacket {
                    track: PacketTrack::Video,
                    data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
                    pts_90k: (gop * 25 + f) * 3_600,
                    dts_90k: (gop * 25 + f) * 3_600,
                    duration_90k: 3_600,
                    wall_clock_ms: t0 + (gop * 25 + f) * 80,
                    is_keyframe: f == 0,
                    codec_info: if f == 0 { Some(codec.clone()) } else { None },
                    session_epoch: 1,
                    rtp_loss: 0,
                })
                .unwrap();
            }
        }
        assert!(fmp4.cached_volume_healthy);
        assert!(fmp4.last_mount_dev.is_some());
        assert!(fmp4.has_active_segment());

        // Inject ENOSPC and verify graceful safety pause without panic
        fmp4.injected_io_errno = Some(libc::ENOSPC);
        // Trigger GOP flush with a new keyframe >= 1500ms later
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
            pts_90k: 50 * 3_600,
            dts_90k: 50 * 3_600,
            duration_90k: 3_600,
            wall_clock_ms: t0 + 50 * 80,
            is_keyframe: true,
            codec_info: Some(codec.clone()),
            session_epoch: 1,
            rtp_loss: 0,
        })
        .unwrap();
        assert!(fmp4.is_safety_paused());
        assert!(!fmp4.has_active_segment());

        // Inject EROFS (read-only filesystem) on segment open and verify graceful pause
        fmp4.safety_paused = false;
        fmp4.injected_io_errno = Some(libc::EROFS);
        for f in 0..25i64 {
            fmp4.write_packet(&MediaPacket {
                track: PacketTrack::Video,
                data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
                pts_90k: (51 + f) * 3_600,
                dts_90k: (51 + f) * 3_600,
                duration_90k: 3_600,
                wall_clock_ms: t0 + (51 + f) * 80,
                is_keyframe: f == 0,
                codec_info: Some(codec.clone()),
                session_epoch: 1,
                rtp_loss: 0,
            })
            .unwrap();
        }
        // Keyframe >= 1500ms later flushes GOP and attempts segment open (hits EROFS)
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
            pts_90k: 80 * 3_600,
            dts_90k: 80 * 3_600,
            duration_90k: 3_600,
            wall_clock_ms: t0 + 80 * 80,
            is_keyframe: true,
            codec_info: Some(codec.clone()),
            session_epoch: 1,
            rtp_loss: 0,
        })
        .unwrap();
        assert!(fmp4.is_safety_paused());
        assert!(!fmp4.has_active_segment());

        // Also test immediate unplug detection when mount dir is removed
        fmp4.safety_paused = false;
        std::fs::remove_dir_all(dir.path().join("rec")).unwrap();
        fmp4.write_packet(&MediaPacket {
            track: PacketTrack::Video,
            data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
            pts_90k: 81 * 3_600,
            dts_90k: 81 * 3_600,
            duration_90k: 3_600,
            wall_clock_ms: t0 + 81 * 80,
            is_keyframe: true,
            codec_info: Some(codec),
            session_epoch: 1,
            rtp_loss: 0,
        })
        .unwrap();
        assert!(fmp4.is_safety_paused());

        writer.shutdown().await;
    }
}
