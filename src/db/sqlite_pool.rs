use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use crate::utils::api_response::AppError;

use super::schema_migrator::migrate_all;

const LOW_RAM_THRESHOLD_MB: u64 = 1024;
const LOW_RAM_READERS: usize = 2;
const LOW_RAM_CACHE_KIB: i32 = -2000;
const HIGH_RAM_READERS: usize = 4;
const HIGH_RAM_CACHE_KIB: i32 = -8000;

pub fn select_pool_tier_for_ram_mb(ram_total_mb: u64) -> (usize, i32) {
    if ram_total_mb > 0 && ram_total_mb <= LOW_RAM_THRESHOLD_MB {
        (LOW_RAM_READERS, LOW_RAM_CACHE_KIB)
    } else {
        (HIGH_RAM_READERS, HIGH_RAM_CACHE_KIB)
    }
}

pub struct SqlitePool {
    db_path: PathBuf,
    readers: Vec<std::sync::Mutex<Connection>>,
    cache_size_kib: i32,
    read_only: bool,
    next_idx: portable_atomic::AtomicUsize,
}

impl SqlitePool {
    pub fn open(data_dir: &Path) -> Result<Self, AppError> {
        let ram_total_mb = crate::config::hardware_profile::HardwareProfile::cached().ram_total_mb;
        Self::open_with_ram_mb(data_dir, ram_total_mb)
    }

    pub fn open_with_ram_mb(data_dir: &Path, ram_total_mb: u64) -> Result<Self, AppError> {
        fs::create_dir_all(data_dir)
            .map_err(|e| AppError::Internal(format!("Không tạo được thư mục dữ liệu: {e}")))?;
        let db_path = data_dir.join("swatch.db");
        let (reader_count, cache_size_kib) = select_pool_tier_for_ram_mb(ram_total_mb);

        let init_conn = open_rw_connection(&db_path, cache_size_kib)?;
        migrate_all(&init_conn)?;
        drop(init_conn);

        let mut readers = Vec::with_capacity(reader_count);
        for _ in 0..reader_count {
            readers.push(std::sync::Mutex::new(open_ro_connection(
                &db_path,
                cache_size_kib,
            )?));
        }

        Ok(Self {
            db_path,
            readers,
            cache_size_kib,
            read_only: false,
            next_idx: portable_atomic::AtomicUsize::new(0),
        })
    }

    pub fn open_readonly(data_dir: &Path) -> Result<Self, AppError> {
        let db_path = data_dir.join("swatch.db");
        if !db_path.is_file() {
            return Err(AppError::NotFound(format!(
                "Cơ sở dữ liệu chưa được khởi tạo: {}",
                db_path.display()
            )));
        }
        let (_, cache_size_kib) = select_pool_tier_for_ram_mb(
            crate::config::hardware_profile::HardwareProfile::cached().ram_total_mb,
        );
        let reader = open_ro_probe_or_immutable(&db_path, cache_size_kib)?;
        reader.execute_batch("PRAGMA query_only = ON;")?;
        Ok(Self {
            db_path,
            readers: vec![std::sync::Mutex::new(reader)],
            cache_size_kib,
            read_only: true,
            next_idx: portable_atomic::AtomicUsize::new(0),
        })
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn reader_count(&self) -> usize {
        self.readers.len()
    }

    pub fn cache_size_kib(&self) -> i32 {
        self.cache_size_kib
    }

    pub fn read<F, T>(&self, f: F) -> Result<T, AppError>
    where
        F: FnOnce(&Connection) -> Result<T, AppError>,
    {
        let idx = self
            .next_idx
            .fetch_add(1, portable_atomic::Ordering::Relaxed)
            % self.readers.len();
        let guard = self.readers[idx]
            .lock()
            .map_err(|_| AppError::Internal("Khóa reader pool bị hỏng".into()))?;
        f(&guard)
    }

    pub fn open_writer_conn(&self) -> Result<Connection, AppError> {
        if self.read_only {
            return Err(AppError::Internal(
                "Kết nối chỉ-đọc không được phép mở kết nối ghi".into(),
            ));
        }
        open_rw_connection(&self.db_path, self.cache_size_kib)
    }

    pub fn checkpoint_truncate(&self) -> Result<(), AppError> {
        let conn = open_rw_connection(&self.db_path, self.cache_size_kib)?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(AppError::from)?;
        Ok(())
    }
}

pub fn apply_wal_pragmas_with_cache(
    conn: &Connection,
    cache_size_kib: i32,
) -> Result<(), AppError> {
    conn.busy_timeout(Duration::from_millis(10_000))?;
    conn.execute_batch(&format!(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = {cache_size_kib};
         PRAGMA wal_autocheckpoint = 500;
         PRAGMA journal_size_limit = 4194304;
         PRAGMA foreign_keys = ON;"
    ))?;
    Ok(())
}

pub fn apply_wal_pragmas(conn: &Connection) -> Result<(), AppError> {
    apply_wal_pragmas_with_cache(conn, HIGH_RAM_CACHE_KIB)
}

fn open_rw_connection(path: &Path, cache_size_kib: i32) -> Result<Connection, AppError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    apply_wal_pragmas_with_cache(&conn, cache_size_kib)?;
    Ok(conn)
}

fn open_ro_connection(path: &Path, cache_size_kib: i32) -> Result<Connection, AppError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(Duration::from_millis(10_000))?;
    conn.execute_batch(&format!(
        "PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = {cache_size_kib};
         PRAGMA foreign_keys = ON;"
    ))?;
    Ok(conn)
}

fn open_ro_probe_or_immutable(path: &Path, cache_size_kib: i32) -> Result<Connection, AppError> {
    if let Ok(conn) = open_ro_connection(path, cache_size_kib)
        && conn
            .query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })
            .is_ok()
    {
        return Ok(conn);
    }
    let encoded = path
        .to_string_lossy()
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(format!("file:{encoded}?immutable=1"), flags)?;
    conn.busy_timeout(Duration::from_millis(10_000))?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::{SqlitePool, select_pool_tier_for_ram_mb};

    #[test]
    fn sqlite_pool_low_ram_tier_and_wal_autocheckpoint() {
        assert_eq!(select_pool_tier_for_ram_mb(956), (2, -2000));
        assert_eq!(select_pool_tier_for_ram_mb(1024), (2, -2000));
        assert_eq!(select_pool_tier_for_ram_mb(2048), (4, -8000));

        let dir = TempDir::new().unwrap();
        let pool = SqlitePool::open_with_ram_mb(dir.path(), 956).unwrap();
        assert_eq!(pool.reader_count(), 2);
        assert_eq!(pool.cache_size_kib(), -2000);

        let writer_conn = pool.open_writer_conn().unwrap();
        let checkpoint: i64 = writer_conn
            .query_row("PRAGMA wal_autocheckpoint;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(checkpoint, 500);
        drop(writer_conn);

        let ro_pool = SqlitePool::open_readonly(dir.path()).unwrap();
        assert!(ro_pool.is_read_only());
        let ro_res = ro_pool.read(|conn| {
            conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })
            .map_err(Into::into)
        });
        assert!(ro_res.is_ok());
    }
}
