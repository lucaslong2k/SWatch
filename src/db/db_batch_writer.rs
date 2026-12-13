use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender, SyncSender};
use std::time::{Duration, Instant};

use portable_atomic::{AtomicU64, AtomicUsize, Ordering};
use rusqlite::Connection;
use tokio::sync::oneshot;

use crate::utils::api_response::AppError;

const BATCH_FLUSH_INTERVAL: Duration = Duration::from_millis(500);
const BATCH_MAX_ITEMS: usize = 64;
const MAX_PENDING_BATCH_OPS: usize = 4_096;

type BatchFn = Box<dyn FnOnce(&Connection) -> rusqlite::Result<()> + Send>;
type ImmediateFn = Box<dyn FnOnce(&Connection) -> Result<(), AppError> + Send>;

enum ImmediateReply {
    Async(oneshot::Sender<Result<(), AppError>>),
    Sync(SyncSender<Result<(), AppError>>),
}

impl ImmediateReply {
    fn send(self, val: Result<(), AppError>) {
        match self {
            ImmediateReply::Async(tx) => {
                let _ = tx.send(val);
            }
            ImmediateReply::Sync(tx) => {
                let _ = tx.send(val);
            }
        }
    }
}

enum WriteCommand {
    Batched(BatchFn),
    Immediate {
        op: ImmediateFn,
        reply: ImmediateReply,
    },
    Ping(oneshot::Sender<()>),
    Shutdown(oneshot::Sender<()>),
}

#[derive(Clone)]
pub struct DbBatchWriter {
    tx: Sender<WriteCommand>,
    pending_batches: Arc<AtomicUsize>,
    dropped_batches: Arc<AtomicU64>,
}

impl DbBatchWriter {
    pub fn start(conn: Connection) -> Self {
        let (tx, rx) = mpsc::channel::<WriteCommand>();
        let pending_batches = Arc::new(AtomicUsize::new(0));
        let pending_bg = pending_batches.clone();
        std::thread::Builder::new()
            .name("swatch-db-writer".to_string())
            .spawn(move || run_writer_loop(conn, rx, pending_bg))
            .expect("spawn swatch-db-writer thread");
        Self {
            tx,
            pending_batches,
            dropped_batches: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn enqueue_batch<F>(&self, op: F)
    where
        F: FnOnce(&Connection) -> rusqlite::Result<()> + Send + 'static,
    {
        let cur = self.pending_batches.load(Ordering::Relaxed);
        if cur >= MAX_PENDING_BATCH_OPS {
            let dropped = self.dropped_batches.fetch_add(1, Ordering::Relaxed) + 1;
            if dropped == 1 || dropped.is_multiple_of(250) {
                tracing::warn!(
                    "DbBatchWriter hàng đợi đạt trần {} tác vụ — bỏ qua {} tác vụ batch phụ để bảo vệ RAM",
                    MAX_PENDING_BATCH_OPS,
                    dropped
                );
            }
            return;
        }
        self.pending_batches.fetch_add(1, Ordering::Relaxed);
        if let Err(err) = self.tx.send(WriteCommand::Batched(Box::new(op))) {
            self.pending_batches.fetch_sub(1, Ordering::Relaxed);
            tracing::warn!("DbBatchWriter enqueue_batch failed: {err}");
        }
    }

    pub async fn exec_immediate<F, T>(&self, op: F) -> Result<T, AppError>
    where
        F: FnOnce(&Connection) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        let (res_tx, res_rx) = oneshot::channel::<Result<T, AppError>>();
        let (ack_tx, ack_rx) = oneshot::channel::<Result<(), AppError>>();
        let wrapped: ImmediateFn = Box::new(move |conn| {
            let outcome = op(conn);
            let _ = res_tx.send(outcome);
            Ok(())
        });
        self.tx
            .send(WriteCommand::Immediate {
                op: wrapped,
                reply: ImmediateReply::Async(ack_tx),
            })
            .map_err(|_| AppError::Internal("DbBatchWriter không khả dụng".into()))?;

        ack_rx
            .await
            .map_err(|_| AppError::Internal("DbBatchWriter bị đóng đột ngột".into()))??;
        res_rx
            .await
            .map_err(|_| AppError::Internal("Không nhận được kết quả ghi DB".into()))?
    }

    pub fn exec_blocking<F, T>(&self, op: F) -> Result<T, AppError>
    where
        F: FnOnce(&Connection) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        let (res_tx, res_rx) = mpsc::sync_channel::<Result<T, AppError>>(1);
        let (ack_tx, ack_rx) = mpsc::sync_channel::<Result<(), AppError>>(1);
        let wrapped: ImmediateFn = Box::new(move |conn| {
            let outcome = op(conn);
            let _ = res_tx.send(outcome);
            Ok(())
        });
        self.tx
            .send(WriteCommand::Immediate {
                op: wrapped,
                reply: ImmediateReply::Sync(ack_tx),
            })
            .map_err(|_| AppError::Internal("DbBatchWriter không khả dụng".into()))?;
        ack_rx
            .recv()
            .map_err(|_| AppError::Internal("DbBatchWriter bị đóng đột ngột".into()))??;
        res_rx
            .recv()
            .map_err(|_| AppError::Internal("Không nhận được kết quả ghi DB".into()))?
    }

