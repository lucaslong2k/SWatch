use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::HeaderMap;
use axum::http::request::Parts;
use ipnet::IpNet;

use crate::app_state::AppState;
use crate::utils::api_response::AppError;

#[derive(Debug, Clone)]
pub struct ClientContext {
    pub client_ip: String,
    pub proto: String,
}

/// Parses a list of CIDR or single-IP strings into `IpNet` values.
pub fn parse_trusted_proxies(items: &[String]) -> Vec<IpNet> {
    items
        .iter()
        .filter_map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(net) = trimmed.parse::<IpNet>() {
                return Some(net);
            }
            trimmed.parse::<IpAddr>().ok().map(IpNet::from)
        })
        .collect()
}

fn canonicalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

/// Extracts real client IP and scheme (`X-Forwarded-For` / `X-Forwarded-Proto`) ONLY when the
/// direct peer IP matches a configured CIDR in `trusted_proxies`.
pub fn resolve_client_context(
    peer_ip: IpAddr,
    headers: &HeaderMap,
    trusted_proxies: &[IpNet],
) -> ClientContext {
    let peer_ip = canonicalize_ip(peer_ip);
    let is_trusted = trusted_proxies.iter().any(|net| net.contains(&peer_ip));
    if !is_trusted {
        return ClientContext {
            client_ip: peer_ip.to_string(),
            proto: "http".to_string(),
        };
    }

    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',')
                .next()
                .unwrap_or("http")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|s| s == "http" || s == "https")
        .unwrap_or_else(|| "http".to_string());

    let resolved_ip = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|xff| {
            let hops: Vec<IpAddr> = xff
                .split(',')
                .rev()
                .take(32)
                .filter_map(|part| part.trim().parse::<IpAddr>().ok().map(canonicalize_ip))
                .collect();
            if hops.is_empty() {
                return None;
            }
            // Hops are already reversed (right-to-left); pick the first non-trusted hop.
            hops.iter()
                .find(|ip| !trusted_proxies.iter().any(|net| net.contains(*ip)))
                .or_else(|| hops.last())
                .copied()
        })
        .or_else(|| {
            headers
                .get("x-real-ip")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<IpAddr>().ok().map(canonicalize_ip))
        })
        .unwrap_or(peer_ip);

    ClientContext {
        client_ip: resolved_ip.to_string(),
        proto,
    }
}

pub fn peer_ip_from_connect_info(info: Option<&ConnectInfo<SocketAddr>>) -> IpAddr {
    info.map(|c| c.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

impl FromRequestParts<AppState> for ClientContext {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let connect_info = parts.extensions.get::<ConnectInfo<SocketAddr>>();
        let peer_ip = peer_ip_from_connect_info(connect_info);
        let proxies = state
            .trusted_proxies
            .read()
            .map_err(|_| AppError::Internal("Lỗi đọc trusted_proxies".into()))?
            .clone();
        Ok(resolve_client_context(peer_ip, &parts.headers, &proxies))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn canonicalizes_ipv4_mapped_ipv6_and_blocks_untrusted_xff() {
        let trusted = parse_trusted_proxies(&["127.0.0.1".to_string()]);
        let mut hdrs = HeaderMap::new();
        hdrs.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 127.0.0.1"),
        );
        hdrs.insert("x-forwarded-proto", HeaderValue::from_static("https"));

        let mapped_loopback: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
        let ctx = resolve_client_context(mapped_loopback, &hdrs, &trusted);
        assert_eq!(ctx.client_ip, "203.0.113.9");
        assert_eq!(ctx.proto, "https");

        let untrusted_peer: IpAddr = "198.51.100.2".parse().unwrap();
        let ctx2 = resolve_client_context(untrusted_peer, &hdrs, &trusted);
        assert_eq!(ctx2.client_ip, "198.51.100.2");
        assert_eq!(ctx2.proto, "http");
    }
}
