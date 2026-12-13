use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};

use crate::app_state::AppState;
use crate::middlewares::auth_guard::AuthUser;
use crate::modules::cameras::onvif_event_listener::{
    OnvifEventsTestResultDto, test_onvif_pullpoint_support,
};
use crate::utils::api_response::{ApiResponse, ApiResult, AppError};
use crate::utils::ssrf_guard::{
    ScanTargetSpec, format_url_host, parse_scan_target_specs, resolve_and_validate_probe_host,
};

use super::brand_rtsp_signatures::{RtspProbeOutcome, probe_brand_rtsp_host_detailed};
use super::lan_port_scanner::{
    ScanHostTarget, detect_auto_lan_ips, read_arp_table, scan_host_targets,
};
use super::onvif_soap_client::{OnvifProfileDto, probe_onvif_device};
use super::ws_discovery::discover_ws_onvif;

const STANDARD_ONVIF_PORTS: &[u16] = &[80, 2020, 5000, 8000, 8080, 8899];

fn build_onvif_candidate_ports(requested: Option<u16>) -> Vec<u16> {
    let mut ports = Vec::with_capacity(STANDARD_ONVIF_PORTS.len() + 1);
    if let Some(p) = requested.filter(|&p| p > 0) {
        ports.push(p);
    }
    for &p in STANDARD_ONVIF_PORTS {
        if !ports.contains(&p) {
            ports.push(p);
        }
    }
    ports
}