    pub async fn ping(&self, timeout: Duration) -> bool {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(WriteCommand::Ping(tx)).is_err() {
            return false;
        }
        tokio::time::timeout(timeout, rx)
            .await
            .is_ok_and(|r| r.is_ok())
    }

    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(WriteCommand::Shutdown(tx)).is_ok() {
            let _ = rx.await;
        }
    }
}

fn flush_batch(conn: &Connection, batch: &mut Vec<BatchFn>, pending_batches: &AtomicUsize) {
    if batch.is_empty() {
        return;
    }
    let ops = std::mem::take(batch);
    let count = ops.len();
    pending_batches.fetch_sub(count, Ordering::Relaxed);
    if let Err(err) = conn.execute_batch("BEGIN IMMEDIATE;") {
        tracing::error!("DbBatchWriter BEGIN IMMEDIATE failed: {err}");
        return;
    }
    for op in ops {
        if let Err(err) = op(conn) {
            tracing::warn!("DbBatchWriter batch op error: {err}");
        }
    }
    if let Err(err) = conn.execute_batch("COMMIT;") {
        tracing::error!("DbBatchWriter COMMIT failed: {err}");
        let _ = conn.execute_batch("ROLLBACK;");
    }
}

fn run_immediate(conn: &Connection, op: ImmediateFn) -> Result<(), AppError> {
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    match op(conn) {
        Ok(()) => {
            conn.execute_batch("COMMIT;")?;
            Ok(())
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(err)
        }
    }
}

fn run_writer_loop(
    conn: Connection,
    rx: mpsc::Receiver<WriteCommand>,
    pending_batches: Arc<AtomicUsize>,
) {
    let mut pending: Vec<BatchFn> = Vec::with_capacity(BATCH_MAX_ITEMS);
    let mut last_flush = Instant::now();

    loop {
        let wait = if pending.is_empty() {
            BATCH_FLUSH_INTERVAL
        } else {
            BATCH_FLUSH_INTERVAL.saturating_sub(last_flush.elapsed())
        };

        match rx.recv_timeout(wait) {
            Ok(WriteCommand::Batched(op)) => {
                pending.push(op);
                if pending.len() >= BATCH_MAX_ITEMS || last_flush.elapsed() >= BATCH_FLUSH_INTERVAL
                {
                    flush_batch(&conn, &mut pending, &pending_batches);
                    last_flush = Instant::now();
                }
            }
            Ok(WriteCommand::Immediate { op, reply }) => {
                flush_batch(&conn, &mut pending, &pending_batches);
                last_flush = Instant::now();
                let res = run_immediate(&conn, op);
                reply.send(res);
            }
            Ok(WriteCommand::Ping(done)) => {
                let _ = done.send(());
            }
            Ok(WriteCommand::Shutdown(done)) => {
                flush_batch(&conn, &mut pending, &pending_batches);
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
                drop(conn);
                let _ = done.send(());
                return;
            }
            Err(RecvTimeoutError::Timeout) => {
                if !pending.is_empty() {
                    flush_batch(&conn, &mut pending, &pending_batches);
                    last_flush = Instant::now();
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                flush_batch(&conn, &mut pending, &pending_batches);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::params;
    use tempfile::TempDir;

    use super::DbBatchWriter;
    use crate::db::sqlite_pool::SqlitePool;

    #[tokio::test]
    async fn db_batch_writer_batches_and_flushes_cleanly() {
        let dir = TempDir::new().unwrap();
        let pool = SqlitePool::open_with_ram_mb(dir.path(), 956).unwrap();
        let writer = DbBatchWriter::start(pool.open_writer_conn().unwrap());

        for i in 0..10i64 {
            writer.enqueue_batch(move |conn| {
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) VALUES(?1, ?2, 'string', ?3)",
                    params![format!("k_{i}"), format!("v_{i}"), i],
                )?;
                Ok(())
            });
        }
        let count: i64 = writer
            .exec_immediate(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM settings WHERE key LIKE 'k_%'",
                    [],
                    |r| r.get(0),
                )
                .map_err(Into::into)
            })
            .await
            .unwrap();
        assert_eq!(count, 10);
        writer.shutdown().await;
    }
}
