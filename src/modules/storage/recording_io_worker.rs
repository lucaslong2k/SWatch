use std::sync::Arc;
use std::time::Duration;

use portable_atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot};

use crate::modules::ingest::media_packet::{MediaPacket, PacketTrack};
use crate::utils::time_formatter::unix_now_ms;

use super::micro_fmp4_writer::MicroFmp4Writer;

pub const DEFAULT_RECORDING_QUEUE_CAPACITY: usize = 256;

const FLUSH_TIMEOUT_SECS: u64 = 5;

pub enum RecordingIoCommand {
    WritePacket(Arc<MediaPacket>),
    TriggerEvent {
        until_ms: i64,
        prerecord: Vec<Arc<MediaPacket>>,
    },
    FlushAndClose {
        ack: oneshot::Sender<()>,
    },
    Shutdown {
        ack: oneshot::Sender<()>,
    },
}

pub struct RecordingIoShared {
    active_segment_id: AtomicI64,
    safety_paused: AtomicBool,
    dropped_packets: AtomicU64,
    trigger_events_received: AtomicU64,
    needs_keyframe_resync: AtomicBool,
    pub last_disk_write_ms: AtomicI64,
    pub started_at_ms: AtomicI64,
}

impl RecordingIoShared {
    pub fn new_with_timestamps(
        started_at_ms: i64,
        last_disk_write_ms: i64,
        safety_paused: bool,
    ) -> Self {
        Self {
            active_segment_id: AtomicI64::new(-1),
            safety_paused: AtomicBool::new(safety_paused),
            dropped_packets: AtomicU64::new(0),
            trigger_events_received: AtomicU64::new(0),
            needs_keyframe_resync: AtomicBool::new(false),
            last_disk_write_ms: AtomicI64::new(last_disk_write_ms),
            started_at_ms: AtomicI64::new(started_at_ms),
        }
    }

    pub fn is_safety_paused(&self) -> bool {
        self.safety_paused.load(Ordering::Relaxed)
    }

    pub fn last_disk_write_ms(&self) -> i64 {
        self.last_disk_write_ms.load(Ordering::Relaxed)
    }

    pub fn started_at_ms(&self) -> i64 {
        self.started_at_ms.load(Ordering::Relaxed)
    }
}

