use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use ipnet::IpNet;
use url::Url;

use super::api_response::AppError;

const MAX_SCAN_TARGET_IPS: usize = 1024;
const DNS_RESOLVE_TIMEOUT: Duration = Duration::from_millis(3_000);

/// Returns `true` strictly for RFC1918 private LAN IPv4 ranges (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`).
/// Rejects public IPs, CGNAT (`100.64.0.0/10`), loopback, link-local/metadata, multicast, and reserved ranges.
pub fn is_rfc1918_private_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

/// Returns `true` for RFC 6598 CGNAT / Tailscale IPv4 addresses (`100.64.0.0/10`).
pub fn is_cgnat_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

/// Checks whether an IPv4 address is allowed for camera probing:
/// strictly RFC1918 LAN (`10/8`, `172.16/12`, `192.168/16`) or CGNAT/Tailscale (`100.64/10`).
/// Blocks `0.0.0.0/8`, `127.0.0.0/8`, `169.254.0.0/16`, `224.0.0.0/4+`, and all public internet IPv4.
pub fn is_probe_ipv4_safe(ip: Ipv4Addr) -> bool {
    is_rfc1918_private_ipv4(ip) || is_cgnat_ipv4(ip)
}

/// Checks whether an IPv6 address is allowed for camera probing.
/// Unwraps IPv4-mapped IPv6 (`::ffff:x.x.x.x`) into [`is_probe_ipv4_safe`],
/// blocks loopback (`::1`), unspecified (`::`), multicast (`ff00::/8`), link-local (`fe80::/10`),
/// and all global public IPv6 (`2000::/3`), allowing strictly ULA `fc00::/7` (including Tailscale `4via6`).
pub fn is_probe_ipv6_safe(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_probe_ipv4_safe(v4);
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let segs = ip.segments();
    // Strictly allow ULA fc00::/7 (fc00::/8 and fd00::/8, including Tailscale 4via6 fd7a:115c:a1e0::/48)
    (segs[0] & 0xfe00) == 0xfc00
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
        if parts
            .iter()
            .any(|p| p.starts_with("0x") || (p.len() > 1 && p.starts_with('0')))
        {
            return true;
        }
    }
    false
}

/// Validates an RFC 1123 hostname (e.g. `192-168-1-61-via-1`, `192-168-1-61-via-1.tail059677.ts.net`, `cam-cong.local`).
/// Rejects `localhost`, obfuscated numeric IPs, pure numeric+dot strings, and invalid labels.
pub fn is_valid_rfc1123_hostname(raw: &str) -> bool {
    let clean = raw.trim().trim_start_matches('[').trim_end_matches(']');
    if clean.is_empty() || clean.len() > 253 {
        return false;
    }
    if looks_like_obfuscated_numeric_host(clean) {
        return false;
    }
    if clean.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return false;
    }
    clean.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Formats a host/IP for safe URL authority interpolation, wrapping IPv6 literals in `[...]`.
pub fn format_url_host(raw_host: &str) -> String {
    let clean = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if clean.parse::<Ipv6Addr>().is_ok() {
        format!("[{clean}]")
    } else {
        clean.to_string()
    }
}

/// Validates a host/IP string before probing a camera or building a probe URL.
pub fn validate_probe_host(raw_host: &str) -> Result<String, AppError> {
    let clean = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if clean.is_empty() {
        return Err(AppError::BadRequest(
            "Tên máy chủ camera không hợp lệ".into(),
        ));
    }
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
    if !is_valid_rfc1123_hostname(clean) {
        return Err(AppError::BadRequest(
            "Tên máy chủ camera không hợp lệ".into(),
        ));
    }
    Ok(clean.to_string())
}

