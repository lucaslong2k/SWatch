use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::IpNet;
use url::Url;

use super::api_response::AppError;

const MAX_SCAN_TARGET_IPS: usize = 1024;

/// Returns `true` strictly for RFC1918 private LAN IPv4 ranges (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`).
/// Rejects public IPs, CGNAT (`100.64.0.0/10`), loopback, link-local/metadata, multicast, and reserved ranges.
pub fn is_rfc1918_private_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
}

/// Checks whether an IPv4 address is allowed for camera probing (allows LAN RFC1918 + public IPs,
/// blocks loopback, unspecified `0.0.0.0/8`, link-local/cloud metadata `169.254.0.0/16`, multicast, broadcast).
pub fn is_probe_ipv4_safe(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    // 0.0.0.0/8 (unspecified / "this network")
    if o[0] == 0 {
        return false;
    }
    // 127.0.0.0/8 (loopback)
    if o[0] == 127 {
        return false;
    }
    // 169.254.0.0/16 (link-local & cloud metadata 169.254.169.254)
    if o[0] == 169 && o[1] == 254 {
        return false;
    }
    // 224.0.0.0/4 (multicast) & 240.0.0.0/4 (reserved/broadcast)
    if o[0] >= 224 {
        return false;
    }
    true
}

/// Checks whether an IPv6 address is allowed for camera probing.
/// Blocks loopback (`::1`), unspecified (`::`), link-local (`fe80::/10`), ULA (`fc00::/7`),
/// multicast (`ff00::/8`), and unwraps IPv4-mapped IPv6 addresses (`::ffff:x.x.x.x`).
pub fn is_probe_ipv6_safe(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_probe_ipv4_safe(v4);
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let segs = ip.segments();
    // fe80::/10 link-local
    if (segs[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // fc00::/7 unique local address (ULA)
    if (segs[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    true
}

pub fn is_probe_ip_safe(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_probe_ipv4_safe(v4),
        IpAddr::V6(v6) => is_probe_ipv6_safe(v6),
    }
}

/// Detects integer/hex/octal/shorthand IPv4 bypass tricks like `2130706433`, `0x7f000001`, `0177.0.0.1`, `127.1`.
fn looks_like_obfuscated_numeric_host(host: &str) -> bool {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".localdomain") {
        return true;
    }
    // Pure integer or hex literal
    if lower.starts_with("0x") && lower[2..].chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    if lower.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    // Dotted numeric parts that aren't clean standard 4-octet decimal IPv4
    let parts: Vec<&str> = lower.split('.').collect();
    if (2..=4).contains(&parts.len())
        && parts.iter().all(|p| {
            !p.is_empty()
                && (p.starts_with("0x")
                    || (p.len() > 1 && p.starts_with('0') && p.chars().all(|c| c.is_ascii_digit()))
                    || p.chars().all(|c| c.is_ascii_digit()))
        })
    {
        if parts.len() != 4 {
            return true;
        }
        if parts.iter().any(|p| p.starts_with("0x") || (p.len() > 1 && p.starts_with('0'))) {
            return true;
        }
    }
    false
}

/// Validates a host/IP string before probing a camera or building a probe URL.
pub fn validate_probe_host(raw_host: &str) -> Result<String, AppError> {
    let clean = raw_host.trim().trim_start_matches('[').trim_end_matches(']');
    if looks_like_obfuscated_numeric_host(clean) {
        return Err(AppError::Forbidden(
            "Địa chỉ đích bị chặn bởi bộ lọc chống SSRF".into(),
        ));
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        if !is_probe_ip_safe(ip) {
            return Err(AppError::Forbidden(format!(
                "Địa chỉ IP '{ip}' không được phép dò quét (SSRF guard)"
            )));
        }
        return Ok(ip.to_string());
    }
    // Hostname validation: allow valid LAN/DNS hostnames without whitespace or control chars
    if clean.contains(char::is_whitespace)
        || clean.contains('/')
        || clean.contains('@')
        || clean.contains('\\')
    {
        return Err(AppError::BadRequest("Tên máy chủ camera không hợp lệ".into()));
    }
    Ok(clean.to_string())
}

fn parse_strict_ipv4(raw: &str) -> Result<Ipv4Addr, AppError> {
    let trimmed = raw.trim();
    if looks_like_obfuscated_numeric_host(trimmed) {
        return Err(AppError::Forbidden(
            "Địa chỉ IP bị chặn bởi bộ lọc chống SSRF".into(),
        ));
    }
    trimmed
        .parse::<Ipv4Addr>()
        .map_err(|_| AppError::BadRequest("Định dạng IP, dải IP hoặc CIDR không hợp lệ".into()))
}

fn expand_single_scan_token(token: &str) -> Result<Vec<Ipv4Addr>, AppError> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    // 1. CIDR (`192.168.1.0/24`)
    if trimmed.contains('/') {
        let net: IpNet = trimmed
            .parse()
            .map_err(|_| AppError::BadRequest("Định dạng IP, dải IP hoặc CIDR không hợp lệ".into()))?;
        return match net {
            IpNet::V4(v4net) => {
                if v4net.prefix_len() < 22 {
                    return Err(AppError::BadRequest(
                        "Dải quét tối đa là /22 (1024 địa chỉ)".into(),
                    ));
                }
                let mut hosts: Vec<Ipv4Addr> = v4net
                    .hosts()
                    .filter(|ip| is_probe_ipv4_safe(*ip))
                    .collect();
                if hosts.is_empty() && is_probe_ipv4_safe(v4net.addr()) {
                    hosts.push(v4net.addr());
                }
                if hosts.is_empty() {
                    return Err(AppError::Forbidden(
                        "Dải mạng bị chặn bởi bộ lọc chống SSRF".into(),
                    ));
                }
                Ok(hosts)
            }
            IpNet::V6(_) => Err(AppError::BadRequest(
                "Quét dải chỉ hỗ trợ IPv4 CIDR (VD: 192.168.1.0/24)".into(),
            )),
        };
    }

    // 2 & 3. IPv4 range (`a.b.c.1-50` or `a.b.c.1-a.b.c.50`)
    if let Some((left_raw, right_raw)) = trimmed.split_once('-') {
        let left = left_raw.trim();
        let right = right_raw.trim();
        if right.is_empty() || right.contains('-') {
            return Err(AppError::BadRequest(
                "Định dạng dải IP không hợp lệ (VD: 10.12.25.1-50 hoặc 192.168.1.10-192.168.1.50)"
                    .into(),
            ));
        }
        let start_ip = parse_strict_ipv4(left)?;
        let end_ip = if !right.contains('.') {
            let end_octet: u8 = right.parse().map_err(|_| {
                AppError::BadRequest(
                    "Định dạng dải IP rút gọn không hợp lệ (octet cuối phải từ 0-255)".into(),
                )
            })?;
            let o = start_ip.octets();
            if o[3] > end_octet {
                return Err(AppError::BadRequest(
                    "IP bắt đầu không được lớn hơn IP kết thúc trong dải quét".into(),
                ));
            }
            Ipv4Addr::new(o[0], o[1], o[2], end_octet)
        } else {
            parse_strict_ipv4(right)?
        };

        let start_u32 = u32::from(start_ip);
        let end_u32 = u32::from(end_ip);
        if start_u32 > end_u32 {
            return Err(AppError::BadRequest(
                "IP bắt đầu không được lớn hơn IP kết thúc trong dải quét".into(),
            ));
        }
        let span = (end_u32 - start_u32) as usize + 1;
        if span > MAX_SCAN_TARGET_IPS {
            return Err(AppError::BadRequest(format!(
                "Dải quét vượt quá giới hạn tối đa {MAX_SCAN_TARGET_IPS} địa chỉ IP"
            )));
        }
        let mut out = Vec::with_capacity(span);
        for v in start_u32..=end_u32 {
            let ip = Ipv4Addr::from(v);
            if !is_probe_ipv4_safe(ip) {
                return Err(AppError::Forbidden(format!(
                    "Địa chỉ IP '{ip}' bị chặn bởi bộ lọc chống SSRF"
                )));
            }
            out.push(ip);
        }
        return Ok(out);
    }

    // 4. Single IPv4
    let ip = parse_strict_ipv4(trimmed)?;
    if !is_probe_ipv4_safe(ip) {
        return Err(AppError::Forbidden(format!(
            "Địa chỉ IP '{ip}' bị chặn bởi bộ lọc chống SSRF"
        )));
    }
    Ok(vec![ip])
}

/// Validates a scan target accepting single IPv4, IPv4 CIDR (`/22..=/32`),
/// short IPv4 ranges (`10.12.25.1-50`), full IPv4 ranges (`192.168.1.10-192.168.1.50`),
/// and comma-separated lists (bounded to max 1024 unique SSRF-safe IPs).
pub fn validate_scan_target(raw: &str) -> Result<Vec<Ipv4Addr>, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest(
            "Mục tiêu quét mạng không được để trống".into(),
        ));
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        let expanded = expand_single_scan_token(token)?;
        for ip in expanded {
            if seen.insert(ip) {
                out.push(ip);
                if out.len() > MAX_SCAN_TARGET_IPS {
                    return Err(AppError::BadRequest(format!(
                        "Tổng số địa chỉ quét vượt quá giới hạn tối đa {MAX_SCAN_TARGET_IPS} IP"
                    )));
                }
            }
        }
    }

    if out.is_empty() {
        return Err(AppError::BadRequest(
            "Định dạng IP, dải IP hoặc CIDR không hợp lệ".into(),
        ));
    }
    Ok(out)
}

