use std::collections::HashMap;
use std::path::{Path, PathBuf};

use http::{Method, StatusCode};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use crate::config::app_config::bootstrap_system;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::modules::storage::storage_grant::{
    build_storage_grant_command, ensure_volume_writable, execute_storage_grant, test_dir_writable,
};
use crate::modules::storage::storage_pool::check_volume_health;
use crate::utils::api_response::AppError;
use crate::utils::cli_table::format_table;
use crate::utils::path_validator::validate_storage_grant_path;
use crate::utils::time_formatter::unix_now_ms;

use super::cli_json_output::{render_json, render_json_list};
use super::cli_local_daemon_client::{daemon_message, try_local_daemon_json};
use super::cli_offline_write_guard::open_offline_write_session;
use super::cli_outcome::CliOutput;
use super::cli_readonly_db::open_readonly_pool;
use super::cli_runner::sync_sqlite_ownership_to_dir;
use super::install_manifest::InstallManifest;

#[derive(Debug, Clone, Serialize)]
pub struct CliStorageRow {
    pub id: i64,
    pub name: String,
    pub mount_path: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub min_free_percent: f64,
    pub is_default: bool,
    pub status: String,
    pub safety_paused: bool,
    pub segment_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliStorageAddArgs {
    pub path: String,
    pub name: Option<String>,
    pub set_default: bool,
    pub apply_cameras: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CliStorageAddOutcome {
    pub id: i64,
    pub name: String,
    pub mount_path: String,
    pub is_default: bool,
    pub cameras_migrated: usize,
    pub daemon_synced: bool,
    pub permission_granted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CliStorageSetDefaultOutcome {
    pub id: i64,
    pub name: String,
    pub mount_path: String,
    pub cameras_migrated: usize,
    pub daemon_synced: bool,
}

pub fn format_gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
}

pub fn query_storage_rows(data_dir: &Path) -> Result<Vec<CliStorageRow>, AppError> {
    let pool = open_readonly_pool(data_dir)?;
    let (db_uuid, raw_vols, seg_counts) = pool.read(|conn| {
        let db_uuid: String = conn
            .query_row("SELECT value FROM settings WHERE key = 'db_uuid'", [], |r| {
                r.get(0)
            })
            .optional()?
            .unwrap_or_default();

        let mut v_stmt = conn.prepare(
            "SELECT id, name, uuid, mount_path, min_free_percent, reserved_free_bytes, status, is_default \
             FROM storage_volumes ORDER BY is_default DESC, id ASC",
        )?;
        let vols = v_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, f64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)? != 0,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut s_stmt = conn.prepare(
            "SELECT volume_id, COUNT(*) FROM recording_segments GROUP BY volume_id",
        )?;
        let mut counts = HashMap::new();
        for pair in s_stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
            let (vid, cnt) = pair?;
            counts.insert(vid, cnt);
        }
        Ok((db_uuid, vols, counts))
    })?;

    let mut rows = Vec::with_capacity(raw_vols.len());
    for (id, name, uuid, mount_path, floor_pct, reserved_bytes, db_status, is_default) in raw_vols {
        let health = check_volume_health(
            Path::new(&mount_path),
            &uuid,
            &db_uuid,
            floor_pct,
            reserved_bytes.max(0) as u64,
        )
        .ok();
        let (total_bytes, free_bytes, safety_paused, status) = match health {
            Some(h) => {
                let st = if !h.mount_accessible || !h.meta_valid {
                    "offline".to_string()
                } else if h.safety_floor_reached || db_status == "full_paused" {
                    "safety_paused".to_string()
                } else {
                    "healthy".to_string()
                };
                (
                    h.disk.total_bytes,
                    h.disk.free_bytes,
                    h.safety_floor_reached || db_status == "full_paused",
                    st,
                )
            }
            None => (0, 0, db_status == "full_paused", db_status),
        };
        rows.push(CliStorageRow {
            id,
            name,
            mount_path,
            total_bytes,
            free_bytes,
            used_bytes: total_bytes.saturating_sub(free_bytes),
            min_free_percent: floor_pct,
            is_default,
            status,
            safety_paused,
            segment_count: seg_counts.get(&id).copied().unwrap_or(0),
        });
    }
    Ok(rows)
}

