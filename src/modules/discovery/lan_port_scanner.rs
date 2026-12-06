use std::collections::{HashMap, HashSet};
#[cfg(target_os = "linux")]
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use ipnet::Ipv4Net;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

use crate::utils::ssrf_guard::{
    format_url_host, is_probe_ip_safe, is_probe_ipv4_safe, is_rfc1918_private_ipv4,
};

/// Common IP camera ports including Tapo (2020) and Yoosee (5000).
pub const CAMERA_SCAN_PORTS: &[u16] = &[
    554, 8554, 80, 8080, 8000, 8899, 2020, 5000, 443, 37777, 34567,
];

const SCAN_CONCURRENCY: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanHostTarget {
    pub display_host: String,
    pub ip: IpAddr,
}

#[derive(Debug, Clone)]
pub struct LanScanHostResult {
    pub ip: String,
    pub mac: Option<String>,
    pub brand_hint: Option<String>,
    pub open_ports: Vec<u16>,
    pub rtsp_port: Option<u16>,
    pub onvif_port: Option<u16>,
    pub banner: Option<String>,
}

/// Reads Linux `/proc/net/arp` to map IPv4 address -> `(MAC, OUI vendor hint)` with zero subprocesses.
/// On non-Linux (e.g. Windows), safely returns an empty map while WS-Discovery + TCP Scan still operate.
pub fn read_arp_table() -> HashMap<String, (String, Option<String>)> {
    #[cfg(not(target_os = "linux"))]
    {
        HashMap::new()
    }

    #[cfg(target_os = "linux")]
    {
        let mut map = HashMap::new();
        let Ok(content) = fs::read_to_string("/proc/net/arp") else {
            return map;
        };
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 4 {
                let ip = cols[0].to_string();
                let mac = cols[3].to_ascii_uppercase();
                if mac != "00:00:00:00:00:00" && mac.len() >= 8 {
                    let oui = mac.replace(':', "").chars().take(6).collect::<String>();
                    let brand = oui_brand(&oui).map(ToString::to_string);
                    map.insert(ip, (mac, brand));
                }
            }
        }
        map
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn oui_brand(oui6: &str) -> Option<&'static str> {
    match oui6 {
        "BCAD01" | "C056E3" | "4CBD8F" | "44A642" | "E0509B" | "ACB927" | "18800C"
        | "C40BCB" | "54C415" | "B4A382" => Some("Hikvision"),
        "3CEF8C" | "90020A" | "08ED02" | "3CE376" | "38AF29" | "E45D51" | "A0BD1D"
        | "E0508B" => Some("Dahua"),
        "00408C" | "B8A44F" | "ACCC8E" => Some("Axis"),
        "E82725" | "000CAB" => Some("Bosch"),
        "001B9E" | "0009D2" | "E44CC7" => Some("Hanwha"),
        "EC7196" | "9CA3BA" | "EC71DB" => Some("Reolink"),
        "3C33F1" | "9C8ECD" => Some("Amcrest"),
        "000FFC" | "0002D1" => Some("Vivotek"),
        "001C27" | "0003C5" => Some("Mobotix"),
        "00126A" | "FCECDA" | "744401" => Some("Ubiquiti"),
        "F0234B" | "00626E" | "E8ABFA" => Some("Foscam"),
        "C09424" | "50C7BF" | "98DAC4" | "B0BE76" | "3C52A1" => Some("TP-Link"),
        "48EA63" | "C42F90" => Some("Uniview"),
        _ => None,
    }
}

fn is_virtual_container_iface(iface: &str) -> bool {
    let low = iface.to_ascii_lowercase();
    low == "lo"
        || low.starts_with("docker")
        || low.starts_with("br-")
        || low.starts_with("veth")
        || low.starts_with("virbr")
        || low.starts_with("cni")
        || low.starts_with("flannel")
}

fn push_net_slash24_prefixes(net: Ipv4Net, target: &mut Vec<[u8; 3]>) {
    if !is_rfc1918_private_ipv4(net.addr()) {
        return;
    }
    let prefix = net.prefix_len();
    if (22..=24).contains(&prefix) {
        let start = u32::from(net.network());
        let end = u32::from(net.broadcast());
        let mut cur = start & 0xFFFF_FF00;
        let end_base = end & 0xFFFF_FF00;
        while cur <= end_base {
            let ip = Ipv4Addr::from(cur);
            if is_rfc1918_private_ipv4(ip) {
                let o = ip.octets();
                let p = [o[0], o[1], o[2]];
                if !target.contains(&p) {
                    target.push(p);
                }
            }
            if cur == u32::MAX - 255 {
                break;
            }
            cur = cur.saturating_add(256);
        }
    } else {
        let o = net.addr().octets();
        if o[3] != 0 {
            let p = [o[0], o[1], o[2]];
            if !target.contains(&p) {
                target.push(p);
            }
        }
    }
}