/// Validates a camera HTTP/HTTPS/RTSP/RTSPS URL against SSRF rules.
pub fn validate_probe_url(raw_url: &str) -> Result<Url, AppError> {
    let url = Url::parse(raw_url.trim())
        .map_err(|e| AppError::BadRequest(format!("URL không hợp lệ: {e}")))?;
    match url.scheme() {
        "http" | "https" | "rtsp" | "rtsps" => {}
        other => {
            return Err(AppError::Forbidden(format!(
                "Giao thức '{other}' không được phép (chỉ hỗ trợ http/https/rtsp/rtsps)"
            )));
        }
    }
    let host = url
        .host_str()
        .ok_or_else(|| AppError::BadRequest("URL thiếu địa chỉ máy chủ".into()))?;
    validate_probe_host(host)?;
    Ok(url)
}

/// Checks whether an IPv4 address is allowed for outbound plugins/notifiers/S3 endpoints.
/// Allows localhost (`127.0.0.1` for local AI sidecars/Zalo Bridge/MinIO) and RFC1918 LAN,
/// while strictly blocking cloud metadata (`169.254.0.0/16`), `0.0.0.0/8`, multicast, and broadcast.
pub fn is_outbound_ipv4_safe(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    if o[0] == 0 {
        return false;
    }
    if o[0] == 169 && o[1] == 254 {
        return false;
    }
    if o[0] >= 224 {
        return false;
    }
    true
}