pub struct RecordingIoWorker {
    camera_id: i64,
    tx: mpsc::Sender<RecordingIoCommand>,
    shared: Arc<RecordingIoShared>,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl RecordingIoWorker {
    pub fn start(writer: MicroFmp4Writer, capacity: usize) -> Self {
        Self::start_with_delay_for_test(writer, capacity, None)
    }

    pub fn start_with_delay_for_test(
        mut writer: MicroFmp4Writer,
        capacity: usize,
        per_write_delay: Option<Duration>,
    ) -> Self {
        let camera_id = writer.camera_id();
        let cap = capacity.max(1);
        let (tx, mut rx) = mpsc::channel::<RecordingIoCommand>(cap);
        let shared = Arc::new(RecordingIoShared::new_with_timestamps(
            unix_now_ms(),
            writer.last_disk_write_ms(),
            writer.is_safety_paused(),
        ));
        writer.attach_shared(shared.clone());
        let shared_bg = shared.clone();
        let thread_name = format!("swatch-rec-{camera_id}");

        let builder = std::thread::Builder::new().name(thread_name);
        let run_loop = move || {
            let sync_state = |w: &MicroFmp4Writer, st: &RecordingIoShared| {
                st.active_segment_id
                    .store(w.active_segment_id().unwrap_or(-1), Ordering::Relaxed);
                st.safety_paused
                    .store(w.is_safety_paused(), Ordering::Relaxed);
            };

            while let Some(cmd) = rx.blocking_recv() {
                match cmd {
                    RecordingIoCommand::WritePacket(pkt) => {
                        if let Some(delay) = per_write_delay {
                            std::thread::sleep(delay);
                        }
                        if shared_bg.needs_keyframe_resync.load(Ordering::Acquire) {
                            writer.discard_incomplete_gop();
                            if pkt.track == PacketTrack::Video && pkt.is_keyframe {
                                shared_bg
                                    .needs_keyframe_resync
                                    .store(false, Ordering::Release);
                            } else {
                                continue;
                            }
                        }
                        if let Err(err) = writer.write_packet(&pkt) {
                            tracing::error!("Camera #{camera_id} write_packet error: {err}");
                        }
                        sync_state(&writer, &shared_bg);
                    }
                    RecordingIoCommand::TriggerEvent {
                        until_ms,
                        prerecord,
                    } => {
                        shared_bg
                            .trigger_events_received
                            .fetch_add(1, Ordering::Relaxed);
                        writer.set_event_trigger_until(until_ms);
                        if writer.record_mode() == "events_only"
                            && !writer.has_active_segment()
                            && !prerecord.is_empty()
                        {
                            shared_bg
                                .needs_keyframe_resync
                                .store(false, Ordering::Release);
                            if let Err(err) = writer.write_prerecord_packets(&prerecord, until_ms) {
                                tracing::error!("Camera #{camera_id} prerecord flush error: {err}");
                            }
                        }
                        sync_state(&writer, &shared_bg);
                    }
                    RecordingIoCommand::FlushAndClose { ack } => {
                        if let Err(err) = writer.flush_and_close() {
                            tracing::error!("Camera #{camera_id} flush_and_close error: {err}");
                        }
                        sync_state(&writer, &shared_bg);
                        let _ = ack.send(());
                    }
                    RecordingIoCommand::Shutdown { ack } => {
                        if let Err(err) = writer.flush_and_close() {
                            tracing::error!("Camera #{camera_id} shutdown flush error: {err}");
                        }
                        sync_state(&writer, &shared_bg);
                        let _ = ack.send(());
                        return;
                    }
                }
            }

            let _ = writer.flush_and_close();
            sync_state(&writer, &shared_bg);
        };

        let join_handle = match builder.spawn(run_loop) {
            Ok(h) => Some(h),
            Err(err) => {
                tracing::error!(
                    "Camera #{camera_id} không thể tạo luồng ghi đĩa chuyên biệt: {err}"
                );
                None
            }
        };

        Self {
            camera_id,
            tx,
            shared,
            join_handle,
        }
    }

    pub fn try_enqueue_packet(&self, pkt: Arc<MediaPacket>) -> bool {
        match self.tx.try_send(RecordingIoCommand::WritePacket(pkt)) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(RecordingIoCommand::WritePacket(dropped))) => {
                if dropped.track == PacketTrack::Video {
                    self.shared
                        .needs_keyframe_resync
                        .store(true, Ordering::Release);
                }
                let total = self.shared.dropped_packets.fetch_add(1, Ordering::Relaxed) + 1;
                if total == 1 || total.is_multiple_of(100) {
                    tracing::warn!(
                        "Camera #{} hàng đợi ghi đĩa đầy (ổ đĩa chậm) — đã giảm tải {} gói để bảo vệ Live View/RTSP",
                        self.camera_id,
                        total
                    );
                }
                false
            }
            Err(_) => false,
        }
    }

    pub fn try_trigger_event(&self, until_ms: i64, prerecord: Vec<Arc<MediaPacket>>) -> bool {
        self.tx
            .try_send(RecordingIoCommand::TriggerEvent {
                until_ms,
                prerecord,
            })
            .is_ok()
    }

    pub fn active_segment_id(&self) -> Option<i64> {
        let id = self.shared.active_segment_id.load(Ordering::Relaxed);
        if id > 0 { Some(id) } else { None }
    }

    pub fn is_safety_paused(&self) -> bool {
        self.shared.safety_paused.load(Ordering::Relaxed)
    }

    pub fn dropped_packets(&self) -> u64 {
        self.shared.dropped_packets.load(Ordering::Relaxed)
    }

    pub fn trigger_events_received(&self) -> u64 {
        self.shared.trigger_events_received.load(Ordering::Relaxed)
    }

    pub fn shared(&self) -> Arc<RecordingIoShared> {
        self.shared.clone()
    }

    pub fn last_disk_write_ms(&self) -> i64 {
        self.shared.last_disk_write_ms()
    }

    pub fn started_at_ms(&self) -> i64 {
        self.shared.started_at_ms()
    }

    pub async fn flush_and_close(&self) {
        let (ack_tx, ack_rx) = oneshot::channel();
        let send_fut = self
            .tx
            .send(RecordingIoCommand::FlushAndClose { ack: ack_tx });
        if tokio::time::timeout(Duration::from_secs(FLUSH_TIMEOUT_SECS), send_fut)
            .await
            .is_ok_and(|res| res.is_ok())
        {
            let _ = tokio::time::timeout(Duration::from_secs(FLUSH_TIMEOUT_SECS), ack_rx).await;
        }
    }

    pub async fn shutdown(&mut self) {
        let (ack_tx, ack_rx) = oneshot::channel();
        let send_fut = self.tx.send(RecordingIoCommand::Shutdown { ack: ack_tx });
        if tokio::time::timeout(Duration::from_secs(FLUSH_TIMEOUT_SECS), send_fut)
            .await
            .is_ok_and(|res| res.is_ok())
        {
            let _ = tokio::time::timeout(Duration::from_secs(FLUSH_TIMEOUT_SECS), ack_rx).await;
        }
        if let Some(handle) = self.join_handle.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
    }
}