/// Pure helper that builds RFC1918-only `/24` host scan targets from discovered local interfaces/routes and ARP entries.
/// Strictly blocks public IPs, CGNAT, link-local, and loopback ranges, returning an empty list if no private LAN exists.
pub fn collect_auto_lan_ips_from_candidates(
    candidates: &[(String, Ipv4Net)],
    arp: &HashMap<String, (String, Option<String>)>,
) -> Vec<Ipv4Addr> {
    let mut primary_subnets: Vec<[u8; 3]> = Vec::new();
    let mut bridge_subnets: Vec<[u8; 3]> = Vec::new();
    let mut bridge_prefix_set: HashSet<[u8; 3]> = HashSet::new();

    for (iface, net) in candidates {
        if !is_rfc1918_private_ipv4(net.addr()) {
            continue;
        }
        if is_virtual_container_iface(iface) {
            let before = bridge_subnets.len();
            push_net_slash24_prefixes(*net, &mut bridge_subnets);
            for p in &bridge_subnets[before..] {
                bridge_prefix_set.insert(*p);
            }
            let o = net.addr().octets();
            bridge_prefix_set.insert([o[0], o[1], o[2]]);
        } else {
            push_net_slash24_prefixes(*net, &mut primary_subnets);
        }
    }

    let mut arp_subnets: Vec<[u8; 3]> = Vec::new();
    for ip_str in arp.keys() {
        if let Ok(ip) = ip_str.parse::<Ipv4Addr>()
            && is_rfc1918_private_ipv4(ip)
        {
            let o = ip.octets();
            let prefix = [o[0], o[1], o[2]];
            if !bridge_prefix_set.contains(&prefix) && !arp_subnets.contains(&prefix) {
                arp_subnets.push(prefix);
            }
        }
    }
    arp_subnets.sort();

    let mut chosen: Vec<[u8; 3]> = Vec::new();
    for p in primary_subnets.into_iter().chain(arp_subnets) {
        if !chosen.contains(&p) {
            chosen.push(p);
        }
    }
    if chosen.is_empty() {
        for p in bridge_subnets {
            if !chosen.contains(&p) {
                chosen.push(p);
            }
        }
    }

    let mut ips = Vec::new();
    for [a, b, c] in chosen.into_iter().take(4) {
        for d in 1u8..=254u8 {
            let ip = Ipv4Addr::new(a, b, c, d);
            if is_rfc1918_private_ipv4(ip) && is_probe_ipv4_safe(ip) {
                ips.push(ip);
            }
        }
    }
    ips
}

#[cfg(target_os = "linux")]
fn parse_linux_hex_le_ipv4(hex_str: &str) -> Option<Ipv4Addr> {
    let raw = u32::from_str_radix(hex_str.trim(), 16).ok()?;
    let bytes = raw.to_le_bytes();
    Some(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]))
}