#[derive(Debug, Deserialize)]
pub struct ScanRequest {
    pub target: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredDeviceDto {
    pub ip: String,
    pub mac: Option<String>,
    pub brand_hint: Option<String>,
    pub open_ports: Vec<u16>,
    pub onvif_xaddr: Option<String>,
    pub rtsp_port: Option<u16>,
    pub onvif_port: Option<u16>,
    pub banner: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScanResponseDto {
    pub devices: Vec<DiscoveredDeviceDto>,
}

#[derive(Debug, Deserialize)]
pub struct ProbeRequest {
    pub ip: String,
    pub onvif_port: Option<u16>,
    pub rtsp_port: Option<u16>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub brand_hint: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TestOnvifEventsRequest {
    pub ip: Option<String>,
    pub onvif_port: Option<u16>,
    pub events_xaddr: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeResponseDto {
    pub tier_used: String,
    pub brand: String,
    pub model: String,
    pub onvif_xaddr: Option<String>,
    pub ptz_xaddr: Option<String>,
    pub events_xaddr: Option<String>,
    pub main_rtsp_url: Option<String>,
    pub sub_rtsp_url: Option<String>,
    pub snapshot_url: Option<String>,
    pub has_ptz: bool,
    pub has_audio: bool,
    pub profiles: Vec<OnvifProfileDto>,
}

fn ensure_operator_or_admin(user: &AuthUser) -> Result<(), AppError> {
    if !user.is_operator_or_admin() {
        return Err(AppError::Forbidden(
            "Chỉ admin hoặc operator mới được dò tìm camera".into(),
        ));
    }
    Ok(())
}

/// Shared Tier 1 multi-modal LAN discovery (WS-Discovery + TCP port scan + ARP MAC OUI)
/// reused by both REST `/api/v1/discovery/scan` and CLI `sw cam scan`.
pub async fn execute_lan_scan(
    raw_target: Option<&str>,
    tcp_timeout_ms: u64,
) -> Result<ScanResponseDto, AppError> {
    let target_str = raw_target
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto");

    let arp = read_arp_table();
    let mut ip_to_display_host: HashMap<String, String> = HashMap::new();
    let targets: Vec<ScanHostTarget> = if target_str.eq_ignore_ascii_case("auto") {
        detect_auto_lan_ips(&arp)
            .into_iter()
            .map(|ip| ScanHostTarget {
                display_host: ip.to_string(),
                ip: IpAddr::V4(ip),
            })
            .collect()
    } else {
        let specs = parse_scan_target_specs(target_str)?;
        let mut resolved = Vec::with_capacity(specs.len());
        for spec in specs {
            match spec {
                ScanTargetSpec::Ipv4(v4) => resolved.push(ScanHostTarget {
                    display_host: v4.to_string(),
                    ip: IpAddr::V4(v4),
                }),
                ScanTargetSpec::Ipv6(v6) => resolved.push(ScanHostTarget {
                    display_host: v6.to_string(),
                    ip: IpAddr::V6(v6),
                }),
                ScanTargetSpec::Hostname(host) => {
                    let (clean_host, ips) = resolve_and_validate_probe_host(&host).await?;
                    for ip in ips {
                        ip_to_display_host.insert(ip.to_string(), clean_host.clone());
                        resolved.push(ScanHostTarget {
                            display_host: clean_host.clone(),
                            ip,
                        });
                    }
                }
            }
        }
        resolved
    };

    let timeout_ms = tcp_timeout_ms.clamp(150, 5_000);
    let (ws_devices, lan_hosts) = tokio::join!(
        discover_ws_onvif(Duration::from_millis(1200)),
        scan_host_targets(targets, &arp, Duration::from_millis(timeout_ms)),
    );

    let mut by_ip: HashMap<String, DiscoveredDeviceDto> = HashMap::new();
    for host in lan_hosts {
        let entry = by_ip
            .entry(host.ip.clone())
            .or_insert_with(|| DiscoveredDeviceDto {
                ip: host.ip.clone(),
                mac: None,
                brand_hint: None,
                open_ports: Vec::new(),
                onvif_xaddr: None,
                rtsp_port: None,
                onvif_port: None,
                banner: None,
            });
        for p in host.open_ports {
            if !entry.open_ports.contains(&p) {
                entry.open_ports.push(p);
            }
        }
        if entry.mac.is_none() {
            entry.mac = host.mac;
        }
        if entry.brand_hint.is_none() {
            entry.brand_hint = host.brand_hint;
        }
        if entry.rtsp_port.is_none() {
            entry.rtsp_port = host.rtsp_port;
        }
        if entry.onvif_port.is_none() {
            entry.onvif_port = host.onvif_port;
        }
        if entry.banner.is_none() {
            entry.banner = host.banner;
        }
    }
    for ws in ws_devices {
        let display_key = ip_to_display_host
            .get(&ws.ip)
            .cloned()
            .unwrap_or_else(|| ws.ip.clone());
        let entry = by_ip.entry(display_key.clone()).or_insert_with(|| {
            let mac_info = arp.get(&ws.ip);
            DiscoveredDeviceDto {
                ip: display_key,
                mac: mac_info.map(|(m, _)| m.clone()),
                brand_hint: mac_info.and_then(|(_, b)| b.clone()),
                open_ports: vec![554, 80],
                onvif_xaddr: None,
                rtsp_port: Some(554),
                onvif_port: Some(80),
                banner: None,
            }
        });
        entry.onvif_xaddr = Some(ws.xaddr);
    }

    let mut devices: Vec<DiscoveredDeviceDto> = by_ip.into_values().collect();
    devices.sort_by(|a, b| a.ip.cmp(&b.ip));

    Ok(ScanResponseDto { devices })
}

/// Shared Tier 2 ONVIF multi-port SOAP probe + Tier 3 Brand RTSP fallback
/// reused by both REST `/api/v1/discovery/probe` and CLI `sw cam probe` / `sw cam add`.
pub async fn execute_camera_probe(
    req: &ProbeRequest,
) -> Result<(ProbeResponseDto, &'static str), AppError> {
    let (safe_host, resolved_ips) = resolve_and_validate_probe_host(&req.ip).await?;
    let username = req.username.as_deref().unwrap_or("");
    let password = req.password.as_deref().unwrap_or("");
    let rtsp_port = req.rtsp_port.unwrap_or(554);
    let brand_hint = req.brand_hint.as_deref().unwrap_or("");

    let candidate_ports = build_onvif_candidate_ports(req.onvif_port);
    let mut saw_onvif_unauth = false;

    for port in candidate_ports {
        match probe_onvif_device(&safe_host, port, username, password).await {
            Ok(onvif) if onvif.main_rtsp_url.is_some() => {
                return Ok((
                    ProbeResponseDto {
                        tier_used: "onvif".to_string(),
                        brand: if onvif.manufacturer.is_empty() {
                            brand_hint.to_string()
                        } else {
                            onvif.manufacturer
                        },
                        model: onvif.model,
                        onvif_xaddr: Some(onvif.device_xaddr),
                        ptz_xaddr: onvif.ptz_xaddr,
                        events_xaddr: onvif.events_xaddr,
                        main_rtsp_url: onvif.main_rtsp_url,
                        sub_rtsp_url: onvif.sub_rtsp_url,
                        snapshot_url: onvif.snapshot_url,
                        has_ptz: onvif.has_ptz,
                        has_audio: onvif.has_audio,
                        profiles: onvif.profiles,
                    },
                    "Đã tự động nhận diện qua ONVIF (Tầng 2)",
                ));
            }
            Err(AppError::Unauthorized(_)) => {
                saw_onvif_unauth = true;
                break;
            }
            Ok(_) | Err(_) => {}
        }
    }

    let mut saw_rtsp_unauth = false;
    match probe_brand_rtsp_host_detailed(
        &safe_host,
        &resolved_ips,
        rtsp_port,
        brand_hint,
        username,
        password,
    )
    .await
    {
        RtspProbeOutcome::Matched(matched) => {
            return Ok((
                ProbeResponseDto {
                    tier_used: "brand_rtsp".to_string(),
                    brand: matched.brand,
                    model: String::new(),
                    onvif_xaddr: None,
                    ptz_xaddr: None,
                    events_xaddr: None,
                    main_rtsp_url: Some(matched.main_rtsp_url),
                    sub_rtsp_url: matched.sub_rtsp_url,
                    snapshot_url: None,
                    has_ptz: false,
                    has_audio: false,
                    profiles: Vec::new(),
                },
                "Đã đối chiếu đường dẫn RTSP theo hãng (Tầng 3)",
            ));
        }
        RtspProbeOutcome::AuthFailed { .. } => {
            saw_rtsp_unauth = true;
        }
        RtspProbeOutcome::NotFound => {}
    }

    if saw_onvif_unauth || saw_rtsp_unauth {
        return Err(AppError::Unprocessable(
            "Sai tài khoản hoặc mật khẩu camera (HTTP/RTSP 401 Unauthorized). Vui lòng kiểm tra lại thông tin đăng nhập camera."
                .into(),
        ));
    }

    Ok((
        ProbeResponseDto {
            tier_used: "manual_required".to_string(),
            brand: if brand_hint.is_empty() {
                "Generic".to_string()
            } else {
                brand_hint.to_string()
            },
            model: String::new(),
            onvif_xaddr: None,
            ptz_xaddr: None,
            events_xaddr: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            snapshot_url: None,
            has_ptz: false,
            has_audio: false,
            profiles: Vec::new(),
        },
        "Không tự dò được luồng RTSP, vui lòng nhập thủ công",
    ))
}

/// POST `/api/v1/discovery/scan`: Tier 1 multi-modal LAN discovery (WS-Discovery + TCP port scan + ARP MAC OUI).
pub async fn handle_scan(
    State(_state): State<AppState>,
    user: AuthUser,
    Json(req): Json<ScanRequest>,
) -> ApiResult<ScanResponseDto> {
    ensure_operator_or_admin(&user)?;
    let result = execute_lan_scan(req.target.as_deref(), req.timeout_ms.unwrap_or(350)).await?;
    Ok(ApiResponse::ok(result, "Quét mạng LAN hoàn tất"))
}

/// POST `/api/v1/discovery/probe`: Tier 2 ONVIF SOAP probe + Tier 3 25+ Brand RTSP signature fallback.
pub async fn handle_probe(
    State(_state): State<AppState>,
    user: AuthUser,
    Json(req): Json<ProbeRequest>,
) -> ApiResult<ProbeResponseDto> {
    ensure_operator_or_admin(&user)?;
    let (dto, msg) = execute_camera_probe(&req).await?;
    Ok(ApiResponse::ok(dto, msg))
}

/// POST `/api/v1/discovery/test-onvif-events`: Checks ONVIF PullPoint Events availability before saving camera.
pub async fn handle_test_onvif_events(
    State(_state): State<AppState>,
    user: AuthUser,
    Json(req): Json<TestOnvifEventsRequest>,
) -> ApiResult<OnvifEventsTestResultDto> {
    ensure_operator_or_admin(&user)?;
    let username = req.username.as_deref().unwrap_or("");
    let password = req.password.as_deref().unwrap_or("");

    let endpoint = if let Some(ex) = req
        .events_xaddr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ex.to_string()
    } else if let Some(raw_ip) = req.ip.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let (safe_host, _resolved_ips) = resolve_and_validate_probe_host(raw_ip).await?;
        let candidate_ports = build_onvif_candidate_ports(req.onvif_port);
        let mut found_xaddr = None;
        for port in &candidate_ports {
            if let Ok(probed) = probe_onvif_device(&safe_host, *port, username, password).await
                && let Some(ex) = probed.events_xaddr
            {
                found_xaddr = Some(ex);
                break;
            }
        }
        let fallback_port = candidate_ports.first().copied().unwrap_or(80);
        let host_fmt = format_url_host(&safe_host);
        found_xaddr
            .unwrap_or_else(|| format!("http://{host_fmt}:{fallback_port}/onvif/event_service"))
    } else {
        return Err(AppError::BadRequest(
            "Cần cung cấp events_xaddr hoặc địa chỉ IP camera để kiểm tra ONVIF Events".into(),
        ));
    };

    let result = test_onvif_pullpoint_support(&endpoint, username, password).await;
    let msg = result.message.clone();
    Ok(ApiResponse::ok(result, &msg))
}
