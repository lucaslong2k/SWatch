use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(super) const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// Bounded writer outputting `tracing` logs into `<data_dir>/swatch.log` (rotated at 5 MiB)
/// and optionally mirroring to `stdout`.
pub struct BoundedFileLogWriter {
    log_path: PathBuf,
    backup_path: PathBuf,
    echo_stdout: bool,
    inner: Mutex<Option<File>>,
}

impl BoundedFileLogWriter {
    pub fn new(data_dir: &Path, echo_stdout: bool) -> Self {
        let _ = fs::create_dir_all(data_dir);
        let log_path = data_dir.join("swatch.log");
        let backup_path = data_dir.join("swatch.log.1");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .ok();
        Self {
            log_path,
            backup_path,
            echo_stdout,
            inner: Mutex::new(file),
        }
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    fn rotate_if_needed(&self, guard: &mut Option<File>) {
        let size = fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        if size < MAX_LOG_FILE_BYTES {
            return;
        }
        *guard = None;
        let _ = fs::remove_file(&self.backup_path);
        let _ = fs::rename(&self.log_path, &self.backup_path);
        *guard = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
            .ok();
    }

    pub fn write_bytes(&self, buf: &[u8]) -> io::Result<()> {
        if self.echo_stdout {
            let mut out = io::stdout().lock();
            let _ = out.write_all(buf);
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.rotate_if_needed(&mut guard);
        if let Some(ref mut file) = *guard {
            let _ = file.write_all(buf);
        }
        Ok(())
    }
}

pub struct RotatingLogGuard {
    shared: Arc<BoundedFileLogWriter>,
}

impl Write for RotatingLogGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.shared.write_bytes(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.shared.echo_stdout {
            let _ = io::stdout().flush();
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct RotatingFileMakeWriter {
    shared: Arc<BoundedFileLogWriter>,
}

impl RotatingFileMakeWriter {
    pub fn new(data_dir: &Path, echo_stdout: bool) -> Self {
        Self {
            shared: Arc::new(BoundedFileLogWriter::new(data_dir, echo_stdout)),
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for RotatingFileMakeWriter {
    type Writer = RotatingLogGuard;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingLogGuard {
            shared: self.shared.clone(),
        }
    }
}