#[cfg(target_os = "linux")]
fn parse_linux_fib_trie_private_nets(content: &str) -> Vec<(String, Ipv4Net)> {
    let mut out = Vec::new();
    let mut last_ip: Option<Ipv4Addr> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("|-- ") {
            let ip_part = rest.split_whitespace().next().unwrap_or("");
            last_ip = ip_part.parse::<Ipv4Addr>().ok();
            continue;
        }
        if let Some(rest) = line.strip_prefix('/')
            && let Some(ip) = last_ip
        {
            let mut parts = rest.split_whitespace();
            let prefix_len = parts.next().and_then(|p| p.parse::<u8>().ok());
            let scope = parts.next().unwrap_or("");
            let rtype = parts.next().unwrap_or("");
            if let Some(plen) = prefix_len
                && (16..=30).contains(&plen)
                && rtype == "UNICAST"
                && scope != "host"
                && is_rfc1918_private_ipv4(ip)
                && let Ok(net) = Ipv4Net::new(ip, plen)
            {
                out.push(("route".to_string(), net));
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn read_linux_private_ipv4_nets() -> Vec<(String, Ipv4Net)> {
    use std::ffi::CStr;

    let mut out: Vec<(String, Ipv4Net)> = Vec::new();

    // 1. Local network interfaces via getifaddrs
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ifap) } == 0 && !ifap.is_null() {
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = unsafe { &*cur };
            let flags = ifa.ifa_flags as i32;
            if (flags & libc::IFF_LOOPBACK) == 0
                && (flags & libc::IFF_UP) != 0
                && !ifa.ifa_addr.is_null()
                && i32::from(unsafe { (*ifa.ifa_addr).sa_family }) == libc::AF_INET
            {
                let name = if ifa.ifa_name.is_null() {
                    String::new()
                } else {
                    unsafe { CStr::from_ptr(ifa.ifa_name) }
                        .to_string_lossy()
                        .into_owned()
                };
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                let prefix_len = if !ifa.ifa_netmask.is_null() {
                    let mask_sin = unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in) };
                    let mask = u32::from_be(mask_sin.sin_addr.s_addr);
                    (mask.leading_ones() as u8).clamp(8, 32)
                } else {
                    24
                };
                if is_rfc1918_private_ipv4(ip)
                    && let Ok(net) = Ipv4Net::new(ip, prefix_len)
                {
                    out.push((name, net));
                }
            }
            cur = ifa.ifa_next;
        }
        unsafe { libc::freeifaddrs(ifap) };
    }

    // 2. Main routing table `/proc/net/route`
    if let Ok(content) = fs::read_to_string("/proc/net/route") {
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 8 {
                continue;
            }
            let iface = cols[0];
            let flags = u32::from_str_radix(cols[3], 16).unwrap_or(0);
            if (flags & 0x1) == 0 {
                continue;
            }
            if let (Some(dest), Some(mask)) = (
                parse_linux_hex_le_ipv4(cols[1]),
                parse_linux_hex_le_ipv4(cols[7]),
            ) && dest != Ipv4Addr::UNSPECIFIED
                && is_rfc1918_private_ipv4(dest)
            {
                let plen = u32::from(mask).leading_ones() as u8;
                if (16..=30).contains(&plen)
                    && let Ok(net) = Ipv4Net::new(dest, plen)
                {
                    out.push((iface.to_string(), net));
                }
            }
        }
    }

    // 3. Policy routing tables (e.g. Tailscale/WireGuard subnet routes in `/proc/net/fib_trie`)
    if let Ok(trie) = fs::read_to_string("/proc/net/fib_trie") {
        out.extend(parse_linux_fib_trie_private_nets(&trie));
    }

    out
}

#[cfg(not(target_os = "linux"))]
fn read_non_linux_private_ipv4_nets() -> Vec<(String, Ipv4Net)> {
    let mut out = Vec::new();
    for probe in ["192.168.1.1:80", "10.0.0.1:80", "172.16.0.1:80"] {
        if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0")
            && sock.connect(probe).is_ok()
            && let Ok(SocketAddr::V4(local)) = sock.local_addr()
        {
            let ip = *local.ip();
            if is_rfc1918_private_ipv4(ip)
                && let Ok(net) = Ipv4Net::new(ip, 24)
            {
                out.push(("lan".to_string(), net));
            }
        }
    }
    out
}

/// Detects local RFC1918 IPv4 `/24` host targets from local network interfaces, routes, and ARP table when `target == "auto"`.
pub fn detect_auto_lan_ips(arp: &HashMap<String, (String, Option<String>)>) -> Vec<Ipv4Addr> {
    #[cfg(target_os = "linux")]
    let candidates = read_linux_private_ipv4_nets();
    #[cfg(not(target_os = "linux"))]
    let candidates = read_non_linux_private_ipv4_nets();

    collect_auto_lan_ips_from_candidates(&candidates, arp)
}

async fn check_tcp_port(ip: IpAddr, port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::new(ip, port);
    tokio::time::timeout(timeout, TcpStream::connect(addr))
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false)
}

async fn grab_rtsp_options_banner(
    display_host: &str,
    ip: IpAddr,
    port: u16,
    timeout: Duration,
) -> Option<String> {
    let addr = SocketAddr::new(ip, port);
    let mut stream = tokio::time::timeout(timeout, TcpStream::connect(addr))
        .await
        .ok()?
        .ok()?;
    let url_host = format_url_host(display_host);
    let req = format!(
        "OPTIONS rtsp://{url_host}:{port}/ RTSP/1.0\r\nCSeq: 1\r\nUser-Agent: SWatch/1.0\r\n\r\n"
    );
    let _ = tokio::time::timeout(timeout, stream.write_all(req.as_bytes())).await;
    let mut buf = [0u8; 1024];
    let n = tokio::time::timeout(timeout, stream.read(&mut buf))
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("server:") || lower.starts_with("www-authenticate:") {
            return Some(line.trim().to_string());
        }
    }
    None
}

