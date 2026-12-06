use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::utils::http_client::build_digest_auth_header;
use crate::utils::ssrf_guard::format_url_host;

#[derive(Debug, Clone, Copy)]
pub struct BrandRtspProfile {
    pub brand: &'static str,
    pub aliases: &'static [&'static str],
    pub main_path: &'static str,
    pub sub_path: &'static str,
    pub extra_main_paths: &'static [&'static str],
}

/// 26 vendor RTSP URL templates derived from `agent/machinery/src/onvif/brands.go`.
pub const BRAND_RTSP_PROFILES: &[BrandRtspProfile] = &[
    BrandRtspProfile {
        brand: "Hikvision",
        aliases: &["hikvision", "dvrdvs", "ds-", "hik"],
        main_path: "/Streaming/Channels/101",
        sub_path: "/Streaming/Channels/102",
        extra_main_paths: &["/h264/ch1/main/av_stream", "/ISAPI/Streaming/Channels/101"],
    },
    BrandRtspProfile {
        brand: "Ezviz",
        aliases: &["ezviz", "cs-"],
        main_path: "/h264_stream",
        sub_path: "/h264_stream",
        extra_main_paths: &["/Streaming/Channels/101"],
    },
    BrandRtspProfile {
        brand: "Dahua",
        aliases: &["dahua", "dh-", "login to", "surveillance server"],
        main_path: "/cam/realmonitor?channel=1&subtype=0",
        sub_path: "/cam/realmonitor?channel=1&subtype=1",
        extra_main_paths: &["/live"],
    },
    BrandRtspProfile {
        brand: "Imou",
        aliases: &["imou", "ipc-"],
        main_path: "/cam/realmonitor?channel=1&subtype=0",
        sub_path: "/cam/realmonitor?channel=1&subtype=1",
        extra_main_paths: &[],
    },
    BrandRtspProfile {
        brand: "Amcrest",
        aliases: &["amcrest"],
        main_path: "/cam/realmonitor?channel=1&subtype=0",
        sub_path: "/cam/realmonitor?channel=1&subtype=1",
        extra_main_paths: &[],
    },
    BrandRtspProfile {
        brand: "Reolink",
        aliases: &["reolink", "rlc", "rln", "trackmix", "duo"],
        main_path: "/h264Preview_01_main",
        sub_path: "/h264Preview_01_sub",
        extra_main_paths: &["/Preview_01_main"],
    },
    BrandRtspProfile {
        brand: "TP-Link",
        aliases: &["tp-link", "tplink", "tapo"],
        main_path: "/stream1",
        sub_path: "/stream2",
        extra_main_paths: &[],
    },
    BrandRtspProfile {
        brand: "Uniview",
        aliases: &["uniview", "unv"],
        main_path: "/media/video1",
        sub_path: "/media/video2",
        extra_main_paths: &["/unicast/c1/s0/live", "/unicast/c1/s1/live"],
    },
    BrandRtspProfile {
        brand: "Axis",
        aliases: &["axis"],
        main_path: "/axis-media/media.amp",
        sub_path: "/axis-media/media.amp?videocodec=h264&resolution=640x480",
        extra_main_paths: &["/mpeg4/media.amp"],
    },
    BrandRtspProfile {
        brand: "Hanwha",
        aliases: &["hanwha", "wisenet", "samsung techwin"],
        main_path: "/profile2/media.smp",
        sub_path: "/profile3/media.smp",
        extra_main_paths: &["/profile1/media.smp", "/onvif/profile2/media.smp"],
    },
    BrandRtspProfile {
        brand: "Yoosee",
        aliases: &["yoosee", "gwipc"],
        main_path: "/onvif1",
        sub_path: "/onvif2",
        extra_main_paths: &["/live/ch00_0"],
    },
    BrandRtspProfile {
        brand: "Vivotek",
        aliases: &["vivotek"],
        main_path: "/live.sdp",
        sub_path: "/live2.sdp",
        extra_main_paths: &["/live1s1.sdp"],
    },
    BrandRtspProfile {
        brand: "Foscam",
        aliases: &["foscam"],
        main_path: "/videoMain",
        sub_path: "/videoSub",
        extra_main_paths: &[],
    },
    BrandRtspProfile {
        brand: "Bosch",
        aliases: &["bosch"],
        main_path: "/rtsp_tunnel",
        sub_path: "/rtsp_tunnel?inst=2",
        extra_main_paths: &["/rtsp_tunnel?inst=1"],
    },
    BrandRtspProfile {
        brand: "Mobotix",
        aliases: &["mobotix"],
        main_path: "/cam0/mjpeg",
        sub_path: "/cam1/mjpeg",
        extra_main_paths: &["/live.sdp"],
    },
    BrandRtspProfile {
        brand: "Ubiquiti",
        aliases: &["ubiquiti", "unifi"],
        main_path: "/s0",
        sub_path: "/s1",
        extra_main_paths: &["/live/ch00_0"],
    },
    BrandRtspProfile {
        brand: "Panasonic",
        aliases: &["panasonic", "i-pro", "ipro"],
        main_path: "/MediaInput/h264",
        sub_path: "/MediaInput/h264/stream_2",
        extra_main_paths: &[],
    },
    BrandRtspProfile {
        brand: "Sony",
        aliases: &["sony"],
        main_path: "/media/video1",
        sub_path: "/media/video2",
        extra_main_paths: &[],
    },
    BrandRtspProfile {
        brand: "D-Link",
        aliases: &["d-link", "dlink", "dcs"],
        main_path: "/live1.sdp",
        sub_path: "/live2.sdp",
        extra_main_paths: &["/live/profile.0", "/play1.sdp"],
    },
    BrandRtspProfile {
        brand: "Trendnet",
        aliases: &["trendnet", "tv-ip"],
        main_path: "/Streaming/Channels/101",
        sub_path: "/Streaming/Channels/102",
        extra_main_paths: &["/play1.sdp", "/ch0_0.h264"],
    },
    BrandRtspProfile {
        brand: "Lorex",
        aliases: &["lorex"],
        main_path: "/cam/realmonitor?channel=1&subtype=0",
        sub_path: "/cam/realmonitor?channel=1&subtype=1",
        extra_main_paths: &["/ch01/0"],
    },
    BrandRtspProfile {
        brand: "Honeywell",
        aliases: &["honeywell"],
        main_path: "/cam/realmonitor?channel=1&subtype=0",
        sub_path: "/cam/realmonitor?channel=1&subtype=1",
        extra_main_paths: &["/h264", "/media"],
    },
    BrandRtspProfile {
        brand: "Pelco",
        aliases: &["pelco"],
        main_path: "/stream1",
        sub_path: "/stream2",
        extra_main_paths: &["/1/stream1"],
    },
    BrandRtspProfile {
        brand: "TOA",
        aliases: &["toa"],
        main_path: "/ONVIF/channel1",
        sub_path: "/ONVIF/channel2",
        extra_main_paths: &[],
    },
    BrandRtspProfile {
        brand: "Linksys",
        aliases: &["linksys", "lcad", "lcab", "lcam"],
        main_path: "/ONVIF/channel1",
        sub_path: "/ONVIF/channel2",
        extra_main_paths: &["/img/media.sav"],
    },
    BrandRtspProfile {
        brand: "Xiaomi",
        aliases: &["xiaomi", "mijia", "imilab"],
        main_path: "/live/ch00_0",
        sub_path: "/live/ch00_1",
        extra_main_paths: &["/ch0_0.h264"],
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrandRtspMatch {
    pub brand: String,
    pub main_rtsp_url: String,
    pub sub_rtsp_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtspProbeOutcome {
    Matched(BrandRtspMatch),
    AuthFailed { brand_hint: Option<String> },
    NotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathProbeStatus {
    Ok,
    Unauthorized,
    Other,
}

async fn send_rtsp_describe(
    url_host: &str,
    ip: IpAddr,
    port: u16,
    path: &str,
    auth_header: Option<&str>,
    timeout: Duration,
) -> Option<(u16, Option<String>)> {
    let addr = SocketAddr::new(ip, port);
    let mut stream = tokio::time::timeout(timeout, TcpStream::connect(addr))
        .await
        .ok()?
        .ok()?;
    let url = format!("rtsp://{url_host}:{port}{path}");
    let auth_line = auth_header
        .map(|h| format!("Authorization: {h}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "DESCRIBE {url} RTSP/1.0\r\nCSeq: 2\r\nUser-Agent: SWatch/1.0\r\nAccept: application/sdp\r\n{auth_line}\r\n"
    );
    tokio::time::timeout(timeout, stream.write_all(req.as_bytes()))
        .await
        .ok()?
        .ok()?;
    let mut buf = [0u8; 2048];
    let n = tokio::time::timeout(timeout, stream.read(&mut buf))
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    let status_line = text.lines().next()?;
    let code = status_line.split_whitespace().nth(1)?.parse::<u16>().ok()?;
    let www_auth = text
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("www-authenticate:"))
        .map(|l| {
            l.split_once(':')
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_default()
        });
    Some((code, www_auth))
}

async fn probe_rtsp_path(
    url_host: &str,
    ip: IpAddr,
    port: u16,
    path: &str,
    username: &str,
    password: &str,
    timeout: Duration,
) -> (PathProbeStatus, Option<String>) {
    let Some((code, www_auth)) =
        send_rtsp_describe(url_host, ip, port, path, None, timeout).await
    else {
        return (PathProbeStatus::Other, None);
    };
    if code == 200 {
        return (PathProbeStatus::Ok, www_auth);
    }
    if code == 401 {
        if username.is_empty() {
            return (PathProbeStatus::Unauthorized, www_auth);
        }
        if let Some(ref challenge) = www_auth {
            let auth_hdr = if challenge.to_ascii_lowercase().starts_with("digest ") {
                let uri = format!("rtsp://{url_host}:{port}{path}");
                build_digest_auth_header(challenge, "DESCRIBE", &uri, username, password)
            } else {
                let token = B64.encode(format!("{username}:{password}"));
                Some(format!("Basic {token}"))
            };
            if let Some(hdr) = auth_hdr
                && let Some((code2, _)) =
                    send_rtsp_describe(url_host, ip, port, path, Some(&hdr), timeout).await
            {
                let status = match code2 {
                    200 => PathProbeStatus::Ok,
                    401 | 403 => PathProbeStatus::Unauthorized,
                    _ => PathProbeStatus::Other,
                };
                return (status, www_auth);
            }
        }
        return (PathProbeStatus::Unauthorized, www_auth);
    }
    (PathProbeStatus::Other, www_auth)
}

fn ordered_profiles(brand_hint: &str) -> Vec<&'static BrandRtspProfile> {
    let hint_lower = brand_hint.to_ascii_lowercase();
    let mut preferred = Vec::new();
    let mut others = Vec::new();
    for prof in BRAND_RTSP_PROFILES {
        let matched = !hint_lower.is_empty()
            && (prof.brand.to_ascii_lowercase().contains(&hint_lower)
                || prof.aliases.iter().any(|a| hint_lower.contains(a)));
        if matched {
            preferred.push(prof);
        } else {
            others.push(prof);
        }
    }
    preferred.extend(others);
    preferred
}

/// Dual-stack Tier 3 fallback connecting over `resolved_ips` (IPv4 or IPv6 ULA) while preserving
/// `display_host` (bracketed when IPv6 via [`format_url_host`]) in all RTSP `DESCRIBE` requests and output URLs.
pub async fn probe_brand_rtsp_host_detailed(
    display_host: &str,
    resolved_ips: &[IpAddr],
    rtsp_port: u16,
    brand_hint: &str,
    username: &str,
    password: &str,
) -> RtspProbeOutcome {
    if resolved_ips.is_empty() {
        return RtspProbeOutcome::NotFound;
    }
    let url_host = format_url_host(display_host);
    let timeout = Duration::from_millis(1200);
    // Quick check across resolved IPs to pick the first reachable RTSP endpoint
    let mut initial_probe: Option<(IpAddr, u16, Option<String>)> = None;
    for &candidate_ip in resolved_ips {
        if let Some((code, challenge)) = send_rtsp_describe(
            &url_host,
            candidate_ip,
            rtsp_port,
            "/__swatch_nonexistent__",
            None,
            timeout,
        )
        .await
        {
            initial_probe = Some((candidate_ip, code, challenge));
            break;
        }
    }
    let Some((ip, bogus_code, realm_challenge)) = initial_probe else {
        return RtspProbeOutcome::NotFound;
    };

    let mut effective_hint = brand_hint.to_string();
    if effective_hint.is_empty()
        && let Some(ref ch) = realm_challenge
    {
        let ch_low = ch.to_ascii_lowercase();
        for prof in BRAND_RTSP_PROFILES {
            if prof.aliases.iter().any(|a| ch_low.contains(a)) {
                effective_hint = prof.brand.to_string();
                break;
            }
        }
    }

    let profiles = ordered_profiles(&effective_hint);
    let discriminates = bogus_code == 404 || bogus_code == 400 || bogus_code == 501;

    if discriminates || bogus_code == 401 {
        let mut saw_unauth = false;
        for prof in profiles {
            let mut candidates = vec![prof.main_path];
            candidates.extend_from_slice(prof.extra_main_paths);
            for path in candidates {
                let (st, _) =
                    probe_rtsp_path(&url_host, ip, rtsp_port, path, username, password, timeout)
                        .await;
                match st {
                    PathProbeStatus::Ok => {
                        let sub_ok = matches!(
                            probe_rtsp_path(
                                &url_host,
                                ip,
                                rtsp_port,
                                prof.sub_path,
                                username,
                                password,
                                timeout,
                            )
                            .await
                            .0,
                            PathProbeStatus::Ok
                        );
                        return RtspProbeOutcome::Matched(BrandRtspMatch {
                            brand: prof.brand.to_string(),
                            main_rtsp_url: format!("rtsp://{url_host}:{rtsp_port}{path}"),
                            sub_rtsp_url: if sub_ok {
                                Some(format!("rtsp://{url_host}:{rtsp_port}{}", prof.sub_path))
                            } else {
                                None
                            },
                        });
                    }
                    PathProbeStatus::Unauthorized => {
                        saw_unauth = true;
                        break;
                    }
                    PathProbeStatus::Other => {}
                }
            }
            if saw_unauth {
                break;
            }
        }
        if saw_unauth {
            return RtspProbeOutcome::AuthFailed {
                brand_hint: (!effective_hint.is_empty()).then_some(effective_hint),
            };
        }
    } else if bogus_code == 200
        && !effective_hint.is_empty()
        && let Some(prof) = profiles.first()
    {
        return RtspProbeOutcome::Matched(BrandRtspMatch {
            brand: prof.brand.to_string(),
            main_rtsp_url: format!("rtsp://{url_host}:{rtsp_port}{}", prof.main_path),
            sub_rtsp_url: Some(format!("rtsp://{url_host}:{rtsp_port}{}", prof.sub_path)),
        });
    }

    RtspProbeOutcome::NotFound
}

/// Tier 3 fallback returning detailed match vs authentication failure (`401 Unauthorized`).
pub async fn probe_brand_rtsp_detailed(
    ip: IpAddr,
    rtsp_port: u16,
    brand_hint: &str,
    username: &str,
    password: &str,
) -> RtspProbeOutcome {
    let host = ip.to_string();
    probe_brand_rtsp_host_detailed(&host, &[ip], rtsp_port, brand_hint, username, password).await
}

/// Tier 3 fallback: probes RTSP `DESCRIBE` using the 26-brand signature matrix (prioritizing `brand_hint`).
pub async fn probe_brand_rtsp_fallback(
    ip: IpAddr,
    rtsp_port: u16,
    brand_hint: &str,
    username: &str,
    password: &str,
) -> Option<BrandRtspMatch> {
    match probe_brand_rtsp_detailed(ip, rtsp_port, brand_hint, username, password).await {
        RtspProbeOutcome::Matched(m) => Some(m),
        RtspProbeOutcome::AuthFailed { .. } | RtspProbeOutcome::NotFound => None,
    }
}