/// Validates a probe host and resolves hostnames asynchronously (3 s hard timeout) via dual-stack DNS,
/// rejecting DNS failures (`422`) and any resolved IP outside [`is_probe_ip_safe`] (`403` DNS-rebinding guard).
pub async fn resolve_and_validate_probe_host(
    raw_host: &str,
) -> Result<(String, Vec<IpAddr>), AppError> {
    let clean = validate_probe_host(raw_host)?;
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return Ok((clean, vec![ip]));
    }
    let addrs = tokio::time::timeout(
        DNS_RESOLVE_TIMEOUT,
        tokio::net::lookup_host((clean.as_str(), 80)),
    )
    .await
    .map_err(|_| {
        AppError::Unprocessable(format!(
            "Không phân giải được tên máy camera '{clean}' qua DNS nội bộ/VPN"
        ))
    })?
    .map_err(|_| {
        AppError::Unprocessable(format!(
            "Không phân giải được tên máy camera '{clean}' qua DNS nội bộ/VPN"
        ))
    })?;

    let mut ips = Vec::new();
    for sock in addrs {
        let ip = sock.ip();
        if !is_probe_ip_safe(ip) {
            return Err(AppError::Forbidden(format!(
                "Tên máy '{clean}' phân giải về địa chỉ '{ip}' bị chặn bởi bộ lọc chống SSRF"
            )));
        }
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    if ips.is_empty() {
        return Err(AppError::Unprocessable(format!(
            "Không phân giải được tên máy camera '{clean}' qua DNS nội bộ/VPN"
        )));
    }
    Ok((clean, ips))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ScanTargetSpec {
    Ipv4(Ipv4Addr),
    Ipv6(Ipv6Addr),
    Hostname(String),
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

fn is_ipv4_range_lhs(left: &str) -> bool {
    let trimmed = left.trim();
    trimmed.parse::<Ipv4Addr>().is_ok()
        || (trimmed.contains('.') && looks_like_obfuscated_numeric_host(trimmed))
}

fn expand_ipv4_range(left_raw: &str, right_raw: &str) -> Result<Vec<Ipv4Addr>, AppError> {
    let left = left_raw.trim();
    let right = right_raw.trim();
    if right.is_empty() || right.contains('-') {
        return Err(AppError::BadRequest(
            "Định dạng dải IP không hợp lệ (VD: 10.20.30.1-50 hoặc 192.168.1.10-192.168.1.50)"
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
    Ok(out)
}

fn expand_single_scan_spec(token: &str) -> Result<Vec<ScanTargetSpec>, AppError> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    // 1. CIDR (`192.168.1.0/24` or single `/128` IPv6 ULA)
    if trimmed.contains('/') {
        let net: IpNet = trimmed.parse().map_err(|_| {
            AppError::BadRequest("Định dạng IP, dải IP hoặc CIDR không hợp lệ".into())
        })?;
        return match net {
            IpNet::V4(v4net) => {
                if v4net.prefix_len() < 22 {
                    return Err(AppError::BadRequest(
                        "Dải quét tối đa là /22 (1024 địa chỉ)".into(),
                    ));
                }
                let mut hosts: Vec<Ipv4Addr> =
                    v4net.hosts().filter(|ip| is_probe_ipv4_safe(*ip)).collect();
                if hosts.is_empty() && is_probe_ipv4_safe(v4net.addr()) {
                    hosts.push(v4net.addr());
                }
                if hosts.is_empty() {
                    return Err(AppError::Forbidden(
                        "Dải mạng bị chặn bởi bộ lọc chống SSRF".into(),
                    ));
                }
                Ok(hosts.into_iter().map(ScanTargetSpec::Ipv4).collect())
            }
            IpNet::V6(v6net) => {
                if v6net.prefix_len() != 128 {
                    return Err(AppError::BadRequest(
                        "Quét dải chỉ hỗ trợ IPv4 CIDR (/22..=/32) hoặc IPv6 đơn (/128)".into(),
                    ));
                }
                let ip = v6net.addr();
                if !is_probe_ipv6_safe(ip) {
                    return Err(AppError::Forbidden(format!(
                        "Địa chỉ IP '{ip}' bị chặn bởi bộ lọc chống SSRF"
                    )));
                }
                Ok(vec![ScanTargetSpec::Ipv6(ip)])
            }
        };
    }

    // 2. IPv4 range (`a.b.c.1-50` or `a.b.c.1-a.b.c.50`) — ONLY when left side is a 4-octet IPv4 or dotted numeric bypass
    if let Some((left_raw, right_raw)) = trimmed.split_once('-')
        && is_ipv4_range_lhs(left_raw)
    {
        return Ok(expand_ipv4_range(left_raw, right_raw)?
            .into_iter()
            .map(ScanTargetSpec::Ipv4)
            .collect());
    }

    // 3. Single IPv4, IPv6 ULA, or RFC 1123 hostname (including hyphenated Tailscale 4via6 names)
    let safe = validate_probe_host(trimmed)?;
    match safe.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => Ok(vec![ScanTargetSpec::Ipv4(v4)]),
        Ok(IpAddr::V6(v6)) => Ok(vec![ScanTargetSpec::Ipv6(v6)]),
        Err(_) => Ok(vec![ScanTargetSpec::Hostname(safe)]),
    }
}

/// Parses comma-separated scan targets supporting IPv4 CIDRs (`/22..=/32`), IPv4 ranges,
/// single IPv4/CGNAT, IPv6 ULA (including `/128`), and RFC 1123 hostnames (bounded to max 1024 unique targets).
pub fn parse_scan_target_specs(raw: &str) -> Result<Vec<ScanTargetSpec>, AppError> {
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
        let expanded = expand_single_scan_spec(token)?;
        for spec in expanded {
            if seen.insert(spec.clone()) {
                out.push(spec);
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

/// Validates a pure-IPv4 scan target accepting single IPv4, IPv4 CIDR (`/22..=/32`),
/// short IPv4 ranges (`10.20.30.1-50`), full IPv4 ranges (`192.168.1.10-192.168.1.50`),
/// and comma-separated lists (bounded to max 1024 unique SSRF-safe IPs).
pub fn validate_scan_target(raw: &str) -> Result<Vec<Ipv4Addr>, AppError> {
    parse_scan_target_specs(raw)?
        .into_iter()
        .map(|spec| match spec {
            ScanTargetSpec::Ipv4(ip) => Ok(ip),
            ScanTargetSpec::Ipv6(_) | ScanTargetSpec::Hostname(_) => Err(AppError::BadRequest(
                "Định dạng IP, dải IP hoặc CIDR không hợp lệ".into(),
            )),
        })
        .collect()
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
            !p.is_empty() && (p.starts_with("0x") || p.chars().all(|c| c.is_ascii_digit()))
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

/// Validates an outbound service URL and resolves hostnames via DNS (failing closed on DNS
/// errors/timeouts), returning the validated URL together with SSRF-safe pinned `SocketAddr`s.
pub async fn resolve_and_validate_outbound_addrs(
    raw_url: &str,
    allowed_schemes: &[&str],
) -> Result<(Url, Vec<SocketAddr>), AppError> {
    let url = validate_outbound_service_url_schemes(raw_url, allowed_schemes)?;
    let raw_host = url
        .host_str()
        .ok_or_else(|| AppError::BadRequest("URL dịch vụ thiếu địa chỉ máy chủ".into()))?;
    let clean = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = url.port_or_known_default().unwrap_or(80);
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return Ok((url, vec![SocketAddr::new(ip, port)]));
    }

    let addrs = tokio::time::timeout(DNS_RESOLVE_TIMEOUT, tokio::net::lookup_host((clean, port)))
        .await
        .map_err(|_| {
            AppError::BadGateway(format!(
                "Hết thời gian phân giải DNS cho máy chủ dịch vụ '{clean}'"
            ))
        })?
        .map_err(|_| {
            AppError::BadGateway(format!(
                "Không phân giải được tên máy dịch vụ '{clean}' qua DNS"
            ))
        })?;

    let mut pinned = Vec::new();
    for sock in addrs {
        let ip = sock.ip();
        let allowed = match ip {
            IpAddr::V4(v4) => is_outbound_ipv4_safe(v4),
            IpAddr::V6(v6) => is_outbound_ipv6_safe(v6),
        };
        if !allowed {
            return Err(AppError::Forbidden(format!(
                "Tên máy '{clean}' phân giải về địa chỉ '{ip}' bị chặn bởi bộ lọc bảo vệ SSRF"
            )));
        }
        let target = SocketAddr::new(ip, port);
        if !pinned.contains(&target) {
            pinned.push(target);
        }
    }
    if pinned.is_empty() {
        return Err(AppError::BadGateway(format!(
            "Không phân giải được địa chỉ IP hợp lệ cho máy chủ '{clean}'"
        )));
    }
    Ok((url, pinned))
}

/// Validates an outbound service URL and resolves hostnames via DNS to block DNS-rebinding
/// into cloud metadata (`169.254.0.0/16`), `0.0.0.0/8`, link-local (`fe80::/10`), or multicast.
pub async fn resolve_and_validate_outbound_url(
    raw_url: &str,
    allowed_schemes: &[&str],
) -> Result<Url, AppError> {
    resolve_and_validate_outbound_addrs(raw_url, allowed_schemes)
        .await
        .map(|(url, _)| url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zone_id_and_obfuscated_loopback_and_allows_cgnat() {
        assert!(validate_probe_host("10.20.30.1").is_ok());
        assert!(validate_probe_host("100.64.1.2").is_ok());
        assert!(validate_probe_host("fd7a:115c:a1e0::1").is_ok());
        assert!(validate_probe_host("fe80::1%eth0").is_err());
        assert!(validate_probe_host("0x7f000001").is_err());
        assert!(validate_probe_host("2130706433").is_err());
        assert!(validate_probe_host("127.0.0.1").is_err());
        assert!(validate_probe_host("169.254.169.254").is_err());
        assert!(validate_probe_url("HTTP://192.168.1.10/onvif").is_ok());
        assert!(validate_probe_url("file:///etc/passwd").is_err());

        assert!(validate_outbound_service_url("http://127.0.0.1:8000/v1/vision").is_ok());
        assert!(validate_outbound_service_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(validate_outbound_service_url("http://[::ffff:169.254.169.254]/").is_err());
        assert!(validate_outbound_service_url("http://[fe80::1]/").is_err());
        assert!(validate_outbound_service_url("http://0.0.0.0/").is_err());
    }

    #[tokio::test]
    async fn resolve_outbound_fails_closed_on_dns_error_and_pins_literal_ip() {
        assert!(
            resolve_and_validate_outbound_addrs(
                "http://nonexistent.invalid/webhook",
                &["http", "https"]
            )
            .await
            .is_err()
        );
        assert!(
            resolve_and_validate_outbound_addrs(
                "http://169.254.169.254/latest/meta-data/",
                &["http", "https"]
            )
            .await
            .is_err()
        );
        let (url, addrs) =
            resolve_and_validate_outbound_addrs("http://127.0.0.1:8000/v1/vision", &["http"])
                .await
                .unwrap();
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        assert_eq!(addrs, vec![SocketAddr::from(([127, 0, 0, 1], 8000))]);
    }
}