/// Checks whether an IPv6 address is safe for outbound plugin/notifier services.
pub fn is_outbound_ipv6_safe(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_outbound_ipv4_safe(v4);
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let segs = ip.segments();
    // Block fe80::/10 link-local / cloud metadata range
    (segs[0] & 0xffc0) != 0xfe80
}

fn looks_like_obfuscated_numeric_ip_only(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    if lower.starts_with("0x") && lower[2..].chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    if lower.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let parts: Vec<&str> = lower.split('.').collect();
    if (2..=4).contains(&parts.len())
        && parts.iter().all(|p| {
            !p.is_empty()
                && (p.starts_with("0x") || p.chars().all(|c| c.is_ascii_digit()))
        })
    {
        if parts.len() != 4 {
            return true;
        }
        if parts
            .iter()
            .any(|p| p.starts_with("0x") || (p.len() > 1 && p.starts_with('0')))
        {
            return true;
        }
    }
    false
}

/// Validates an external plugin, notification webhook/bridge, or S3/R2 HTTP/HTTPS endpoint URL.
/// Permits `http`/`https` LAN and `localhost`/`127.0.0.1` sidecars while blocking `169.254.0.0/16` metadata,
/// `0.0.0.0/8`, obfuscated IP literals, and non-HTTP schemes.
pub fn validate_outbound_service_url(raw_url: &str) -> Result<Url, AppError> {
    validate_outbound_service_url_schemes(raw_url, &["http", "https"])
}

/// Same SSRF checks as [`validate_outbound_service_url`] with an explicit scheme allow-list
/// (e.g. `mqtt`/`mqtts` for MQTT broker plugins).
pub fn validate_outbound_service_url_schemes(
    raw_url: &str,
    allowed_schemes: &[&str],
) -> Result<Url, AppError> {
    let url = Url::parse(raw_url.trim())
        .map_err(|e| AppError::BadRequest(format!("URL dịch vụ không hợp lệ: {e}")))?;
    if !allowed_schemes.contains(&url.scheme()) {
        return Err(AppError::Forbidden(format!(
            "Giao thức '{}' không được phép cho plugin/kênh thông báo (cho phép: {})",
            url.scheme(),
            allowed_schemes.join(", ")
        )));
    }
    let raw_host = url
        .host_str()
        .ok_or_else(|| AppError::BadRequest("URL dịch vụ thiếu địa chỉ máy chủ".into()))?;
    let clean = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if clean.is_empty()
        || clean.contains(char::is_whitespace)
        || clean.contains('/')
        || clean.contains('@')
        || clean.contains('\\')
        || looks_like_obfuscated_numeric_ip_only(clean)
    {
        return Err(AppError::Forbidden(
            "Địa chỉ dịch vụ đích bị chặn bởi bộ lọc bảo vệ SSRF".into(),
        ));
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        let allowed = match ip {
            IpAddr::V4(v4) => is_outbound_ipv4_safe(v4),
            IpAddr::V6(v6) => is_outbound_ipv6_safe(v6),
        };
        if !allowed {
            return Err(AppError::Forbidden(format!(
                "Địa chỉ IP '{ip}' bị chặn bởi bộ lọc bảo vệ SSRF"
            )));
        }
    }
    Ok(url)
}