pub fn run_storage_ls_command(data_dir: &Path, json_output: bool) -> Result<String, AppError> {
    let rows = query_storage_rows(data_dir)?;

    if json_output {
        return render_json_list("volumes", &rows);
    }
    if rows.is_empty() {
        return Ok("Chưa có ổ lưu trữ nào được cấu hình.\n".to_string());
    }

    let table_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|v| {
            vec![
                v.id.to_string(),
                v.name.clone(),
                if v.is_default {
                    "DEFAULT".to_string()
                } else {
                    "-".to_string()
                },
                v.mount_path.clone(),
                format!("{} / {}", format_gb(v.used_bytes), format_gb(v.free_bytes)),
                format!("{:.1}%", v.min_free_percent),
                v.status.clone(),
                v.segment_count.to_string(),
            ]
        })
        .collect();
    Ok(format_table(
        &[
            "ID",
            "NAME",
            "DEFAULT",
            "PATH",
            "USED / FREE",
            "FLOOR",
            "STATUS",
            "SEGMENTS",
        ],
        &table_rows,
    ))
}

#[cfg(target_os = "linux")]
fn sync_file_ownership_to_dir(dir: &Path, file: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let Ok(meta) = std::fs::metadata(dir) else {
        return;
    };
    let (uid, gid) = (meta.uid(), meta.gid());
    if (uid == 0 && gid == 0) || !file.exists() {
        return;
    }
    if let Ok(c_path) = CString::new(file.as_os_str().as_bytes()) {
        unsafe {
            libc::chown(c_path.as_ptr(), uid, gid);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn sync_file_ownership_to_dir(_dir: &Path, _file: &Path) {}

fn prepare_storage_path_for_cli(raw_path: &str) -> Result<(PathBuf, bool), AppError> {
    #[cfg(target_os = "linux")]
    if unsafe { libc::geteuid() } == 0 {
        let granted = execute_storage_grant(raw_path)?;
        return Ok((PathBuf::from(granted.path), granted.chown_applied));
    }

    let canonical = validate_storage_grant_path(raw_path)?;
    match test_dir_writable(&canonical) {
        Ok(()) => Ok((canonical, false)),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            Err(AppError::StoragePermissionRequired {
                message: format!(
                    "Thư mục '{}' chưa cấp quyền ghi cho dịch vụ SWatch.",
                    canonical.display()
                ),
                grant_command: build_storage_grant_command(&canonical),
                path: canonical.to_string_lossy().into_owned(),
            })
        }
        Err(err) => Err(AppError::Internal(format!(
            "Không thể truy cập thư mục '{}': {err}",
            canonical.display()
        ))),
    }
}

pub async fn add_storage_structured(
    data_dir: &Path,
    args: CliStorageAddArgs,
) -> Result<CliStorageAddOutcome, AppError> {
    let (canonical_path, permission_granted) = prepare_storage_path_for_cli(&args.path)?;
    let mount_str = canonical_path.to_string_lossy().to_string();
    let vol_name = args
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            canonical_path
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Storage")
                .to_string()
        });

    let payload = json!({
        "name": vol_name,
        "mount_path": mount_str,
        "min_free_percent": 10.0,
        "is_default": args.set_default,
        "apply_to_existing_cameras": args.apply_cameras,
    });

    if let Some((status, body)) = try_local_daemon_json(
        data_dir,
        Method::POST,
        "/api/v1/storage/volumes",
        Some(payload),
    )
    .await?
    {
        if status.is_success() {
            let id = body["data"]["id"].as_i64().unwrap_or(0);
            let is_def = body["data"]["is_default"]
                .as_bool()
                .unwrap_or(args.set_default);
            let migrated = body["data"]["cameras_migrated"].as_u64().unwrap_or(0) as usize;
            InstallManifest::sync_volume(data_dir, &canonical_path, is_def)?;
            return Ok(CliStorageAddOutcome {
                id,
                name: vol_name,
                mount_path: mount_str,
                is_default: is_def,
                cameras_migrated: migrated,
                daemon_synced: true,
                permission_granted,
            });
        }
        let err_msg = daemon_message(
            &body,
            "Không thêm được ổ lưu trữ qua máy chủ SWatch đang chạy",
        );
        return Err(if status == StatusCode::FORBIDDEN {
            if let Some(cmd) = body["grant_command"].as_str() {
                AppError::StoragePermissionRequired {
                    message: err_msg,
                    grant_command: cmd.to_string(),
                    path: mount_str,
                }
            } else {
                AppError::Forbidden(err_msg)
            }
        } else if status == StatusCode::CONFLICT {
            AppError::Conflict(err_msg)
        } else {
            AppError::BadRequest(err_msg)
        });
    }

    let session = open_offline_write_session(data_dir)?;
    let pool = session.pool.clone();
    let writer = DbBatchWriter::start(pool.open_writer_conn()?);
    let boot = match bootstrap_system(&pool, &writer, data_dir, 8080).await {
        Ok(b) => b,
        Err(e) => {
            writer.shutdown().await;
            return Err(e);
        }
    };

    let now_ms = unix_now_ms();
    let vol_uuid = Uuid::new_v4().to_string();
    if let Err(e) =
        ensure_volume_writable(&canonical_path, &vol_uuid, &boot.db_uuid, now_ms)
    {
        writer.shutdown().await;
        return Err(e);
    }
    sync_file_ownership_to_dir(&canonical_path, &canonical_path.join(".swatch_volume_meta"));

    let name_c = vol_name.clone();
    let mount_c = mount_str.clone();
    let set_def = args.set_default;
    let apply_cams = args.apply_cameras;

    let res = writer
        .exec_immediate(move |conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT id FROM storage_volumes WHERE mount_path = ?1",
                    params![mount_c],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_some() {
                return Err(AppError::Conflict(format!(
                    "Đường dẫn lưu trữ '{mount_c}' đã tồn tại trong SWatch"
                )));
            }
            if set_def {
                conn.execute("UPDATE storage_volumes SET is_default = 0", [])?;
            }
            conn.execute(
                "INSERT INTO storage_volumes(\
                 name, uuid, mount_path, min_free_percent, reserved_free_bytes, \
                 is_default, status, created_at) \
                 VALUES(?1, ?2, ?3, 10.0, 2147483648, ?4, 'online', ?5)",
                params![name_c, vol_uuid, mount_c, if set_def { 1 } else { 0 }, now_ms],
            )?;
            let new_id = conn.last_insert_rowid();
            let mut migrated = 0usize;
            if set_def {
                conn.execute(
                    "INSERT INTO settings(key, value, value_type, updated_at) \
                     VALUES('default_storage_volume_id', ?1, 'int', ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![new_id.to_string(), now_ms],
                )?;
                if apply_cams {
                    migrated = conn.execute(
                        "UPDATE cameras SET storage_volume_id = ?1 WHERE storage_volume_id != ?1",
                        params![new_id],
                    )?;
                }
            }
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            Ok((new_id, migrated))
        })
        .await;
    writer.shutdown().await;
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    let (new_id, cameras_migrated) = res?;
    InstallManifest::sync_volume(data_dir, &canonical_path, args.set_default)?;

    Ok(CliStorageAddOutcome {
        id: new_id,
        name: vol_name,
        mount_path: mount_str,
        is_default: args.set_default,
        cameras_migrated,
        daemon_synced: false,
        permission_granted,
    })
}

