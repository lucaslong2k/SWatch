use std::sync::{Arc, Mutex};

use portable_atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use retina::client::SessionGroup;
use rusqlite::params;
use serde_json::json;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinHandle;
use url::Url;
use uuid::Uuid;

use crate::config::hardware_profile::HardwareProfile;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::db::sqlite_pool::SqlitePool;
use crate::events::event_bus::EventBus;
use crate::events::system_event::SystemEvent;
use crate::extensions::camera_ingest_trait::CameraIngestSource;
use crate::modules::cameras::onvif_time_sync::sync_camera_time_onvif;
use crate::modules::storage::micro_fmp4_writer::MicroFmp4Writer;
use crate::modules::storage::recording_io_worker::{
    DEFAULT_RECORDING_QUEUE_CAPACITY, RecordingIoShared, RecordingIoWorker,
};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::redact_url_credentials;
use crate::utils::time_formatter::unix_now_ms;

use super::camera_ingest_worker::{
    RetinaIngestSource, reconnect_backoff_duration, rtsp_udp_learned_setting_key,
};
pub use super::camera_runtime_stats::CameraRuntimeStats;
pub use super::camera_worker_config::CameraWorkerConfig;
use super::ffmpeg_fallback_ingest::FfmpegFallbackIngestSource;
pub use super::live_viewer_guard::LiveViewerGuard;
use super::media_packet::{MediaPacket, PacketTrack, StreamCodecInfo};
use super::prerecord_ring_buffer::PreRecordRingBuffer;
pub use super::sub_stream_coord::SubStreamCoord;
use super::sub_stream_coord::{SUB_UNAVAILABLE_COOLDOWN_MS, SubRtspActiveGuard};

type PendingStatsTuple = (String, Option<String>, Option<String>, u32, u32, u32, u64);

enum ActiveIngestSource {
    Retina(Box<RetinaIngestSource>),
    FfmpegFallback(Box<FfmpegFallbackIngestSource>),
}

impl ActiveIngestSource {
    fn is_degraded_video_only(&self) -> bool {
        match self {
            Self::Retina(r) => r.is_degraded_video_only(),
            Self::FfmpegFallback(_) => false,
        }
    }

    fn prefer_udp_learned(&self) -> Option<bool> {
        match self {
            Self::Retina(r) => Some(r.prefer_udp_learned()),
            Self::FfmpegFallback(_) => None,
        }
    }

    async fn connect(&mut self) -> Result<StreamCodecInfo, AppError> {
        match self {
            Self::Retina(r) => r.connect().await,
            Self::FfmpegFallback(f) => f.connect().await,
        }
    }

    async fn next_packet(&mut self) -> Result<Option<Arc<MediaPacket>>, AppError> {
        match self {
            Self::Retina(r) => r.next_packet().await,
            Self::FfmpegFallback(f) => f.next_packet().await,
        }
    }

    async fn disconnect(&mut self) {
        match self {
            Self::Retina(r) => r.disconnect().await,
            Self::FfmpegFallback(f) => f.disconnect().await,
        }
    }
}

struct EventsOnlyCounterGuard {
    active: bool,
    counter: Arc<AtomicUsize>,
}

