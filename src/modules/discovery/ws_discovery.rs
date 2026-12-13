use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use quick_xml::Reader;
use quick_xml::events::Event;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use url::Url;
use uuid::Uuid;

use crate::utils::ssrf_guard::is_probe_ip_safe;

const WS_DISCOVERY_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const WS_DISCOVERY_PORT: u16 = 3702;

#[derive(Debug, Clone)]
pub struct WsDiscoveredDevice {
    pub ip: String,
    pub xaddr: String,
    pub scopes: Vec<String>,
}

fn build_probe_envelope(msg_id: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><e:Envelope xmlns:e="http://www.w3.org/2003/05/soap-envelope" xmlns:w="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:dn="http://www.onvif.org/ver10/network/wsdl"><e:Header><w:MessageID>uuid:{msg_id}</w:MessageID><w:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</w:To><w:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</w:Action></e:Header><e:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></e:Body></e:Envelope>"#
    )
}

fn parse_probe_match(xml: &str) -> Option<(Vec<String>, Vec<String>)> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut current_tag = String::new();
    let mut xaddrs = Vec::new();
    let mut scopes = Vec::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.local_name();
                current_tag = String::from_utf8_lossy(local.as_ref()).to_string();
            }
            Ok(Event::Text(e)) => {
                if let Ok(text) = e.unescape() {
                    let t = text.trim();
                    if !t.is_empty() {
                        if current_tag.eq_ignore_ascii_case("XAddrs") {
                            for part in t.split_whitespace() {
                                xaddrs.push(part.to_string());
                            }
                        } else if current_tag.eq_ignore_ascii_case("Scopes") {
                            for part in t.split_whitespace() {
                                scopes.push(part.to_string());
                            }
                        }
                    }
                }
            }
            Ok(Event::End(_)) => current_tag.clear(),
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if xaddrs.is_empty() {
        None
    } else {
        Some((xaddrs, scopes))
    }
}

/// Sends an ONVIF WS-Discovery multicast Probe (`239.255.255.250:3702`) and collects responses.
pub async fn discover_ws_onvif(timeout: Duration) -> Vec<WsDiscoveredDevice> {
    let Ok(sock) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
        return Vec::new();
    };
    let _ = sock.set_nonblocking(true);
    let _ = sock.set_reuse_address(true);
    let _ = sock.set_multicast_ttl_v4(2);
    if sock
        .bind(&SocketAddr::from(([0, 0, 0, 0], 0)).into())
        .is_err()
    {
        return Vec::new();
    }
    let std_sock: std::net::UdpSocket = sock.into();
    let Ok(udp) = UdpSocket::from_std(std_sock) else {
        return Vec::new();
    };

    let msg_id = Uuid::new_v4().to_string();
    let payload = build_probe_envelope(&msg_id);
    let dest = SocketAddr::from((WS_DISCOVERY_ADDR, WS_DISCOVERY_PORT));
    let _ = udp.send_to(payload.as_bytes(), dest).await;

    let mut found: HashMap<String, WsDiscoveredDevice> = HashMap::new();
    let mut recv_buf = vec![0u8; 8192];
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remain = deadline - now;
        match tokio::time::timeout(remain, udp.recv_from(&mut recv_buf)).await {
            Ok(Ok((len, src))) => {
                let src_ip = src.ip();
                if !is_probe_ip_safe(src_ip) {
                    continue;
                }
                let xml = String::from_utf8_lossy(&recv_buf[..len]);
                if let Some((xaddrs, scopes)) = parse_probe_match(&xml) {
                    for xaddr in xaddrs {
                        if let Ok(u) = Url::parse(&xaddr)
                            && let Some(host) = u.host_str()
                            && let Ok(parsed_ip) = host.parse::<IpAddr>()
                            && is_probe_ip_safe(parsed_ip)
                        {
                            found
                                .entry(parsed_ip.to_string())
                                .or_insert(WsDiscoveredDevice {
                                    ip: parsed_ip.to_string(),
                                    xaddr,
                                    scopes: scopes.clone(),
                                });
                            break;
                        }
                    }
                }
            }
            _ => break,
        }
    }

    found.into_values().collect()
}
