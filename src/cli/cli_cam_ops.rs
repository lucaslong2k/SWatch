use std::path::Path;

use http::{Method, StatusCode};
use rusqlite::params;
use serde::Serialize;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

use crate::config::app_config::bootstrap_system;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::modules::discovery::discovery_controller::{
    ProbeRequest, execute_camera_probe, execute_lan_scan,
};
use crate::utils::api_response::AppError;
use crate::utils::cli_table::format_table;
use crate::utils::crypto_helper::encrypt_secret;
use crate::utils::ssrf_guard::{validate_probe_host, validate_probe_url};
use crate::utils::time_formatter::unix_now_ms;

use super::cli_json_output::{render_json, render_json_list};
use super::cli_local_daemon_client::{daemon_message, try_local_daemon_json};
use super::cli_offline_write_guard::open_offline_write_session;
use super::cli_readonly_db::open_readonly_pool;
use super::cli_runner::sync_sqlite_ownership_to_dir;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliCamAddArgs {
    pub target: String,
    pub username: String,
    pub password: String,
    pub name: Option<String>,
    pub record_stream: String,
    pub record_mode: String,
    pub onvif_port: Option<u16>,
    pub rtsp_port: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct CliCameraRow {
    pub id: i64,
    pub name: String,
    pub ip_address: String,
    pub status: String,
    pub video_codec: Option<String>,
    pub resolution: String,
    pub bitrate_bps: u64,
    pub record_stream: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CliCamAddOutcome {
    pub id: i64,
    pub name: String,
    pub ip_address: String,
    pub main_rtsp_url: String,
    pub sub_rtsp_url: Option<String>,
    pub record_stream: String,
    pub daemon_synced: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CliCamRmOutcome {
    pub deleted: bool,
    pub camera_id: i64,
    pub daemon_synced: bool,
}

pub fn format_bitrate(bps: u64) -> String {
    if bps == 0 {
        "-".to_string()
    } else if bps >= 1_000_000 {
        format!("{:.1} Mbps", bps as f64 / 1_000_000.0)
    } else {
        format!("{} kbps", bps / 1_000)
    }
}

pub async fn query_camera_rows(data_dir: &Path) -> Result<Vec<CliCameraRow>, AppError> {
    let mut rows: Vec<CliCameraRow> = if let Some((StatusCode::OK, body)) =
        try_local_daemon_json(data_dir, Method::GET, "/api/v1/cameras", None).await?
    {
        body["data"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .map(|c| {
                        let rt = c.get("runtime").and_then(Value::as_object);
                        let vcodec = rt
                            .and_then(|r| r.get("video_codec"))
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        let w = rt
                            .and_then(|r| r.get("width"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let h = rt
                            .and_then(|r| r.get("height"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let resolution = if w > 0 && h > 0 {
                            format!("{w}x{h}")
                        } else {
                            "-".to_string()
                        };
                        let bitrate_bps = rt
                            .and_then(|r| r.get("bitrate_bps"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        CliCameraRow {
                            id: c["id"].as_i64().unwrap_or(0),
                            name: c["name"].as_str().unwrap_or("").to_string(),
                            ip_address: c["ip_address"].as_str().unwrap_or("").to_string(),
                            status: c["status"].as_str().unwrap_or("offline").to_string(),
                            video_codec: vcodec,
                            resolution,
                            bitrate_bps,
                            record_stream: c["record_stream"]
                                .as_str()
                                .unwrap_or("main")
                                .to_string(),
                            enabled: c["enabled"].as_bool().unwrap_or(true),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        open_readonly_pool(data_dir)?.read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, name, ip_address, status, record_stream, enabled FROM cameras ORDER BY id ASC",
                )?;
                let items = stmt
                    .query_map([], |r| {
                        Ok(CliCameraRow {
                            id: r.get(0)?,
                            name: r.get(1)?,
                            ip_address: r.get(2)?,
                            status: r.get(3)?,
                            video_codec: None,
                            resolution: "-".to_string(),
                            bitrate_bps: 0,
                            record_stream: r.get(4)?,
                            enabled: r.get::<_, i64>(5)? == 1,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(items)
            })?
    };
    rows.sort_by_key(|r| r.id);
    Ok(rows)
}

pub async fn run_cam_ls_command(data_dir: &Path, json_output: bool) -> Result<String, AppError> {
    let rows = query_camera_rows(data_dir).await?;

    if json_output {
        return render_json_list("cameras", &rows);
    }
    if rows.is_empty() {
        return Ok("Chưa có camera nào được cấu hình.\n".to_string());
    }

    let table_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|c| {
            let codec_res = match (&c.video_codec, c.resolution.as_str()) {
                (Some(vc), res) if res != "-" => format!("{vc} {res}"),
                (Some(vc), _) => vc.clone(),
                _ => "-".to_string(),
            };
            let st = if !c.enabled {
                format!("{} (disabled)", c.status)
            } else {
                c.status.clone()
            };
            vec![
                c.id.to_string(),
                c.name.clone(),
                c.ip_address.clone(),
                st,
                codec_res,
                format_bitrate(c.bitrate_bps),
            ]
        })
        .collect();
    Ok(format_table(
        &["ID", "NAME", "IP", "STATUS", "CODEC/RES", "BITRATE"],
        &table_rows,
    ))
}

pub async fn run_cam_scan_command(
    target: &str,
    timeout_ms: u64,
    json_output: bool,
) -> Result<String, AppError> {
    let res = execute_lan_scan(Some(target), timeout_ms).await?;
    if json_output {
        return render_json(&json!({
            "target": target,
            "devices": res.devices,
        }));
    }
    if res.devices.is_empty() {
        return Ok(format!(
            "Không tìm thấy thiết bị camera nào trên dải '{target}'.\n"
        ));
    }
    let rows: Vec<Vec<String>> = res
        .devices
        .iter()
        .map(|d| {
            let ports = d
                .open_ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(",");
            vec![
                d.ip.clone(),
                d.brand_hint.clone().unwrap_or_else(|| "-".to_string()),
                if ports.is_empty() {
                    "-".to_string()
                } else {
                    ports
                },
                d.onvif_port
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                d.rtsp_port
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                d.mac.clone().unwrap_or_else(|| "-".to_string()),
            ]
        })
        .collect();
    Ok(format_table(
        &["IP", "BRAND", "OPEN PORTS", "ONVIF", "RTSP", "MAC"],
        &rows,
    ))
}

pub async fn run_cam_probe_command(
    ip: &str,
    username: &str,
    password: &str,
    onvif_port: Option<u16>,
    rtsp_port: u16,
    json_output: bool,
) -> Result<String, AppError> {
    let req = ProbeRequest {
        ip: ip.to_string(),
        onvif_port,
        rtsp_port: Some(rtsp_port),
        username: Some(username.to_string()),
        password: Some(password.to_string()),
        brand_hint: None,
    };
    let (dto, msg) = execute_camera_probe(&req).await?;
    if json_output {
        return render_json(&dto);
    }
    let mut out = String::new();
    out.push_str(&format!("Probe {ip} -> {} ({msg})\n", dto.tier_used));
    out.push_str(&format!("Brand/Model : {} {}\n", dto.brand, dto.model));
    out.push_str(&format!(
        "Main RTSP   : {}\n",
        dto.main_rtsp_url.as_deref().unwrap_or("-")
    ));
    out.push_str(&format!(
        "Sub RTSP    : {}\n",
        dto.sub_rtsp_url.as_deref().unwrap_or("-")
    ));
    if let Some(ref snap) = dto.snapshot_url {
        out.push_str(&format!("Snapshot    : {snap}\n"));
    }
    if let Some(ref xaddr) = dto.onvif_xaddr {
        out.push_str(&format!("ONVIF XAddr : {xaddr}\n"));
    }
    out.push_str(&format!(
        "Capabilities: PTZ={}, Audio={}, Profiles={}\n",
        dto.has_ptz,
        dto.has_audio,
        dto.profiles.len()
    ));
    Ok(out)
}

pub async fn add_camera_structured(
    data_dir: &Path,
    args: CliCamAddArgs,
) -> Result<CliCamAddOutcome, AppError> {
    validate_record_options(Some(&args.record_stream), Some(&args.record_mode))?;

    let trimmed = args.target.trim();
    let is_direct_rtsp = trimmed.to_ascii_lowercase().starts_with("rtsp://")
        || trimmed.to_ascii_lowercase().starts_with("rtsps://");

    let (
        ip_address,
        resolved_onvif_port,
        resolved_rtsp_port,
        brand,
        model,
        final_user,
        final_pass,
        main_rtsp_url,
        sub_rtsp_url,
        snapshot_url,
        onvif_xaddr,
        ptz_xaddr,
        events_xaddr,
        has_ptz,
        has_audio,
    ) = if is_direct_rtsp {
        validate_probe_url(trimmed)?;
        let parsed = Url::parse(trimmed)
            .map_err(|_| AppError::BadRequest("URL RTSP không hợp lệ".into()))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| AppError::BadRequest("URL RTSP thiếu địa chỉ host/IP".into()))?
            .to_string();
        let safe_host = validate_probe_host(&host)?;
        let rtsp_port = parsed.port().unwrap_or(args.rtsp_port);
        let eff_user = if args.username.is_empty() && !parsed.username().is_empty() {
            parsed.username().to_string()
        } else {
            args.username.clone()
        };
        let eff_pass = if args.password.is_empty() {
            parsed.password().unwrap_or("").to_string()
        } else {
            args.password.clone()
        };
        (
            safe_host,
            args.onvif_port.unwrap_or(80),
            rtsp_port,
            "Generic".to_string(),
            String::new(),
            eff_user,
            eff_pass,
            trimmed.to_string(),
            None,
            None,
            None,
            None,
            None,
            false,
            false,
        )
    } else {
        let safe_ip = validate_probe_host(trimmed)?;
        let probe_req = ProbeRequest {
            ip: safe_ip.clone(),
            onvif_port: args.onvif_port,
            rtsp_port: Some(args.rtsp_port),
            username: Some(args.username.clone()),
            password: Some(args.password.clone()),
            brand_hint: None,
        };
        let (probed, _) = execute_camera_probe(&probe_req).await?;
        let main_url = probed.main_rtsp_url.ok_or_else(|| {
            AppError::Unprocessable(format!(
                "Không tự dò được luồng RTSP cho {safe_ip}. Hãy truyền thẳng URL rtsp://... vào `sw cam add`."
            ))
        })?;
        let inferred_onvif_port = args.onvif_port.unwrap_or_else(|| {
            probed
                .onvif_xaddr
                .as_deref()
                .and_then(|u| Url::parse(u).ok())
                .and_then(|u| u.port())
                .unwrap_or(80)
        });
        (
            safe_ip,
            inferred_onvif_port,
            args.rtsp_port,
            if probed.brand.is_empty() {
                "Generic".to_string()
            } else {
                probed.brand
            },
            probed.model,
            args.username.clone(),
            args.password.clone(),
            main_url,
            probed.sub_rtsp_url,
            probed.snapshot_url,
            probed.onvif_xaddr,
            probed.ptz_xaddr,
            probed.events_xaddr,
            probed.has_ptz,
            probed.has_audio,
        )
    };

    let effective_record_stream = if args.record_stream == "sub" && sub_rtsp_url.is_none() {
        "main".to_string()
    } else {
        args.record_stream.clone()
    };
    let cam_name = args
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            if brand != "Generic" && !brand.is_empty() {
                format!("{brand} {ip_address}")
            } else {
                format!("Camera {ip_address}")
            }
        });

    let create_payload = json!({
        "name": cam_name,
        "ip_address": ip_address,
        "onvif_port": i64::from(resolved_onvif_port),
        "rtsp_port": i64::from(resolved_rtsp_port),
        "brand": brand,
        "model": model,
        "username": final_user,
        "password": final_pass,
        "ingest_engine": "retina",
        "main_rtsp_url": main_rtsp_url,
        "sub_rtsp_url": sub_rtsp_url,
        "snapshot_url": snapshot_url,
        "onvif_xaddr": onvif_xaddr,
        "ptz_xaddr": ptz_xaddr,
        "events_xaddr": events_xaddr,
        "onvif_events_enabled": false,
        "sync_time_onvif": onvif_xaddr.is_some(),
        "rtsp_transport": "auto",
        "record_mode": args.record_mode,
        "record_stream": effective_record_stream,
        "has_ptz": has_ptz,
        "has_audio": has_audio,
        "has_two_way_audio": false,
        "enabled": true
    });

    if let Some((status, body)) = try_local_daemon_json(
        data_dir,
        Method::POST,
        "/api/v1/cameras",
        Some(create_payload),
    )
    .await?
    {
        if status.is_success() {
            let id = body["data"]["id"].as_i64().unwrap_or(0);
            return Ok(CliCamAddOutcome {
                id,
                name: cam_name,
                ip_address,
                main_rtsp_url,
                sub_rtsp_url,
                record_stream: effective_record_stream,
                daemon_synced: true,
            });
        }
        return Err(AppError::BadRequest(daemon_message(
            &body,
            "Không thêm được camera qua máy chủ đang chạy",
        )));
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
    let enc_password = match encrypt_secret(&boot.master_enc_key, &final_pass) {
        Ok(enc) => enc,
        Err(e) => {
            writer.shutdown().await;
            return Err(e);
        }
    };

    let cam_uuid = Uuid::new_v4().to_string();
    let now_ms = unix_now_ms();
    let name_c = cam_name.clone();
    let ip_c = ip_address.clone();
    let main_c = main_rtsp_url.clone();
    let sub_c = sub_rtsp_url.clone();
    let snap_c = snapshot_url.clone();
    let onvif_c = onvif_xaddr.clone();
    let ptz_c = ptz_xaddr.clone();
    let events_c = events_xaddr.clone();
    let rec_mode_c = args.record_mode.clone();
    let rec_stream_c = effective_record_stream.clone();

    let insert_res = writer
        .exec_immediate(move |conn| {
            let default_vol_id: i64 = conn
                .query_row(
                    "SELECT id FROM storage_volumes ORDER BY is_default DESC, id ASC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(|_| AppError::Internal("Chưa có storage volume mặc định".into()))?;
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM cameras", [], |r| r.get(0))?;
            let rotate_offset = (count * 7) % 60;
            conn.execute(
                "INSERT INTO cameras(\
                 uuid, name, ip_address, onvif_port, rtsp_port, brand, model, username, password_enc, \
                 ingest_engine, main_rtsp_url, sub_rtsp_url, snapshot_url, onvif_xaddr, ptz_xaddr, \
                 events_xaddr, onvif_events_enabled, sync_time_onvif, rtsp_transport, record_mode, \
                 record_schedule_json, record_stream, detect_source, pre_record_secs, post_record_secs, \
                 storage_volume_id, rotate_offset_sec, has_ptz, has_audio, has_two_way_audio, \
                 enabled, status, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'retina', ?10, ?11, ?12, ?13, ?14, ?15, 0, \
                 ?16, 'auto', ?17, '{}', ?18, 'onvif', 5, 10, ?19, ?20, ?21, ?22, 0, 1, 'offline', ?23)",
                params![
                    cam_uuid,
                    name_c,
                    ip_c,
                    i64::from(resolved_onvif_port),
                    i64::from(resolved_rtsp_port),
                    brand,
                    model,
                    final_user,
                    enc_password,
                    main_c,
                    sub_c,
                    snap_c,
                    onvif_c,
                    ptz_c,
                    events_c,
                    if onvif_c.is_some() { 1 } else { 0 },
                    rec_mode_c,
                    rec_stream_c,
                    default_vol_id,
                    rotate_offset,
                    if has_ptz { 1 } else { 0 },
                    if has_audio { 1 } else { 0 },
                    now_ms,
                ],
            )?;
            let id = conn.last_insert_rowid();
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            Ok(id)
        })
        .await;
    writer.shutdown().await;
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    let new_id = insert_res?;

    Ok(CliCamAddOutcome {
        id: new_id,
        name: cam_name,
        ip_address,
        main_rtsp_url,
        sub_rtsp_url,
        record_stream: effective_record_stream,
        daemon_synced: false,
    })
}

pub async fn run_cam_add_command(
    data_dir: &Path,
    args: CliCamAddArgs,
    json_output: bool,
) -> Result<String, AppError> {
    let outcome = add_camera_structured(data_dir, args).await?;
    render_cam_add_outcome(&outcome, json_output)
}

fn render_cam_add_outcome(
    outcome: &CliCamAddOutcome,
    json_output: bool,
) -> Result<String, AppError> {
    if json_output {
        return render_json(outcome);
    }
    let sync_note = if outcome.daemon_synced {
        "Đã đồng bộ và bật luồng trực tiếp trên dịch vụ SWatch đang chạy."
    } else {
        "Đã lưu vào swatch.db (dịch vụ đang dừng hoặc khác cổng — khởi động/tải lại SWatch để bật luồng)."
    };
    Ok(format!(
        "Đã thêm camera #{} '{}' ({})\nMain RTSP : {}\nSub RTSP  : {}\nRecord    : {}\n{sync_note}\n",
        outcome.id,
        outcome.name,
        outcome.ip_address,
        outcome.main_rtsp_url,
        outcome.sub_rtsp_url.as_deref().unwrap_or("-"),
        outcome.record_stream
    ))
}

pub async fn remove_camera_structured(
    data_dir: &Path,
    camera_id: i64,
) -> Result<CliCamRmOutcome, AppError> {
    if camera_id <= 0 {
        return Err(AppError::BadRequest("ID camera phải lớn hơn 0".into()));
    }
    if let Some((status, body)) = try_local_daemon_json(
        data_dir,
        Method::DELETE,
        &format!("/api/v1/cameras/{camera_id}"),
        None,
    )
    .await?
    {
        if status.is_success() {
            return Ok(CliCamRmOutcome {
                deleted: true,
                camera_id,
                daemon_synced: true,
            });
        }
        return Err(AppError::NotFound(daemon_message(
            &body,
            "Không tìm thấy hoặc không thể xóa camera trên máy chủ",
        )));
    }

    let session = open_offline_write_session(data_dir)?;
    let writer = DbBatchWriter::start(session.pool.open_writer_conn()?);
    let del_res = writer
        .exec_immediate(move |conn| {
            let affected = conn.execute("DELETE FROM cameras WHERE id = ?1", params![camera_id])?;
            if affected == 0 {
                return Err(AppError::NotFound(format!(
                    "Không tìm thấy camera #{camera_id} trong cơ sở dữ liệu"
                )));
            }
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            Ok(())
        })
        .await;
    writer.shutdown().await;
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    del_res?;

    Ok(CliCamRmOutcome {
        deleted: true,
        camera_id,
        daemon_synced: false,
    })
}

pub async fn run_cam_rm_command(
    data_dir: &Path,
    camera_id: i64,
    json_output: bool,
) -> Result<String, AppError> {
    let outcome = remove_camera_structured(data_dir, camera_id).await?;
    render_cam_rm_outcome(&outcome, json_output)
}

fn render_cam_rm_outcome(outcome: &CliCamRmOutcome, json_output: bool) -> Result<String, AppError> {
    if json_output {
        return render_json(outcome);
    }
    let note = if outcome.daemon_synced {
        "Đã dừng luồng và xóa camera trên máy chủ đang chạy."
    } else {
        "Đã xóa camera khỏi swatch.db."
    };
    Ok(format!("Đã xóa camera #{}. {note}\n", outcome.camera_id))
}

fn validate_record_options(
    record_stream: Option<&str>,
    record_mode: Option<&str>,
) -> Result<(), AppError> {
    if record_stream.is_some_and(|v| !matches!(v, "main" | "sub")) {
        return Err(AppError::BadRequest(
            "record-stream phải là 'main' hoặc 'sub'".into(),
        ));
    }
    if record_mode.is_some_and(|v| !matches!(v, "always" | "events_only" | "disabled")) {
        return Err(AppError::BadRequest(
            "record-mode phải là 'always', 'events_only' hoặc 'disabled'".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliCamEditArgs {
    pub camera_id: i64,
    pub name: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub record_stream: Option<String>,
    pub record_mode: Option<String>,
    pub enabled: Option<bool>,
}

impl CliCamEditArgs {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.username.is_none()
            && self.password.is_none()
            && self.record_stream.is_none()
            && self.record_mode.is_none()
            && self.enabled.is_none()
    }

    fn to_update_payload(&self) -> Value {
        let mut payload = serde_json::Map::new();
        let strings = [
            ("name", &self.name),
            ("username", &self.username),
            ("password", &self.password),
            ("record_stream", &self.record_stream),
            ("record_mode", &self.record_mode),
        ];
        for (key, value) in strings {
            if let Some(v) = value {
                payload.insert(key.to_string(), json!(v));
            }
        }
        if let Some(enabled) = self.enabled {
            payload.insert("enabled".to_string(), json!(enabled));
        }
        Value::Object(payload)
    }

    fn changed_fields(&self) -> Vec<String> {
        self.to_update_payload()
            .as_object()
            .map(|m| m.keys().filter(|k| *k != "password").cloned().collect())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CliCamEditOutcome {
    pub camera_id: i64,
    pub updated_fields: Vec<String>,
    pub password_changed: bool,
    pub daemon_synced: bool,
}

pub async fn edit_camera_structured(
    data_dir: &Path,
    args: CliCamEditArgs,
) -> Result<CliCamEditOutcome, AppError> {
    if args.camera_id <= 0 {
        return Err(AppError::BadRequest("ID camera phải lớn hơn 0".into()));
    }
    if args.is_empty() {
        return Err(AppError::BadRequest(
            "Cần ít nhất một thay đổi để chỉnh sửa camera".into(),
        ));
    }
    validate_record_options(args.record_stream.as_deref(), args.record_mode.as_deref())?;
    let outcome = |daemon_synced: bool| CliCamEditOutcome {
        camera_id: args.camera_id,
        updated_fields: args.changed_fields(),
        password_changed: args.password.is_some(),
        daemon_synced,
    };

    if let Some((status, body)) = try_local_daemon_json(
        data_dir,
        Method::PUT,
        &format!("/api/v1/cameras/{}", args.camera_id),
        Some(args.to_update_payload()),
    )
    .await?
    {
        if status.is_success() {
            return Ok(outcome(true));
        }
        let message = daemon_message(&body, "Không cập nhật được camera trên máy chủ đang chạy");
        return Err(if status == StatusCode::NOT_FOUND {
            AppError::NotFound(message)
        } else {
            AppError::BadRequest(message)
        });
    }

    open_readonly_pool(data_dir)?;
    let session = open_offline_write_session(data_dir)?;
    let writer = DbBatchWriter::start(session.pool.open_writer_conn()?);
    let encrypted_password = match args.password.as_deref() {
        Some(plain) => {
            let boot = match bootstrap_system(&session.pool, &writer, data_dir, 8080).await {
                Ok(b) => b,
                Err(e) => {
                    writer.shutdown().await;
                    return Err(e);
                }
            };
            match encrypt_secret(&boot.master_enc_key, plain) {
                Ok(enc) => Some(enc),
                Err(e) => {
                    writer.shutdown().await;
                    return Err(e);
                }
            }
        }
        None => None,
    };

    let mut assignments: Vec<(&'static str, rusqlite::types::Value)> = Vec::new();
    if let Some(v) = &args.name {
        assignments.push(("name", v.clone().into()));
    }
    if let Some(v) = &args.username {
        assignments.push(("username", v.clone().into()));
    }
    if let Some(v) = encrypted_password {
        assignments.push(("password_enc", v.into()));
    }
    if let Some(v) = &args.record_stream {
        assignments.push(("record_stream", v.clone().into()));
    }
    if let Some(v) = &args.record_mode {
        assignments.push(("record_mode", v.clone().into()));
    }
    if let Some(v) = args.enabled {
        assignments.push(("enabled", i64::from(v).into()));
    }
    let camera_id = args.camera_id;

    let res = writer
        .exec_immediate(move |conn| {
            let set_clause = assignments
                .iter()
                .enumerate()
                .map(|(i, (column, _))| format!("{column} = ?{}", i + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let mut values: Vec<rusqlite::types::Value> =
                assignments.into_iter().map(|(_, v)| v).collect();
            values.push(camera_id.into());
            let sql = format!(
                "UPDATE cameras SET {set_clause} WHERE id = ?{}",
                values.len()
            );
            let affected = conn.execute(&sql, rusqlite::params_from_iter(values))?;
            if affected == 0 {
                return Err(AppError::NotFound(format!(
                    "Không tìm thấy camera #{camera_id} trong cơ sở dữ liệu"
                )));
            }
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            Ok(())
        })
        .await;
    writer.shutdown().await;
    sync_sqlite_ownership_to_dir(data_dir);
    drop(session);
    res?;
    Ok(outcome(false))
}

pub async fn run_cam_edit_command(
    data_dir: &Path,
    args: CliCamEditArgs,
    json_output: bool,
) -> Result<String, AppError> {
    let outcome = edit_camera_structured(data_dir, args).await?;
    if json_output {
        return render_json(&outcome);
    }
    let note = if outcome.daemon_synced {
        "Đã áp dụng trực tiếp trên dịch vụ SWatch đang chạy."
    } else {
        "Đã cập nhật swatch.db (khởi động lại dịch vụ để áp dụng luồng mới)."
    };
    Ok(format!(
        "Đã cập nhật camera #{} ({}). {note}\n",
        outcome.camera_id,
        outcome.updated_fields.join(", ")
    ))
}