impl Drop for EventsOnlyCounterGuard {
    fn drop(&mut self) {
        if self.active {
            self.counter.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

pub struct MediaHub {
    pub camera_id: i64,
    prerecord: Arc<Mutex<PreRecordRingBuffer>>,
    broadcaster: broadcast::Sender<Arc<MediaPacket>>,
    bytes_counter: Arc<AtomicU64>,
    frames_counter: Arc<AtomicU64>,
    latest_stats: Arc<Mutex<CameraRuntimeStats>>,
    latest_codec: Arc<Mutex<Option<Arc<StreamCodecInfo>>>>,
    event_trigger_until_ms: Arc<AtomicI64>,
    active_segment_id: Arc<AtomicI64>,
    recording_io: Arc<Mutex<Option<Arc<RecordingIoShared>>>>,
    live_viewers: Arc<AtomicU64>,
    last_viewer_at_ms: Arc<AtomicI64>,
    emergency_flush: Arc<AtomicBool>,
    flush_notify: Arc<Notify>,
    stop_tx: watch::Sender<bool>,
    task_handle: Option<JoinHandle<()>>,
}

impl MediaHub {
    pub fn start(
        cfg: CameraWorkerConfig,
        pool: Arc<SqlitePool>,
        writer: DbBatchWriter,
        event_bus: EventBus,
        db_uuid: String,
    ) -> Self {
        let (broadcaster, _) = broadcast::channel::<Arc<MediaPacket>>(256);
        let (stop_tx, stop_rx) = watch::channel(false);
        let is_events_only_storage =
            cfg.enable_storage && cfg.writer_cam.record_mode == "events_only";
        let events_only_counter = cfg.active_events_only_cams.clone();
        let initial_ring = if is_events_only_storage {
            let active_now = events_only_counter.fetch_add(1, Ordering::Relaxed) + 1;
            PreRecordRingBuffer::new_with_budget(
                cfg.prerecord_secs,
                cfg.prerecord_ram_limit_pct,
                cfg.ram_total_mb,
                active_now,
                None,
            )
        } else {
            PreRecordRingBuffer::new_compact_live()
        };
        let prerecord = Arc::new(Mutex::new(initial_ring));
        let bytes_counter = Arc::new(AtomicU64::new(0));
        let frames_counter = Arc::new(AtomicU64::new(0));
        let latest_stats = Arc::new(Mutex::new(CameraRuntimeStats {
            status: "connecting".to_string(),
            video_codec: None,
            audio_codec: None,
            width: 0,
            height: 0,
            fps: 0,
            bitrate_bps: 0,
            frames_received: 0,
            bytes_received: 0,
        }));

        let hub_camera_id = cfg.camera_id;
        let prerecord_c = prerecord.clone();
        let broadcaster_c = broadcaster.clone();
        let bytes_c = bytes_counter.clone();
        let frames_c = frames_counter.clone();
        let stats_c = latest_stats.clone();
        let latest_codec = Arc::new(Mutex::new(None));
        let codec_c = latest_codec.clone();
        let event_trigger_until_ms = Arc::new(AtomicI64::new(0));
        let trigger_c = event_trigger_until_ms.clone();
        let active_segment_id = Arc::new(AtomicI64::new(-1));
        let active_seg_c = active_segment_id.clone();
        let recording_io = Arc::new(Mutex::new(None));
        let recording_io_c = recording_io.clone();
        let live_viewers = Arc::new(AtomicU64::new(0));
        let last_viewer_at_ms = Arc::new(AtomicI64::new(unix_now_ms()));
        let viewers_c = live_viewers.clone();
        let last_viewer_c = last_viewer_at_ms.clone();
        let emergency_flush = Arc::new(AtomicBool::new(false));
        let emergency_flush_c = emergency_flush.clone();
        let flush_notify = Arc::new(Notify::new());
        let flush_notify_c = flush_notify.clone();

        let task_handle = tokio::spawn(async move {
            let _events_only_guard = EventsOnlyCounterGuard {
                active: is_events_only_storage,
                counter: events_only_counter,
            };
            run_ingest_loop(
                cfg,
                pool,
                writer,
                event_bus,
                db_uuid,
                prerecord_c,
                broadcaster_c,
                bytes_c,
                frames_c,
                stats_c,
                codec_c,
                trigger_c,
                active_seg_c,
                recording_io_c,
                viewers_c,
                last_viewer_c,
                emergency_flush_c,
                flush_notify_c,
                stop_rx,
            )
            .await;
        });

        Self {
            camera_id: hub_camera_id,
            prerecord,
            broadcaster,
            bytes_counter,
            frames_counter,
            latest_stats,
            latest_codec,
            event_trigger_until_ms,
            active_segment_id,
            recording_io,
            live_viewers,
            last_viewer_at_ms,
            emergency_flush,
            flush_notify,
            stop_tx,
            task_handle: Some(task_handle),
        }
    }

    pub fn start_synthetic(
        camera_id: i64,
        codec: StreamCodecInfo,
        initial_packets: Vec<Arc<MediaPacket>>,
    ) -> (Self, broadcast::Sender<Arc<MediaPacket>>) {
        let (broadcaster, _) = broadcast::channel::<Arc<MediaPacket>>(64);
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let prerecord = Arc::new(Mutex::new(PreRecordRingBuffer::new(4, 15)));
        if let Ok(mut ring) = prerecord.lock() {
            for pkt in &initial_packets {
                ring.push(pkt.clone(), 50.0);
            }
        }
        let latest_stats = Arc::new(Mutex::new(CameraRuntimeStats {
            status: "online".to_string(),
            video_codec: Some(codec.video_codec.as_str().to_string()),
            audio_codec: codec.audio_codec.as_ref().map(|a| a.as_str().to_string()),
            width: codec.width,
            height: codec.height,
            fps: codec.fps,
            bitrate_bps: 512_000,
            frames_received: initial_packets.len() as u64,
            bytes_received: 0,
        }));
        let latest_codec = Arc::new(Mutex::new(Some(Arc::new(codec))));
        let task_handle = tokio::spawn(async move {
            let _ = stop_rx.changed().await;
        });
        let hub = Self {
            camera_id,
            prerecord,
            broadcaster: broadcaster.clone(),
            bytes_counter: Arc::new(AtomicU64::new(0)),
            frames_counter: Arc::new(AtomicU64::new(0)),
            latest_stats,
            latest_codec,
            event_trigger_until_ms: Arc::new(AtomicI64::new(0)),
            active_segment_id: Arc::new(AtomicI64::new(-1)),
            recording_io: Arc::new(Mutex::new(None)),
            live_viewers: Arc::new(AtomicU64::new(0)),
            last_viewer_at_ms: Arc::new(AtomicI64::new(unix_now_ms())),
            emergency_flush: Arc::new(AtomicBool::new(false)),
            flush_notify: Arc::new(Notify::new()),
            stop_tx,
            task_handle: Some(task_handle),
        };
        (hub, broadcaster)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<MediaPacket>> {
        self.broadcaster.subscribe()
    }

    pub fn latest_gop_snapshot(&self) -> Vec<Arc<MediaPacket>> {
        self.prerecord
            .lock()
            .map(|p| p.latest_gop())
            .unwrap_or_default()
    }

    pub fn prerecord_snapshot(&self) -> Vec<Arc<MediaPacket>> {
        self.prerecord
            .lock()
            .map(|p| p.snapshot_packets())
            .unwrap_or_default()
    }

    pub fn codec_info(&self) -> Option<StreamCodecInfo> {
        self.latest_codec
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|c| c.as_ref().clone()))
    }

    pub fn trigger_event_recording(&self, until_ms: i64) {
        self.event_trigger_until_ms
            .fetch_max(until_ms, Ordering::SeqCst);
    }

    pub fn is_event_recording_active(&self, now_ms: i64) -> bool {
        self.event_trigger_until_ms.load(Ordering::Relaxed) > now_ms
    }

    pub fn trigger_emergency_flush(&self) {
        self.emergency_flush.store(true, Ordering::SeqCst);
        self.flush_notify.notify_waiters();
    }

    pub fn active_segment_id(&self) -> Option<i64> {
        let id = self.active_segment_id.load(Ordering::Relaxed);
        if id > 0 { Some(id) } else { None }
    }

    pub fn recording_health(&self) -> Option<(i64, i64, bool)> {
        let guard = self.recording_io.lock().ok()?;
        let shared = guard.as_ref()?;
        Some((
            shared.started_at_ms(),
            shared.last_disk_write_ms(),
            shared.is_safety_paused(),
        ))
    }

    pub fn set_recording_health_for_test(
        &self,
        started_at_ms: i64,
        last_disk_write_ms: i64,
        safety_paused: bool,
    ) {
        if let Ok(mut guard) = self.recording_io.lock() {
            *guard = Some(Arc::new(RecordingIoShared::new_with_timestamps(
                started_at_ms,
                last_disk_write_ms,
                safety_paused,
            )));
        }
    }

    pub fn acquire_viewer(&self) -> LiveViewerGuard {
        self.live_viewers.fetch_add(1, Ordering::Relaxed);
        self.last_viewer_at_ms
            .store(unix_now_ms(), Ordering::Relaxed);
        LiveViewerGuard::new(self.live_viewers.clone(), self.last_viewer_at_ms.clone())
    }

    pub fn viewer_count(&self) -> u64 {
        self.live_viewers.load(Ordering::Relaxed)
    }

    pub fn last_viewer_at_ms(&self) -> i64 {
        self.last_viewer_at_ms.load(Ordering::Relaxed)
    }

    pub fn is_finished(&self) -> bool {
        self.task_handle
            .as_ref()
            .is_none_or(|handle| handle.is_finished())
    }

    pub fn stats(&self) -> CameraRuntimeStats {
        let mut s = self
            .latest_stats
            .lock()
            .map(|g| g.clone())
            .unwrap_or(CameraRuntimeStats {
                status: "offline".to_string(),
                video_codec: None,
                audio_codec: None,
                width: 0,
                height: 0,
                fps: 0,
                bitrate_bps: 0,
                frames_received: 0,
                bytes_received: 0,
            });
        s.bytes_received = self.bytes_counter.load(Ordering::Relaxed);
        s.frames_received = self.frames_counter.load(Ordering::Relaxed);
        s
    }

    pub async fn stop(mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(handle) = self.task_handle.take() {
            let _ = handle.await;
        }
    }

    pub async fn stop_with_timeout(mut self, limit: std::time::Duration) {
        let _ = self.stop_tx.send(true);
        if let Some(mut handle) = self.task_handle.take()
            && tokio::time::timeout(limit, &mut handle).await.is_err()
        {
            handle.abort();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_ingest_loop(
    cfg: CameraWorkerConfig,
    pool: Arc<SqlitePool>,
    writer: DbBatchWriter,
    event_bus: EventBus,
    db_uuid: String,
    prerecord: Arc<Mutex<PreRecordRingBuffer>>,
    broadcaster: broadcast::Sender<Arc<MediaPacket>>,
    bytes_counter: Arc<AtomicU64>,
    frames_counter: Arc<AtomicU64>,
    latest_stats: Arc<Mutex<CameraRuntimeStats>>,
    latest_codec: Arc<Mutex<Option<Arc<StreamCodecInfo>>>>,
    event_trigger_until_ms: Arc<AtomicI64>,
    active_segment_id: Arc<AtomicI64>,
    recording_io: Arc<Mutex<Option<Arc<RecordingIoShared>>>>,
    live_viewers: Arc<AtomicU64>,
    last_viewer_at_ms: Arc<AtomicI64>,
    emergency_flush: Arc<AtomicBool>,
    flush_notify: Arc<Notify>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let session_group = Arc::new(SessionGroup::default());
    let mut io_worker = cfg.enable_storage.then(|| {
        let storage_writer = MicroFmp4Writer::new(
            pool.clone(),
            writer.clone(),
            event_bus.clone(),
            db_uuid,
            cfg.writer_cam.clone(),
            cfg.writer_vol.clone(),
        );
        RecordingIoWorker::start(storage_writer, DEFAULT_RECORDING_QUEUE_CAPACITY)
    });
    if let Some(ref worker) = io_worker
        && let Ok(mut guard) = recording_io.lock()
    {
        *guard = Some(worker.shared());
    }
    let mut attempt = 0u32;
    let mut session_epoch = 0u64;
    let mut learned_udp = cfg.rtsp_transport == "auto" && cfg.prefer_udp_initial;
    let mut last_onvif_sync_ms = 0i64;
    let mut last_audio_recovery_at_ms = 0i64;
    const ONVIF_SYNC_COOLDOWN_MS: i64 = 3_600_000;
    const DEGRADED_AUDIO_RECOVERY_MS: i64 = 300_000;
    const AUDIO_STALL_RECOVERY_MS: i64 = 15_000;
    const AUDIO_RECOVERY_COOLDOWN_MS: i64 = 60_000;
    const SUB_IDLE_REAP_MS: i64 = 10_000;

    loop {
        if *stop_rx.borrow() {
            break;
        }
        if !cfg.enable_storage
            && live_viewers.load(Ordering::Relaxed) == 0
            && unix_now_ms() - last_viewer_at_ms.load(Ordering::Relaxed) > SUB_IDLE_REAP_MS
        {
            break;
        }

        if cfg.enable_storage
            && cfg.sync_time_onvif
            && let Some(ref xaddr) = cfg.onvif_xaddr
        {
            let now_ms = unix_now_ms();
            if last_onvif_sync_ms == 0 || now_ms - last_onvif_sync_ms >= ONVIF_SYNC_COOLDOWN_MS {
                last_onvif_sync_ms = now_ms;
                let sync_res = tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    sync_camera_time_onvif(xaddr, &cfg.username, &cfg.password),
                )
                .await;
                if let Ok(Ok(ts_ms)) = sync_res {
                    let cam_id = cfg.camera_id;
                    writer.enqueue_batch(move |conn| {
                        conn.execute(
                            "UPDATE cameras SET last_time_sync_at = ?1 WHERE id = ?2",
                            params![ts_ms, cam_id],
                        )?;
                        Ok(())
                    });
                    event_bus.publish(SystemEvent::TimeSyncCompleted {
                        camera_id: cam_id,
                        success: true,
                        message: "Đã đồng bộ giờ ONVIF trước khi mở phiên RTSP".into(),
                    });
                }
            }
        }

        let effective_rtsp_url = if cfg.ingest_engine == "go2rtc" {
            match super::go2rtc_bridge::resolve_or_register_go2rtc_stream(
                &pool,
                &cfg.master_enc_key,
                cfg.camera_id,
                &cfg.rtsp_url,
                &cfg.username,
                &cfg.password,
            )
            .await
            {
                Ok((resolved, true)) => {
                    tracing::info!(
                        "Camera #{} routed via go2rtc sidecar -> {}",
                        cfg.camera_id,
                        redact_url_credentials(&resolved)
                    );
                    resolved
                }
                Ok((raw, false)) => {
                    tracing::debug!(
                        "Camera #{} ingest_engine=go2rtc nhưng chưa bật plugin go2rtc_sidecar; fallback retina",
                        cfg.camera_id
                    );
                    raw
                }
                Err(err) => {
                    tracing::warn!(
                        "Camera #{} go2rtc bridge error (fallback direct RTSP): {}",
                        cfg.camera_id,
                        redact_url_credentials(&err.to_string())
                    );
                    cfg.rtsp_url.clone()
                }
            }
        } else {
            cfg.rtsp_url.clone()
        };

        let Ok(parsed_url) = Url::parse(&effective_rtsp_url) else {
            update_status(
                &writer,
                &latest_stats,
                &event_bus,
                cfg.camera_id,
                "error",
                None,
                cfg.enable_storage,
            );
            break;
        };

        session_epoch = session_epoch.saturating_add(1);
        let mut source = if cfg.ingest_engine == "ffmpeg_fallback" {
            let mut f = FfmpegFallbackIngestSource::new(
                parsed_url,
                &cfg.username,
                &cfg.password,
                &cfg.rtsp_transport,
            );
            f.set_session_epoch(session_epoch);
            ActiveIngestSource::FfmpegFallback(Box::new(f))
        } else {
            let mut r = RetinaIngestSource::new(
                parsed_url,
                &cfg.username,
                &cfg.password,
                &cfg.rtsp_transport,
                session_group.clone(),
            );
            r.set_session_epoch(session_epoch);
            r.set_prefer_udp_learned(learned_udp);
            ActiveIngestSource::Retina(Box::new(r))
        };

        update_status(
            &writer,
            &latest_stats,
            &event_bus,
            cfg.camera_id,
            "connecting",
            None,
            cfg.enable_storage,
        );
        let _sub_rtsp_guard = if !cfg.enable_storage {
            Some(SubRtspActiveGuard::acquire(cfg.sub_coord.clone()))
        } else {
            None
        };
        let connect_res = tokio::select! {
            res = source.connect() => res,
            _ = stop_rx.changed() => {
                source.disconnect().await;
                break;
            }
        };

        match connect_res {
            Ok(codec_info) => {
                attempt = 0;
                if cfg.rtsp_transport == "auto"
                    && let Some(now_udp) = source.prefer_udp_learned()
                    && now_udp != learned_udp
                {
                    learned_udp = now_udp;
                    let key = rtsp_udp_learned_setting_key(cfg.camera_id);
                    let val = if now_udp { "1" } else { "0" };
                    let ts_ms = unix_now_ms();
                    writer.enqueue_batch(move |conn| {
                        conn.execute(
                            "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, 'bool', ?3) \
                             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                            params![key, val, ts_ms],
                        )?;
                        Ok(())
                    });
                }
                if cfg.enable_storage {
                    cfg.sub_coord.primary_online.store(true, Ordering::Relaxed);
                } else {
                    cfg.sub_coord
                        .sub_unavailable_until_ms
                        .store(0, Ordering::Relaxed);
                }
                let mut cached_codec_arc = Arc::new(codec_info.clone());
                if let Ok(mut g) = latest_codec.lock() {
                    *g = Some(cached_codec_arc.clone());
                }
                let is_paused = io_worker
                    .as_ref()
                    .is_some_and(RecordingIoWorker::is_safety_paused);
                let live_status = if cfg.enable_storage && !is_paused {
                    "recording"
                } else {
                    "online"
                };
                update_status(
                    &writer,
                    &latest_stats,
                    &event_bus,
                    cfg.camera_id,
                    live_status,
                    Some(&codec_info),
                    cfg.enable_storage,
                );
                if cfg.enable_storage {
                    event_bus.publish(SystemEvent::CameraConnected {
                        camera_id: cfg.camera_id,
                        stream_type: cfg.writer_cam.stream_type.clone(),
                    });
                }

                let connected_at_ms = unix_now_ms();
                let mut last_bitrate_check_ms = connected_at_ms;
                let mut last_audio_diag_ms = connected_at_ms;
                let mut saw_audio_in_session = false;
                let mut last_audio_rx_ms = connected_at_ms;
                let mut audio_pkts_window = 0u64;
                let mut audio_samples_window = 0u64;
                let mut audio_loss_window = 0u64;
                let mut window_bytes = 0u64;
                let mut cached_free_ram_pct = HardwareProfile::cached_ram_free_pct();
                let mut pkt_counter = 0u64;
                let mut last_safety_paused = is_paused;
                let mut last_sent_trigger_until_ms = 0i64;
                let mut prerecord_flushed_for_trigger_ms = 0i64;

                loop {
                    if !cfg.enable_storage
                        && live_viewers.load(Ordering::Relaxed) == 0
                        && unix_now_ms() - last_viewer_at_ms.load(Ordering::Relaxed)
                            > SUB_IDLE_REAP_MS
                    {
                        source.disconnect().await;
                        if let Some(mut worker) = io_worker.take() {
                            worker.shutdown().await;
                        }
                        return;
                    }
                    tokio::select! {
                        _ = async {
                            if cfg.enable_storage {
                                std::future::pending::<()>().await;
                            } else {
                                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                            }
                        } => {
                            continue;
                        }
                        _ = stop_rx.changed() => {
                            if cfg.enable_storage {
                                cfg.sub_coord.primary_online.store(false, Ordering::Relaxed);
                            }
                            if let Some(mut worker) = io_worker.take() {
                                worker.shutdown().await;
                                active_segment_id.store(-1, Ordering::Relaxed);
                            }
                            if let Ok(mut ring) = prerecord.lock() {
                                ring.clear();
                            }
                            source.disconnect().await;
                            update_status(
                                &writer,
                                &latest_stats,
                                &event_bus,
                                cfg.camera_id,
                                "offline",
                                None,
                                cfg.enable_storage,
                            );
                            return;
                        }
                        _ = flush_notify.notified() => {
                            if emergency_flush.swap(false, Ordering::SeqCst)
                                && let Some(ref worker) = io_worker
                            {
                                worker.flush_and_close().await;
                                active_segment_id.store(-1, Ordering::Relaxed);
                                last_sent_trigger_until_ms = 0;
                                prerecord_flushed_for_trigger_ms = 0;
                            }
                        }
                        pkt_res = source.next_packet() => {
                            match pkt_res {
                                Ok(Some(pkt)) => {
                                    let len = pkt.data.len() as u64;
                                    bytes_counter.fetch_add(len, Ordering::Relaxed);
                                    if pkt.track == PacketTrack::Video {
                                        frames_counter.fetch_add(1, Ordering::Relaxed);
                                        if cfg.enable_storage
                                            && !cfg.eco_power_save.load(Ordering::Relaxed)
                                            && matches!(
                                                cfg.detect_source.as_str(),
                                                "bitstream" | "both"
                                            )
                                            && let Some(conf) = cfg.bitstream_motion.observe_packet(
                                                cfg.camera_id,
                                                &pkt,
                                                pkt.wall_clock_ms,
                                            )
                                        {
                                            let now_ms = pkt.wall_clock_ms;
                                            let seg_id = {
                                                let sid = active_segment_id.load(Ordering::Relaxed);
                                                if sid > 0 { Some(sid) } else { None }
                                            };
                                            if cfg.writer_cam.record_mode == "events_only" {
                                                let until_ms = now_ms
                                                    + cfg.post_record_secs.clamp(5, 300) * 1_000;
                                                event_trigger_until_ms
                                                    .fetch_max(until_ms, Ordering::SeqCst);
                                                event_bus.publish(
                                                    SystemEvent::CameraRecordingTriggered {
                                                        camera_id: cfg.camera_id,
                                                        active_until_ms: until_ms,
                                                    },
                                                );
                                            }
                                            let suppressed = cfg
                                                .alert_mode_cache
                                                .read()
                                                .map(|snap| snap.is_suppressed("motion", now_ms))
                                                .unwrap_or(false);
                                            let event_uuid = Uuid::new_v4().to_string();
                                            let uuid_c = event_uuid.clone();
                                            let cam_id = cfg.camera_id;
                                            let conf_f64 = f64::from(conf);
                                            let meta_json = json!({
                                                "severity": "warn",
                                                "source": "bitstream",
                                                "notification_suppressed": suppressed
                                            })
                                            .to_string();
                                            writer.enqueue_batch(move |conn| {
                                                conn.execute(
                                                    "INSERT INTO events(\
                                                     event_uuid, camera_id, segment_id, event_type, label, confidence, zone_id, \
                                                     start_time_ms, end_time_ms, metadata_json, created_at) \
                                                     VALUES(?1, ?2, ?3, 'motion', 'Motion', ?4, NULL, ?5, ?5, ?6, ?5)",
                                                    params![
                                                        uuid_c, cam_id, seg_id, conf_f64, now_ms, meta_json
                                                    ],
                                                )?;
                                                if let Some(sid) = seg_id {
                                                    conn.execute(
                                                        "UPDATE recording_segments SET has_events = 1, max_event_severity = MAX(max_event_severity, 2) WHERE id = ?1",
                                                        params![sid],
                                                    )?;
                                                }
                                                Ok(())
                                            });
                                            event_bus.publish(SystemEvent::CameraEvent {
                                                event_uuid,
                                                camera_id: cam_id,
                                                segment_id: seg_id,
                                                event_type: "motion".to_string(),
                                                label: "Motion".to_string(),
                                                confidence: conf_f64,
                                                start_time_ms: now_ms,
                                            });
                                        }
                                    } else {
                                        saw_audio_in_session = true;
                                        last_audio_rx_ms = pkt.wall_clock_ms;
                                        audio_pkts_window += 1;
                                        audio_samples_window += u64::from(pkt.duration_90k);
                                        audio_loss_window += u64::from(pkt.rtp_loss);
                                    }
                                    window_bytes += len;
                                    pkt_counter += 1;
                                    if pkt_counter.is_multiple_of(120) {
                                        cached_free_ram_pct = HardwareProfile::cached_ram_free_pct();
                                    }
                                    if let Some(ref c) = pkt.codec_info
                                        && !Arc::ptr_eq(c, &cached_codec_arc)
                                    {
                                        cached_codec_arc = c.clone();
                                        if let Ok(mut lc) = latest_codec.lock() {
                                            *lc = Some(c.clone());
                                        }
                                    }
                                    if pkt.wall_clock_ms - last_audio_diag_ms >= 10_000 {
                                        let elapsed_ms = (pkt.wall_clock_ms - last_audio_diag_ms).max(1) as u64;
                                        let stream_lbl = cfg.writer_cam.stream_type.as_str();
                                        if audio_loss_window > 0 {
                                            tracing::warn!(
                                                "Camera #{} ({}) mất {} gói RTP audio trong {}ms (nhận {} gói, {} mẫu)",
                                                cfg.camera_id,
                                                stream_lbl,
                                                audio_loss_window,
                                                elapsed_ms,
                                                audio_pkts_window,
                                                audio_samples_window
                                            );
                                        } else if saw_audio_in_session && audio_pkts_window == 0 {
                                            tracing::warn!(
                                                "Camera #{} ({}) không nhận được gói RTP audio nào trong {}ms dù phiên có track âm thanh (video vẫn hoạt động)",
                                                cfg.camera_id,
                                                stream_lbl,
                                                elapsed_ms
                                            );
                                        } else if audio_pkts_window > 0 {
                                            tracing::debug!(
                                                "Camera #{} ({}) audio telemetry {}ms: {} pkts, {} samples, loss=0",
                                                cfg.camera_id,
                                                stream_lbl,
                                                elapsed_ms,
                                                audio_pkts_window,
                                                audio_samples_window
                                            );
                                        }
                                        last_audio_diag_ms = pkt.wall_clock_ms;
                                        audio_pkts_window = 0;
                                        audio_samples_window = 0;
                                        audio_loss_window = 0;
                                    }
                                    if pkt.wall_clock_ms - last_bitrate_check_ms >= 2_000 {
                                        let elapsed_ms = (pkt.wall_clock_ms - last_bitrate_check_ms).max(1) as u64;
                                        let bps = (window_bytes * 8_000) / elapsed_ms;
                                        let mut emit_stats_event: Option<PendingStatsTuple> = None;
                                        if let Ok(mut g) = latest_stats.lock() {
                                            let prev_bps = g.bitrate_bps;
                                            let codec_changed = pkt.codec_info.as_ref().is_some_and(|c| {
                                                g.video_codec.as_deref() != Some(c.video_codec.as_str())
                                                    || g.width != c.width
                                                    || g.height != c.height
                                            });
                                            g.bitrate_bps = bps;
                                            if let Some(ref c) = pkt.codec_info {
                                                g.video_codec = Some(c.video_codec.as_str().to_string());
                                                g.audio_codec = c.audio_codec.as_ref().map(|a| a.as_str().to_string());
                                                g.width = c.width;
                                                g.height = c.height;
                                                g.fps = c.fps;
                                            }
                                            if cfg.enable_storage && (prev_bps == 0 || codec_changed || pkt_counter.is_multiple_of(360)) {
                                                emit_stats_event = Some((
                                                    g.status.clone(),
                                                    g.video_codec.clone(),
                                                    g.audio_codec.clone(),
                                                    g.width,
                                                    g.height,
                                                    g.fps,
                                                    g.bitrate_bps,
                                                ));
                                            }
                                        }
                                        if let Some((st, vcodec, acodec, width, height, fps, bitrate_bps)) = emit_stats_event {
                                            event_bus.publish(SystemEvent::CameraStatusChanged {
                                                camera_id: cfg.camera_id,
                                                status: st,
                                                video_codec: vcodec,
                                                audio_codec: acodec,
                                                width,
                                                height,
                                                fps,
                                                bitrate_bps,
                                            });
                                        }
                                        last_bitrate_check_ms = pkt.wall_clock_ms;
                                        window_bytes = 0;
                                    }

                                    if let Some(ref worker) = io_worker {
                                        let trigger_until =
                                            event_trigger_until_ms.load(Ordering::Relaxed);
                                        let has_seg = worker.active_segment_id().is_some();
                                        if let Some(attach_pre) = plan_event_trigger_dispatch(
                                            trigger_until,
                                            pkt.wall_clock_ms,
                                            &cfg.writer_cam.record_mode,
                                            has_seg,
                                            last_sent_trigger_until_ms,
                                            prerecord_flushed_for_trigger_ms,
                                        ) {
                                            let pre = if attach_pre {
                                                prerecord
                                                    .lock()
                                                    .map(|r| r.snapshot_packets())
                                                    .unwrap_or_default()
                                            } else {
                                                Vec::new()
                                            };
                                            if worker.try_trigger_event(trigger_until, pre) {
                                                last_sent_trigger_until_ms =
                                                    last_sent_trigger_until_ms.max(trigger_until);
                                                if attach_pre {
                                                    prerecord_flushed_for_trigger_ms =
                                                        trigger_until;
                                                }
                                            }
                                        }
                                    }
                                    if let Ok(mut ring) = prerecord.lock() {
                                        ring.push_with_active_cams(
                                            pkt.clone(),
                                            cached_free_ram_pct,
                                            cfg.active_events_only_cams.load(Ordering::Relaxed),
                                        );
                                    }
                                    if let Some(ref worker) = io_worker {
                                        let _ = worker.try_enqueue_packet(pkt.clone());
                                        active_segment_id.store(
                                            worker.active_segment_id().unwrap_or(-1),
                                            Ordering::Relaxed,
                                        );
                                        let now_paused = worker.is_safety_paused();
                                        if now_paused != last_safety_paused {
                                            last_safety_paused = now_paused;
                                            let desired_status = if now_paused {
                                                "online"
                                            } else {
                                                "recording"
                                            };
                                            update_status(
                                                &writer,
                                                &latest_stats,
                                                &event_bus,
                                                cfg.camera_id,
                                                desired_status,
                                                pkt.codec_info.as_deref(),
                                                cfg.enable_storage,
                                            );
                                        }
                                    }
                                    let is_video_keyframe = pkt.track == PacketTrack::Video && pkt.is_keyframe;
                                    let wall_ms = pkt.wall_clock_ms;
                                    let _ = broadcaster.send(pkt);

                                    if source.is_degraded_video_only()
                                        && is_video_keyframe
                                        && wall_ms - connected_at_ms >= DEGRADED_AUDIO_RECOVERY_MS
                                    {
                                        tracing::info!(
                                            "Camera #{} ({}) đang chạy tạm video-only đủ 5 phút — thử kết nối lại để khôi phục âm thanh",
                                            cfg.camera_id,
                                            cfg.writer_cam.stream_type
                                        );
                                        break;
                                    }

                                    if cfg.enable_storage
                                        && is_video_keyframe
                                        && saw_audio_in_session
                                        && !source.is_degraded_video_only()
                                        && wall_ms - last_audio_rx_ms >= AUDIO_STALL_RECOVERY_MS
                                        && cfg.sub_coord.sub_rtsps_active.load(Ordering::Relaxed) == 0
                                        && (last_audio_recovery_at_ms == 0
                                            || wall_ms - last_audio_recovery_at_ms >= AUDIO_RECOVERY_COOLDOWN_MS)
                                    {
                                        last_audio_recovery_at_ms = wall_ms;
                                        tracing::warn!(
                                            "Camera #{} ({}) tự động kết nối lại RTSP tại biên keyframe sau {}ms mất âm thanh để khôi phục track audio",
                                            cfg.camera_id,
                                            cfg.writer_cam.stream_type,
                                            wall_ms - last_audio_rx_ms
                                        );
                                        break;
                                    }
                                }
                                Ok(None) => {
                                    if cfg.enable_storage {
                                        event_bus.publish(SystemEvent::CameraSignalLost {
                                            camera_id: cfg.camera_id,
                                            reason: "Luồng RTSP kết thúc (EOF)".into(),
                                        });
                                    }
                                    break;
                                }
                                Err(err) => {
                                    if cfg.enable_storage {
                                        event_bus.publish(SystemEvent::CameraSignalLost {
                                            camera_id: cfg.camera_id,
                                            reason: err.to_string(),
                                        });
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
                if cfg.enable_storage {
                    cfg.sub_coord.primary_online.store(false, Ordering::Relaxed);
                    cfg.bitstream_motion.reset_camera(cfg.camera_id);
                }
                if let Ok(mut ring) = prerecord.lock() {
                    ring.clear();
                }
                if let Some(ref worker) = io_worker {
                    worker.flush_and_close().await;
                    active_segment_id.store(-1, Ordering::Relaxed);
                }
                source.disconnect().await;
            }
            Err(err) => {
                if cfg.enable_storage {
                    cfg.sub_coord.primary_online.store(false, Ordering::Relaxed);
                    cfg.bitstream_motion.reset_camera(cfg.camera_id);
                }
                let compact = compact_rtsp_error(&err.to_string());
                if attempt == 0 || attempt.is_multiple_of(10) {
                    tracing::warn!(
                        "Camera #{} RTSP connect failed (attempt {}): {}",
                        cfg.camera_id,
                        attempt + 1,
                        compact
                    );
                } else {
                    tracing::debug!(
                        "Camera #{} RTSP retry (attempt {}): {}",
                        cfg.camera_id,
                        attempt + 1,
                        compact
                    );
                }
                if cfg.enable_storage {
                    event_bus.publish(SystemEvent::CameraSignalLost {
                        camera_id: cfg.camera_id,
                        reason: compact,
                    });
                } else {
                    if live_viewers.load(Ordering::Relaxed) == 0 {
                        break;
                    }
                    if attempt >= 1 && cfg.sub_coord.primary_online.load(Ordering::Relaxed) {
                        cfg.sub_coord.sub_unavailable_until_ms.store(
                            unix_now_ms() + SUB_UNAVAILABLE_COOLDOWN_MS,
                            Ordering::Relaxed,
                        );
                        tracing::warn!(
                            "Camera #{}: luồng phụ sub từ chối kết nối khi luồng chính đang hoạt động (camera đơn phiên) — chuyển tạm LiveView sang dùng chung luồng chính trong 10 phút",
                            cfg.camera_id
                        );
                        break;
                    }
                }
            }
        }

        if !cfg.enable_storage
            && live_viewers.load(Ordering::Relaxed) == 0
            && unix_now_ms() - last_viewer_at_ms.load(Ordering::Relaxed) > SUB_IDLE_REAP_MS
        {
            break;
        }

        update_status(
            &writer,
            &latest_stats,
            &event_bus,
            cfg.camera_id,
            "error",
            None,
            cfg.enable_storage,
        );
        let delay = reconnect_backoff_duration(attempt, cfg.camera_id);
        attempt = attempt.saturating_add(1);
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = stop_rx.changed() => break,
        }
    }

    if let Some(mut worker) = io_worker.take() {
        worker.shutdown().await;
        active_segment_id.store(-1, Ordering::Relaxed);
    }
    update_status(
        &writer,
        &latest_stats,
        &event_bus,
        cfg.camera_id,
        "offline",
        None,
        cfg.enable_storage,
    );
}

pub fn plan_event_trigger_dispatch(
    trigger_until_ms: i64,
    pkt_wall_clock_ms: i64,
    record_mode: &str,
    has_active_segment: bool,
    last_sent_trigger_until_ms: i64,
    prerecord_flushed_for_trigger_ms: i64,
) -> Option<bool> {
    if trigger_until_ms <= 0 {
        return None;
    }
    let attach_prerecord = record_mode == "events_only"
        && pkt_wall_clock_ms <= trigger_until_ms
        && !has_active_segment
        && prerecord_flushed_for_trigger_ms < trigger_until_ms;
    if trigger_until_ms > last_sent_trigger_until_ms || attach_prerecord {
        Some(attach_prerecord)
    } else {
        None
    }
}

fn compact_rtsp_error(raw: &str) -> String {
    let redacted = redact_url_credentials(raw);
    let first = redacted
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("RTSP connection failed");
    const MAX_LEN: usize = 160;
    if first.len() <= MAX_LEN {
        first.to_string()
    } else {
        let truncated: String = first.chars().take(MAX_LEN).collect();
        format!("{truncated}...")
    }
}

fn update_status(
    writer: &DbBatchWriter,
    stats: &Mutex<CameraRuntimeStats>,
    event_bus: &EventBus,
    camera_id: i64,
    status: &str,
    codec: Option<&StreamCodecInfo>,
    persist_db: bool,
) {
    let snapshot = if let Ok(mut g) = stats.lock() {
        g.status = status.to_string();
        if let Some(c) = codec {
            g.video_codec = Some(c.video_codec.as_str().to_string());
            g.audio_codec = c.audio_codec.as_ref().map(|a| a.as_str().to_string());
            g.width = c.width;
            g.height = c.height;
            g.fps = c.fps;
        }
        Some((
            g.status.clone(),
            g.video_codec.clone(),
            g.audio_codec.clone(),
            g.width,
            g.height,
            g.fps,
            g.bitrate_bps,
        ))
    } else {
        None
    };
    if persist_db {
        let st = status.to_string();
        writer.enqueue_batch(move |conn| {
            conn.execute(
                "UPDATE cameras SET status = ?1 WHERE id = ?2",
                params![st, camera_id],
            )?;
            Ok(())
        });
        if let Some((st, video_codec, audio_codec, width, height, fps, bitrate_bps)) = snapshot {
            event_bus.publish(SystemEvent::CameraStatusChanged {
                camera_id,
                status: st,
                video_codec,
                audio_codec,
                width,
                height,
                fps,
                bitrate_bps,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use bytes::Bytes;

    use super::{MediaHub, reconnect_backoff_duration};
    use crate::modules::ingest::media_packet::{
        MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
    };

    #[tokio::test]
    async fn media_hub_fans_out_one_source_to_many_concurrent_viewers() {
        let codec = StreamCodecInfo {
            video_codec: VideoCodecType::H264,
            width: 1280,
            height: 720,
            fps: 25,
            video_sample_entry: Vec::new(),
            pixel_aspect_ratio: None,
            param_fingerprint: b"m2-fanout-h264".to_vec(),
            audio_codec: None,
            audio_sample_rate: 0,
            audio_channels: 0,
            audio_sample_entry: None,
        };
        let (hub, tx) = MediaHub::start_synthetic(101, codec.clone(), Vec::new());

        let mut rxs = Vec::new();
        let mut guards = Vec::new();
        for _ in 0..4 {
            rxs.push(hub.subscribe());
            guards.push(hub.acquire_viewer());
        }
        assert_eq!(hub.viewer_count(), 4);

        let codec_arc = Arc::new(codec);
        for seq in 0..5i64 {
            let pkt = Arc::new(MediaPacket {
                track: PacketTrack::Video,
                data: Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]),
                pts_90k: seq * 3_600,
                dts_90k: seq * 3_600,
                duration_90k: 3_600,
                wall_clock_ms: 1_797_000_000_000 + seq * 40,
                is_keyframe: seq == 0,
                codec_info: Some(codec_arc.clone()),
                session_epoch: 1,
                rtp_loss: 0,
            });
            assert_eq!(tx.send(pkt).unwrap(), 4);
        }

        for rx in &mut rxs {
            for seq in 0..5i64 {
                let got = rx.recv().await.unwrap();
                assert_eq!(got.pts_90k, seq * 3_600);
            }
        }

        guards.pop();
        assert_eq!(hub.viewer_count(), 3);
        drop(guards);
        assert_eq!(hub.viewer_count(), 0);

        hub.stop_with_timeout(Duration::from_secs(1)).await;
    }

    #[test]
    fn reconnect_backoff_grows_bounded_with_jitter() {
        let d0 = reconnect_backoff_duration(0, 1);
        let d2 = reconnect_backoff_duration(2, 1);
        let d20 = reconnect_backoff_duration(20, 1);
        assert!(d0 >= Duration::from_secs(1) && d0 <= Duration::from_millis(1500));
        assert!(d2 >= Duration::from_secs(4) && d2 <= Duration::from_millis(4500));
        assert!(d20 >= Duration::from_secs(30) && d20 <= Duration::from_millis(30_500));
    }
}