pub async fn run_storage_add_command(
    data_dir: &Path,
    args: CliStorageAddArgs,
    json_output: bool,
) -> Result<String, AppError> {
    let out = add_storage_structured(data_dir, args).await?;
    if json_output {
        return render_json(&out);
    }
    let def_note = if out.is_default {
        format!(" [MẶC ĐỊNH — đã chuyển {} camera]", out.cameras_migrated)
    } else {
        String::new()
    };
    let sync_note = if out.daemon_synced {
        "Đã đồng bộ trực tiếp với dịch vụ SWatch đang chạy."
    } else {
        "Đã lưu vào swatch.db."
    };
    Ok(format!(
        "Đã thêm ổ lưu trữ #{} '{}' ({}){def_note}\n{sync_note}\n",
        out.id, out.name, out.mount_path
    ))
}

pub async fn set_default_storage_structured(
    data_dir: &Path,
    target: &str,
    apply_cameras: bool,
) -> Result<CliStorageSetDefaultOutcome, AppError> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest(
            "Vui lòng nhập ID hoặc đường dẫn volume cần đặt làm mặc định".into(),
        ));
    }

    let pool = open_readonly_pool(data_dir)?;
    let canonical_hint = validate_storage_grant_path(trimmed)
        .ok()
        .map(|p| p.to_string_lossy().to_string());

    let found: Option<(i64, String, String)> = pool.read(|conn| {
        if let Ok(id) = trimmed.parse::<i64>() {
            return conn
                .query_row(
                    "SELECT id, name, mount_path FROM storage_volumes WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(AppError::from);
        }
        let by_raw = conn
            .query_row(
                "SELECT id, name, mount_path FROM storage_volumes WHERE mount_path = ?1",
                params![trimmed],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if by_raw.is_some() {
            return Ok(by_raw);
        }
        if let Some(ref c) = canonical_hint {
            return conn
                .query_row(
                    "SELECT id, name, mount_path FROM storage_volumes WHERE mount_path = ?1",
                    params![c],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(AppError::from);
        }
        Ok(None)
    })?;

    let (vol_id, vol_name, mount_path) = found.ok_or_else(|| {
        AppError::NotFound(format!("Không tìm thấy ổ lưu trữ '{trimmed}' trong SWatch"))
    })?;

    if let Some((status, body)) = try_local_daemon_json(
        data_dir,
        Method::PUT,
        &format!("/api/v1/storage/volumes/{vol_id}/default"),
        Some(json!({ "apply_to_existing_cameras": apply_cameras })),
    )
    .await?
    {
        if status.is_success() {
            let migrated = body["data"]["updated_cameras"].as_u64().unwrap_or(0) as usize;
            InstallManifest::sync_volume(data_dir, Path::new(&mount_path), true)?;
            return Ok(CliStorageSetDefaultOutcome {
                id: vol_id,
                name: vol_name,
                mount_path,
                cameras_migrated: migrated,
                daemon_synced: true,
            });
        }
        let err_msg = daemon_message(
            &body,
            "Không đặt được vị trí lưu mặc định trên dịch vụ đang chạy",
        );
        return Err(if status == StatusCode::FORBIDDEN {
            AppError::Forbidden(err_msg)
        } else {
            AppError::BadRequest(err_msg)
        });
    }

    drop(pool);
    let now_ms = unix_now_ms();
    let session = open_offline_write_session(data_dir)?;
    let writer = DbBatchWriter::start(session.pool.open_writer_conn()?);
    let res = writer
        .exec_immediate(move |conn| {
            conn.execute("UPDATE storage_volumes SET is_default = 0", [])?;
            conn.execute(
                "UPDATE storage_volumes SET is_default = 1 WHERE id = ?1",
                params![vol_id],
            )?;
            conn.execute(
                "INSERT INTO settings(key, value, value_type, updated_at) \
                 VALUES('default_storage_volume_id', ?1, 'int', ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![vol_id.to_string(), now_ms],
            )?;
            let migrated = if apply_cameras {
                conn.execute(
                    "UPDATE cameras SET storage_volume_id = ?1 WHERE storage_volume_id != ?1",
                    params![vol_id],
                )?
            } else {
                0
            };
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            Ok(migrated)
        })
        .await;
    writer.shutdown().await;
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    let cameras_migrated = res?;
    InstallManifest::sync_volume(data_dir, Path::new(&mount_path), true)?;

    Ok(CliStorageSetDefaultOutcome {
        id: vol_id,
        name: vol_name,
        mount_path,
        cameras_migrated,
        daemon_synced: false,
    })
}

pub async fn run_storage_set_default_command(
    data_dir: &Path,
    target: &str,
    apply_cameras: bool,
    json_output: bool,
) -> Result<String, AppError> {
    let out = set_default_storage_structured(data_dir, target, apply_cameras).await?;
    if json_output {
        return render_json(&out);
    }
    let sync_note = if out.daemon_synced {
        "Đã đồng bộ trực tiếp với dịch vụ SWatch và áp dụng cho camera đang ghi."
    } else {
        "Đã cập nhật swatch.db."
    };
    Ok(format!(
        "Đã đặt ổ lưu trữ #{} '{}' ({}) làm MẶC ĐỊNH (đã chuyển {} camera).\n{sync_note}\n",
        out.id, out.name, out.mount_path, out.cameras_migrated
    ))
}

pub fn run_storage_grant_command(path: &str, json_output: bool) -> Result<String, AppError> {
    let outcome = execute_storage_grant(path)?;
    if json_output {
        return render_json(&outcome);
    }
    let owner_note = if outcome.chown_applied {
        "swatch:swatch"
    } else {
        "hiện hành"
    };
    Ok(format!(
        "Đã cấp quyền lưu trữ SWatch ({owner_note}) cho: {}\n",
        outcome.path
    ))
}

#[derive(Debug, Clone, Serialize)]
pub struct CliStorageCheckRow {
    pub id: i64,
    pub name: String,
    pub mount_path: String,
    pub status: &'static str,
    pub mount_accessible: bool,
    pub meta_valid: bool,
    pub writable: bool,
    pub free_bytes: u64,
    pub free_percent: f64,
    pub min_free_percent: f64,
    pub safety_floor_reached: bool,
    pub issues: Vec<String>,
}

pub fn check_storage_volumes(data_dir: &Path) -> Result<Vec<CliStorageCheckRow>, AppError> {
    let pool = open_readonly_pool(data_dir)?;
    let (db_uuid, volumes) = pool.read(|conn| {
        let db_uuid: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'db_uuid'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        let mut stmt = conn.prepare(
            "SELECT id, name, uuid, mount_path, min_free_percent, reserved_free_bytes \
             FROM storage_volumes ORDER BY is_default DESC, id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, f64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((db_uuid, rows))
    })?;

    let mut rows = Vec::with_capacity(volumes.len());
    for (id, name, uuid, mount_path, floor_pct, reserved_bytes) in volumes {
        let path = Path::new(&mount_path);
        let health = check_volume_health(
            path,
            &uuid,
            &db_uuid,
            floor_pct,
            reserved_bytes.max(0) as u64,
        )?;
        let writable = path.is_dir() && test_dir_writable(path).is_ok();
        let mut issues = Vec::new();
        if !health.mount_accessible {
            issues.push("Thư mục lưu trữ không truy cập được (ổ chưa gắn?)".to_string());
        } else if !health.meta_valid {
            issues.push("Tệp .swatch_volume_meta thiếu hoặc không khớp cơ sở dữ liệu".to_string());
        }
        if health.mount_accessible && !writable {
            issues.push("Không có quyền ghi (chạy `sudo sw storage grant <path>`)".to_string());
        }
        let blocking = !issues.is_empty();
        if health.safety_floor_reached {
            issues.push("Dung lượng trống dưới sàn an toàn của volume".to_string());
        }
        rows.push(CliStorageCheckRow {
            id,
            name,
            mount_path,
            status: if blocking {
                "FAIL"
            } else if health.safety_floor_reached {
                "WARN"
            } else {
                "PASS"
            },
            mount_accessible: health.mount_accessible,
            meta_valid: health.meta_valid,
            writable,
            free_bytes: health.disk.free_bytes,
            free_percent: health.disk.free_percent,
            min_free_percent: floor_pct,
            safety_floor_reached: health.safety_floor_reached,
            issues,
        });
    }
    Ok(rows)
}

pub fn run_storage_check_command(
    data_dir: &Path,
    json_output: bool,
) -> Result<CliOutput, AppError> {
    let rows = check_storage_volumes(data_dir)?;
    let failed = rows.iter().any(|r| r.status == "FAIL");
    let exit_code = if failed { 1 } else { 0 };
    if json_output {
        return Ok(CliOutput::with_exit_code(
            render_json_list("volumes", &rows)?,
            exit_code,
        ));
    }
    if rows.is_empty() {
        return Ok(CliOutput::ok(
            "Chưa có ổ lưu trữ nào được cấu hình.\n".to_string(),
        ));
    }
    let table_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            vec![
                r.id.to_string(),
                r.name.clone(),
                r.mount_path.clone(),
                r.status.to_string(),
                format!("{} ({:.1}%)", format_gb(r.free_bytes), r.free_percent),
                if r.issues.is_empty() {
                    "-".to_string()
                } else {
                    r.issues.join("; ")
                },
            ]
        })
        .collect();
    Ok(CliOutput::with_exit_code(
        format_table(
            &["ID", "NAME", "PATH", "STATUS", "FREE", "DETAIL"],
            &table_rows,
        ),
        exit_code,
    ))
}