async fn grab_http_server_banner(
    display_host: &str,
    ip: IpAddr,
    port: u16,
    timeout: Duration,
) -> Option<String> {
    let addr = SocketAddr::new(ip, port);
    let mut stream = tokio::time::timeout(timeout, TcpStream::connect(addr))
        .await
        .ok()?
        .ok()?;
    let url_host = format_url_host(display_host);
    let req = format!("GET / HTTP/1.0\r\nHost: {url_host}\r\nConnection: close\r\n\r\n");
    let _ = tokio::time::timeout(timeout, stream.write_all(req.as_bytes())).await;
    let mut buf = [0u8; 1024];
    let n = tokio::time::timeout(timeout, stream.read(&mut buf))
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("server:") || lower.starts_with("www-authenticate:") {
            return Some(line.trim().to_string());
        }
    }
    None
}

/// Scans dual-stack candidate host targets across `CAMERA_SCAN_PORTS` bounded by `Semaphore(64)`,
/// preserving each target's original `display_host` in `LanScanHostResult.ip`.
pub async fn scan_host_targets(
    targets: Vec<ScanHostTarget>,
    arp: &HashMap<String, (String, Option<String>)>,
    per_dial_timeout: Duration,
) -> Vec<LanScanHostResult> {
    let sem = Arc::new(Semaphore::new(SCAN_CONCURRENCY));
    let mut handles = Vec::with_capacity(targets.len());

    for target in targets {
        if !is_probe_ip_safe(target.ip) {
            continue;
        }
        let sem_clone = sem.clone();
        let arp_entry = arp
            .get(&target.ip.to_string())
            .or_else(|| arp.get(&target.display_host))
            .cloned();
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = sem_clone.acquire_owned().await else {
                return None;
            };
            let mut open_ports = Vec::new();
            for &port in CAMERA_SCAN_PORTS {
                if check_tcp_port(target.ip, port, per_dial_timeout).await {
                    open_ports.push(port);
                }
            }
            if open_ports.is_empty() {
                return None;
            }
            let rtsp_port = [554u16, 8554]
                .into_iter()
                .find(|p| open_ports.contains(p));
            let onvif_port = [2020u16, 5000, 80, 8000, 8080, 8899, 443]
                .into_iter()
                .find(|p| open_ports.contains(p));

            let mut banner = None;
            if let Some(rp) = rtsp_port {
                banner =
                    grab_rtsp_options_banner(&target.display_host, target.ip, rp, per_dial_timeout)
                        .await;
            }
            if banner.is_none()
                && let Some(hp) = [80u16, 8080, 8000]
                    .into_iter()
                    .find(|p| open_ports.contains(p))
            {
                banner =
                    grab_http_server_banner(&target.display_host, target.ip, hp, per_dial_timeout)
                        .await;
            }

            let (mac, mut brand_hint) = arp_entry
                .map(|(m, b)| (Some(m), b))
                .unwrap_or((None, None));
            if brand_hint.is_none() && open_ports.contains(&2020) {
                brand_hint = Some("TP-Link".to_string());
            } else if brand_hint.is_none() && open_ports.contains(&37777) {
                brand_hint = Some("Dahua".to_string());
            }

            Some(LanScanHostResult {
                ip: target.display_host,
                mac,
                brand_hint,
                open_ports,
                rtsp_port,
                onvif_port,
                banner,
            })
        }));
    }

    let mut out = Vec::new();
    for h in handles {
        if let Ok(Some(item)) = h.await {
            out.push(item);
        }
    }
    out
}

/// Scans candidate IPv4 addresses across `CAMERA_SCAN_PORTS` bounded by `Semaphore(64)`.
pub async fn scan_lan_hosts(
    targets: Vec<Ipv4Addr>,
    arp: &HashMap<String, (String, Option<String>)>,
    per_dial_timeout: Duration,
) -> Vec<LanScanHostResult> {
    let host_targets = targets
        .into_iter()
        .map(|ip| ScanHostTarget {
            display_host: ip.to_string(),
            ip: IpAddr::V4(ip),
        })
        .collect();
    scan_host_targets(host_targets, arp, per_dial_timeout).await
}
