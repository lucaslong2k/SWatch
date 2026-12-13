use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use http::{Method, StatusCode};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::Serialize;
use sha1::{Digest as _, Sha1};
use url::Url;

use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::random_alphanumeric;
use crate::utils::http_client::{
    RedirectSsrfPolicy, build_digest_auth_header, send_http_request_with_policy,
};
use crate::utils::ssrf_guard::{
    format_url_host, resolve_and_validate_probe_host, validate_probe_url,
};
use crate::utils::time_formatter::{format_iso8601_utc, unix_now_secs};

const SOAP_NS: &str = r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:trt="http://www.onvif.org/ver10/media/wsdl">"#;

#[derive(Debug, Clone, Serialize)]
pub struct OnvifProfileDto {
    pub token: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_encoding: Option<String>,
    pub rtsp_url: Option<String>,
    pub snapshot_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OnvifProbeOutcome {
    pub manufacturer: String,
    pub model: String,
    pub device_xaddr: String,
    pub media_xaddr: String,
    pub ptz_xaddr: Option<String>,
    pub events_xaddr: Option<String>,
    pub has_ptz: bool,
    pub has_audio: bool,
    pub main_rtsp_url: Option<String>,
    pub sub_rtsp_url: Option<String>,
    pub snapshot_url: Option<String>,
    pub profiles: Vec<OnvifProfileDto>,
}

/// Builds a WS-Security `UsernameToken` `PasswordDigest` header (`Base64(SHA1(Nonce + Created + Password))`).
pub fn build_soap_envelope(username: &str, password: &str, body_inner: &str) -> String {
    if username.is_empty() {
        return format!("{SOAP_NS}<s:Body>{body_inner}</s:Body></s:Envelope>");
    }
    let nonce = random_alphanumeric(16);
    let created = format_iso8601_utc(unix_now_secs());
    let mut sha1 = Sha1::new();
    sha1.update(nonce.as_bytes());
    sha1.update(created.as_bytes());
    sha1.update(password.as_bytes());
    let digest_b64 = B64.encode(sha1.finalize());
    let nonce_b64 = B64.encode(nonce.as_bytes());

    format!(
        r#"{SOAP_NS}<s:Header><wsse:Security xmlns:wsse="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd"><wsse:UsernameToken><wsse:Username>{username}</wsse:Username><wsse:Password Type="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest">{digest_b64}</wsse:Password><wsse:Nonce EncodingType="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary">{nonce_b64}</wsse:Nonce><wsu:Created xmlns:wsu="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd">{created}</wsu:Created></wsse:UsernameToken></wsse:Security></s:Header><s:Body>{body_inner}</s:Body></s:Envelope>"#,
        username = xml_escape(username),
    )
}

pub fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Sends an ONVIF SOAP 1.2 POST request with WS-UsernameToken PasswordDigest and HTTP Digest fallback.
pub async fn send_onvif_soap(
    xaddr: &str,
    username: &str,
    password: &str,
    body_inner: &str,
) -> Result<String, AppError> {
    send_onvif_soap_with_timeout(
        xaddr,
        username,
        password,
        body_inner,
        Duration::from_secs(4),
    )
    .await
}

fn is_onvif_auth_fault(body: &str) -> bool {
    let low = body.to_ascii_lowercase();
    low.contains("notauthorized")
        || low.contains("failedauthentication")
        || low.contains("invalidsecuritytoken")
        || low.contains("sender not authorized")
}

/// Sends an ONVIF SOAP 1.2 POST request with a custom HTTP timeout (e.g., 20s for `PullMessages`).
pub async fn send_onvif_soap_with_timeout(
    xaddr: &str,
    username: &str,
    password: &str,
    body_inner: &str,
    timeout: Duration,
) -> Result<String, AppError> {
    let url = validate_probe_url(xaddr)?;
    let host = url
        .host_str()
        .ok_or_else(|| AppError::BadRequest("URL ONVIF thiếu địa chỉ máy chủ".into()))?;
    let _ = resolve_and_validate_probe_host(host).await?;
    let envelope = build_soap_envelope(username, password, body_inner);
    let headers = vec![(
        "content-type".to_string(),
        "application/soap+xml; charset=utf-8".to_string(),
    )];
    let resp = send_http_request_with_policy(
        Method::POST,
        url.as_str(),
        &headers,
        envelope.clone().into_bytes(),
        timeout,
        RedirectSsrfPolicy::CameraProbe,
    )
    .await?;

    if resp.status == StatusCode::UNAUTHORIZED {
        if !username.is_empty()
            && let Some(www_auth) = resp
                .headers
                .get("www-authenticate")
                .and_then(|v| v.to_str().ok())
            && let Some(digest_hdr) =
                build_digest_auth_header(www_auth, "POST", url.path(), username, password)
        {
            let auth_headers = vec![
                (
                    "content-type".to_string(),
                    "application/soap+xml; charset=utf-8".to_string(),
                ),
                ("authorization".to_string(), digest_hdr),
            ];
            let retry = send_http_request_with_policy(
                Method::POST,
                url.as_str(),
                &auth_headers,
                envelope.into_bytes(),
                timeout,
                RedirectSsrfPolicy::CameraProbe,
            )
            .await?;
            if retry.status.is_success() {
                return Ok(retry.body);
            }
            if retry.status == StatusCode::UNAUTHORIZED || is_onvif_auth_fault(&retry.body) {
                return Err(AppError::Unauthorized(
                    "Camera từ chối tài khoản hoặc mật khẩu ONVIF (HTTP 401)".into(),
                ));
            }
            return Err(AppError::BadGateway(format!(
                "ONVIF từ chối xác thực ({}): {}",
                retry.status, retry.body
            )));
        }
        return Err(AppError::Unauthorized(
            "Camera từ chối thông tin đăng nhập ONVIF (HTTP 401)".into(),
        ));
    }

    if !resp.status.is_success() {
        if is_onvif_auth_fault(&resp.body) {
            return Err(AppError::Unauthorized(
                "Camera từ chối tài khoản hoặc mật khẩu ONVIF (WS-Security 401)".into(),
            ));
        }
        return Err(AppError::BadGateway(format!(
            "ONVIF trả về mã lỗi HTTP {}",
            resp.status
        )));
    }
    Ok(resp.body)
}

pub fn extract_first_tag_value(xml: &str, tag_local: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut in_target = false;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                in_target = name.eq_ignore_ascii_case(tag_local);
            }
            Ok(Event::Text(e)) if in_target => {
                if let Ok(t) = e.unescape() {
                    let s = t.trim();
                    if !s.is_empty() {
                        return Some(s.to_string());
                    }
                }
            }
            Ok(Event::End(_)) => in_target = false,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

pub fn parse_device_info(xml: &str) -> (String, String) {
    let mfg = extract_first_tag_value(xml, "Manufacturer").unwrap_or_default();
    let model = extract_first_tag_value(xml, "Model").unwrap_or_default();
    (mfg, model)
}

#[derive(Debug, Clone)]
pub struct ParsedCapabilities {
    pub media_xaddr: Option<String>,
    pub ptz_xaddr: Option<String>,
    pub events_xaddr: Option<String>,
}

/// Parses ONVIF `GetCapabilities` or `GetServices` XML to discover Media, PTZ, and Events XAddrs.
pub fn parse_capabilities_or_services(xml: &str) -> ParsedCapabilities {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut stack: Vec<String> = Vec::new();
    let mut buf = Vec::new();
    let mut out = ParsedCapabilities {
        media_xaddr: None,
        ptz_xaddr: None,
        events_xaddr: None,
    };
    let mut current_namespace = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                stack.push(name);
            }
            Ok(Event::Text(e)) => {
                if let (Some(curr), Ok(text)) = (stack.last(), e.unescape()) {
                    let val = text.trim();
                    if curr.eq_ignore_ascii_case("Namespace") {
                        current_namespace = val.to_ascii_lowercase();
                    } else if curr.eq_ignore_ascii_case("XAddr") && !val.is_empty() {
                        let parent = stack
                            .iter()
                            .rev()
                            .nth(1)
                            .map(|s| s.to_ascii_lowercase())
                            .unwrap_or_default();
                        if parent == "media" || current_namespace.contains("/media/") {
                            if out.media_xaddr.is_none() {
                                out.media_xaddr = Some(val.to_string());
                            }
                        } else if parent == "ptz" || current_namespace.contains("/ptz/") {
                            out.ptz_xaddr = Some(val.to_string());
                        } else if parent == "events" || current_namespace.contains("/events/") {
                            out.events_xaddr = Some(val.to_string());
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                if name.eq_ignore_ascii_case("Service") {
                    current_namespace.clear();
                }
                stack.pop();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

#[derive(Debug, Clone)]
pub struct ParsedMediaProfile {
    pub token: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub video_encoding: Option<String>,
    pub has_audio: bool,
}

/// Parses `GetProfiles` XML, capturing profile token, name, video resolution, video encoding, and audio presence.
pub fn parse_media_profiles(xml: &str) -> Vec<ParsedMediaProfile> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut profiles = Vec::new();
    let mut current: Option<ParsedMediaProfile> = None;
    let mut stack: Vec<String> = Vec::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                if name.eq_ignore_ascii_case("Profiles") {
                    let mut token = String::new();
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"token" {
                            token = String::from_utf8_lossy(&attr.value).to_string();
                        }
                    }
                    current = Some(ParsedMediaProfile {
                        token,
                        name: String::new(),
                        width: 0,
                        height: 0,
                        video_encoding: None,
                        has_audio: false,
                    });
                } else if (name.eq_ignore_ascii_case("AudioEncoderConfiguration")
                    || name.eq_ignore_ascii_case("AudioSourceConfiguration"))
                    && let Some(ref mut p) = current
                {
                    p.has_audio = true;
                }
                stack.push(name);
            }
            Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                if (name.eq_ignore_ascii_case("AudioEncoderConfiguration")
                    || name.eq_ignore_ascii_case("AudioSourceConfiguration"))
                    && let Some(ref mut p) = current
                {
                    p.has_audio = true;
                }
            }
            Ok(Event::Text(e)) => {
                if let (Some(p), Some(curr), Ok(text)) =
                    (current.as_mut(), stack.last(), e.unescape())
                {
                    let val = text.trim();
                    let parent = stack
                        .iter()
                        .rev()
                        .nth(1)
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    if curr.eq_ignore_ascii_case("Name") && parent == "profiles" {
                        p.name = val.to_string();
                    } else if curr.eq_ignore_ascii_case("Encoding")
                        && parent.starts_with("videoencoder")
                        && !val.is_empty()
                    {
                        p.video_encoding = Some(val.to_string());
                    } else if curr.eq_ignore_ascii_case("Width") && parent == "resolution" {
                        p.width = val.parse().unwrap_or(p.width);
                    } else if curr.eq_ignore_ascii_case("Height") && parent == "resolution" {
                        p.height = val.parse().unwrap_or(p.height);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                stack.pop();
                if name.eq_ignore_ascii_case("Profiles")
                    && let Some(p) = current.take()
                    && !p.token.is_empty()
                {
                    profiles.push(p);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    profiles
}

/// Returns `true` if the ONVIF profile uses JPEG/MJPEG video encoding.
pub fn is_mjpeg_profile(video_encoding: Option<&str>, name: &str, token: &str) -> bool {
    if let Some(enc) = video_encoding {
        let low = enc.trim().to_ascii_lowercase();
        if matches!(low.as_str(), "jpeg" | "mjpeg" | "mjpg") {
            return true;
        }
    } else {
        let name_low = name.to_ascii_lowercase();
        let tok_low = token.to_ascii_lowercase();
        if name_low.contains("jpeg")
            || name_low.contains("mjpeg")
            || tok_low.contains("jpeg")
            || tok_low.contains("mjpeg")
        {
            return true;
        }
    }
    false
}

fn video_encoding_rank(enc: Option<&str>) -> u8 {
    match enc.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("h264" | "avc" | "h265" | "hevc") => 2,
        None => 1,
        Some(_) => 0,
    }
}

/// Selects `(main_rtsp_url, sub_rtsp_url, snapshot_url)` from ONVIF profiles,
/// strictly excluding JPEG/MJPEG streams from `main_rtsp_url` and `sub_rtsp_url`
/// while preserving any MJPEG RTSP profile URI as a fallback `snapshot_url`.
pub fn select_best_profile_streams(
    profiles: &[OnvifProfileDto],
) -> (Option<String>, Option<String>, Option<String>) {
    let mut video_profiles: Vec<&OnvifProfileDto> = profiles
        .iter()
        .filter(|p| {
            p.rtsp_url.is_some()
                && !is_mjpeg_profile(p.video_encoding.as_deref(), &p.name, &p.token)
        })
        .collect();
    video_profiles.sort_by(|a, b| {
        let px_a = u64::from(a.width) * u64::from(a.height);
        let px_b = u64::from(b.width) * u64::from(b.height);
        video_encoding_rank(b.video_encoding.as_deref())
            .cmp(&video_encoding_rank(a.video_encoding.as_deref()))
            .then_with(|| px_b.cmp(&px_a))
    });

    let main_rtsp_url = video_profiles.first().and_then(|p| p.rtsp_url.clone());
    let sub_rtsp_url = if video_profiles.len() >= 2 {
        video_profiles
            .last()
            .and_then(|p| p.rtsp_url.clone())
            .filter(|u| Some(u) != main_rtsp_url.as_ref())
    } else {
        None
    };

    let mjpeg_fallback_rtsp = profiles
        .iter()
        .find(|p| {
            p.rtsp_url.is_some() && is_mjpeg_profile(p.video_encoding.as_deref(), &p.name, &p.token)
        })
        .and_then(|p| p.rtsp_url.clone());

    let snapshot_url = profiles
        .iter()
        .find_map(|p| p.snapshot_url.clone())
        .or(mjpeg_fallback_rtsp);

    (main_rtsp_url, sub_rtsp_url, snapshot_url)
}

/// Rewrites the host of a camera-returned ONVIF/RTSP/snapshot URI to `base_host`
/// (wrapping IPv6 literals via [`format_url_host`]), preserving any explicit port, path,
/// and query string while only applying `fallback_port` when `raw_uri` has no explicit port.
pub fn rewrite_uri_host(base_host: &str, fallback_port: Option<u16>, raw_uri: &str) -> String {
    let trimmed = raw_uri.trim();
    let url_host = format_url_host(base_host);
    if let Ok(mut parsed) = Url::parse(trimmed) {
        let _ = parsed.set_host(Some(&url_host));
        if parsed.port().is_none()
            && let Some(port) = fallback_port
        {
            let _ = parsed.set_port(Some(port));
        }
        return parsed.to_string();
    }
    trimmed.to_string()
}

/// Executes full Tier 2 ONVIF SOAP probing against a camera host/IP and port.
pub async fn probe_onvif_device(
    ip: &str,
    port: u16,
    username: &str,
    password: &str,
) -> Result<OnvifProbeOutcome, AppError> {
    let url_host = format_url_host(ip);
    let device_xaddr = format!("http://{url_host}:{port}/onvif/device_service");
    let info_xml = send_onvif_soap(
        &device_xaddr,
        username,
        password,
        "<tds:GetDeviceInformation/>",
    )
    .await?;
    let (manufacturer, model) = parse_device_info(&info_xml);

    let caps_xml = send_onvif_soap(
        &device_xaddr,
        username,
        password,
        "<tds:GetCapabilities><tds:Category>All</tds:Category></tds:GetCapabilities>",
    )
    .await
    .unwrap_or_default();
    let mut caps = parse_capabilities_or_services(&caps_xml);
    if caps.media_xaddr.is_none()
        && let Ok(services_xml) = send_onvif_soap(
            &device_xaddr,
            username,
            password,
            "<tds:GetServices><tds:IncludeCapability>false</tds:IncludeCapability></tds:GetServices>",
        )
        .await
    {
        caps = parse_capabilities_or_services(&services_xml);
    }

    let media_xaddr = caps
        .media_xaddr
        .map(|u| rewrite_uri_host(ip, Some(port), &u))
        .unwrap_or_else(|| format!("http://{url_host}:{port}/onvif/media_service"));
    let ptz_xaddr = caps.ptz_xaddr.map(|u| rewrite_uri_host(ip, Some(port), &u));
    let events_xaddr = caps
        .events_xaddr
        .map(|u| rewrite_uri_host(ip, Some(port), &u));

    let profiles_xml =
        send_onvif_soap(&media_xaddr, username, password, "<trt:GetProfiles/>").await?;
    let parsed_profiles = parse_media_profiles(&profiles_xml);
    if parsed_profiles.is_empty() {
        return Err(AppError::BadGateway(
            "ONVIF không trả về Media Profile nào".into(),
        ));
    }

    let has_audio = parsed_profiles.iter().any(|p| p.has_audio);
    let mut out_profiles = Vec::with_capacity(parsed_profiles.len());

    for p in parsed_profiles {
        let stream_req = format!(
            "<trt:GetStreamUri><trt:StreamSetup><tt:Stream>RTP-Unicast</tt:Stream><tt:Transport><tt:Protocol>RTSP</tt:Protocol></tt:Transport></trt:StreamSetup><trt:ProfileToken>{}</trt:ProfileToken></trt:GetStreamUri>",
            xml_escape(&p.token)
        );
        let rtsp_url = send_onvif_soap(&media_xaddr, username, password, &stream_req)
            .await
            .ok()
            .and_then(|xml| extract_first_tag_value(&xml, "Uri"))
            .map(|uri| rewrite_uri_host(ip, None, &uri));

        let snap_req = format!(
            "<trt:GetSnapshotUri><trt:ProfileToken>{}</trt:ProfileToken></trt:GetSnapshotUri>",
            xml_escape(&p.token)
        );
        let snapshot_url = send_onvif_soap(&media_xaddr, username, password, &snap_req)
            .await
            .ok()
            .and_then(|xml| extract_first_tag_value(&xml, "Uri"))
            .map(|uri| rewrite_uri_host(ip, None, &uri));

        out_profiles.push(OnvifProfileDto {
            token: p.token,
            name: p.name,
            width: p.width,
            height: p.height,
            video_encoding: p.video_encoding,
            rtsp_url,
            snapshot_url,
        });
    }

    // Sort highest pixel count first (H.264/H.265 prioritized ahead of JPEG/MJPEG)
    out_profiles.sort_by(|a, b| {
        let px_a = u64::from(a.width) * u64::from(a.height);
        let px_b = u64::from(b.width) * u64::from(b.height);
        let mjpeg_a = is_mjpeg_profile(a.video_encoding.as_deref(), &a.name, &a.token);
        let mjpeg_b = is_mjpeg_profile(b.video_encoding.as_deref(), &b.name, &b.token);
        mjpeg_a.cmp(&mjpeg_b).then_with(|| px_b.cmp(&px_a))
    });

    let (main_rtsp_url, sub_rtsp_url, snapshot_url) = select_best_profile_streams(&out_profiles);

    let has_ptz = if let Some(ref px) = ptz_xaddr {
        send_onvif_soap(px, username, password, "<tptz:GetNodes/>")
            .await
            .is_ok()
            || !px.is_empty()
    } else {
        false
    };

    Ok(OnvifProbeOutcome {
        manufacturer,
        model,
        device_xaddr,
        media_xaddr,
        ptz_xaddr,
        events_xaddr,
        has_ptz,
        has_audio,
        main_rtsp_url,
        sub_rtsp_url,
        snapshot_url,
        profiles: out_profiles,
    })
}
