use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ipnet::Ipv4Net;
use retina::client::SessionGroup;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

use swatch::extensions::camera_ingest_trait::CameraIngestSource;
use swatch::modules::cameras::onvif_time_sync::build_set_system_date_and_time_body;
use swatch::modules::discovery::brand_rtsp_signatures::{
    BRAND_RTSP_PROFILES, RtspProbeOutcome, probe_brand_rtsp_detailed, probe_brand_rtsp_fallback,
    probe_brand_rtsp_host_detailed,
};
use swatch::modules::discovery::lan_port_scanner::collect_auto_lan_ips_from_candidates;
use swatch::modules::discovery::onvif_soap_client::{
    OnvifProfileDto, build_soap_envelope, extract_first_tag_value, parse_capabilities_or_services,
    parse_device_info, parse_media_profiles, rewrite_uri_host, select_best_profile_streams,
};
use swatch::modules::ingest::camera_ingest_worker::{RetinaIngestSource, should_retry_video_only};
use swatch::utils::api_response::AppError;
use swatch::utils::ssrf_guard::{
    ScanTargetSpec, format_url_host, is_rfc1918_private_ipv4, parse_scan_target_specs,
    resolve_and_validate_probe_host, validate_probe_host, validate_probe_url, validate_scan_target,
};

#[test]
fn ssrf_guard_allows_lan_and_blocks_dangerous_targets() {
    // Allowed RFC1918 LAN, CGNAT/Tailscale, IPv6 ULA, and RFC 1123 hostnames
    for ok_host in [
        "192.168.1.50",
        "10.0.0.12",
        "172.16.5.20",
        "100.64.10.22",
        "fc00::1",
        "fd7a:115c:a1e0:b1a:0:1:c0a8:13d",
        "[fd7a:115c:a1e0:b1a:0:1:c0a8:13d]",
        "192-168-1-61-via-1",
        "192-168-1-61-via-1.tail059677.ts.net",
        "cam-cong.local",
    ] {
        assert!(
            validate_probe_host(ok_host).is_ok(),
            "expected SSRF guard to allow '{ok_host}'"
        );
    }
    assert!(validate_scan_target("192.168.10.0/24").is_ok());
    assert!(validate_probe_url("rtsp://192.168.1.50:554/Streaming/Channels/101").is_ok());
    assert!(validate_probe_url("rtsp://192-168-1-61-via-1:554/stream1").is_ok());
    assert!(
        validate_probe_url("http://[fd7a:115c:a1e0:b1a:0:1:c0a8:13d]:2020/onvif/device_service")
            .is_ok()
    );
    assert_eq!(
        format_url_host("fd7a:115c:a1e0:b1a:0:1:c0a8:13d"),
        "[fd7a:115c:a1e0:b1a:0:1:c0a8:13d]"
    );
    assert_eq!(format_url_host("192-168-1-61-via-1"), "192-168-1-61-via-1");

    // Blocked dangerous SSRF & public internet targets
    for bad in [
        "8.8.8.8",
        "1.1.1.1",
        "2001:4860:4860::8888",
        "127.0.0.1",
        "127.0.1.1",
        "0.0.0.0",
        "169.254.169.254",
        "224.0.0.1",
        "::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "::ffff:8.8.8.8",
        "2130706433",
        "0x7f000001",
        "0177.0.0.1",
        "127.1",
        "localhost",
        "cam.localhost",
        "cam.localdomain",
    ] {
        assert!(
            validate_probe_host(bad).is_err(),
            "expected SSRF guard to block '{bad}'"
        );
    }

    assert!(validate_scan_target("127.0.0.0/24").is_err());
    assert!(validate_scan_target("169.254.169.0/24").is_err());
    assert!(validate_scan_target("8.8.8.0/24").is_err());
    assert!(validate_probe_url("file:///etc/passwd").is_err());
    assert!(validate_probe_url("http://8.8.8.8:80/onvif/device_service").is_err());
}

#[tokio::test]
async fn resolve_and_validate_probe_host_handles_literals_and_nxdomain_422() {
    let (host_v4, ips_v4) = resolve_and_validate_probe_host("100.64.10.22")
        .await
        .unwrap();
    assert_eq!(host_v4, "100.64.10.22");
    assert_eq!(ips_v4, vec![IpAddr::V4(Ipv4Addr::new(100, 64, 10, 22))]);

    let (host_v6, ips_v6) = resolve_and_validate_probe_host("[fd7a:115c:a1e0:b1a:0:1:c0a8:13d]")
        .await
        .unwrap();
    assert_eq!(host_v6, "fd7a:115c:a1e0:b1a:0:1:c0a8:13d");
    assert_eq!(
        ips_v6,
        vec!["fd7a:115c:a1e0:b1a:0:1:c0a8:13d".parse::<IpAddr>().unwrap()]
    );

    let err_pub = resolve_and_validate_probe_host("8.8.8.8")
        .await
        .unwrap_err();
    assert!(matches!(err_pub, AppError::Forbidden(_)));

    let err_nx = resolve_and_validate_probe_host("nonexistent-camera-192-168-1-61.invalid")
        .await
        .unwrap_err();
    assert!(matches!(err_nx, AppError::Unprocessable(_)));
}

#[test]
fn parse_scan_target_specs_disambiguates_hyphenated_hostnames_and_ipv4_ranges() {
    let single_host = parse_scan_target_specs("192-168-1-61-via-1").unwrap();
    assert_eq!(
        single_host,
        vec![ScanTargetSpec::Hostname("192-168-1-61-via-1".to_string())]
    );

    let mixed = parse_scan_target_specs("192-168-1-61-via-1, 192.168.1.10-12").unwrap();
    assert_eq!(
        mixed,
        vec![
            ScanTargetSpec::Hostname("192-168-1-61-via-1".to_string()),
            ScanTargetSpec::Ipv4(Ipv4Addr::new(192, 168, 1, 10)),
            ScanTargetSpec::Ipv4(Ipv4Addr::new(192, 168, 1, 11)),
            ScanTargetSpec::Ipv4(Ipv4Addr::new(192, 168, 1, 12)),
        ]
    );

    let ula = parse_scan_target_specs("fd7a:115c:a1e0:b1a:0:1:c0a8:13d/128").unwrap();
    assert_eq!(
        ula,
        vec![ScanTargetSpec::Ipv6(
            "fd7a:115c:a1e0:b1a:0:1:c0a8:13d".parse().unwrap()
        )]
    );

    // Malformed ranges, SSRF ranges, and public IP ranges must fail
    assert!(parse_scan_target_specs("192.168.1.10-20-30").is_err());
    assert!(parse_scan_target_specs("10.20.30.10-5").is_err());
    assert!(parse_scan_target_specs("127.1-5").is_err());
    assert!(parse_scan_target_specs("8.8.8.1-5").is_err());
    assert!(parse_scan_target_specs("2001:4860:4860::8888/128").is_err());
}

#[test]
fn onvif_rewrite_uri_host_preserves_hyphenated_hostname_and_brackets_ipv6_ula() {
    assert_eq!(
        rewrite_uri_host(
            "192-168-1-61-via-1",
            None,
            "rtsp://192.168.1.61:554/Streaming/Channels/101"
        ),
        "rtsp://192-168-1-61-via-1:554/Streaming/Channels/101"
    );
    assert_eq!(
        rewrite_uri_host(
            "192-168-1-61-via-1",
            None,
            "http://192.168.1.61:2020/snapshot?channel=1"
        ),
        "http://192-168-1-61-via-1:2020/snapshot?channel=1"
    );
    assert_eq!(
        rewrite_uri_host(
            "fd7a:115c:a1e0:b1a:0:1:c0a8:13d",
            Some(80),
            "http://192.168.1.61/onvif/media_service"
        ),
        "http://[fd7a:115c:a1e0:b1a:0:1:c0a8:13d]/onvif/media_service"
    );
    assert_eq!(
        rewrite_uri_host(
            "fd7a:115c:a1e0:b1a:0:1:c0a8:13d",
            Some(2020),
            "http://192.168.1.61/onvif/media_service"
        ),
        "http://[fd7a:115c:a1e0:b1a:0:1:c0a8:13d]:2020/onvif/media_service"
    );
}

#[tokio::test]
async fn brand_rtsp_host_probe_preserves_display_hostname_on_tier3_match() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let server_task = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                if let Ok(n) = sock.read(&mut buf).await {
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let resp = if req.contains("rtsp://192-168-1-61-via-1:")
                        && (req.contains("/stream1 ") || req.contains("/stream2 "))
                    {
                        "RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Type: application/sdp\r\n\r\nv=0\r\n"
                    } else {
                        "RTSP/1.0 404 Not Found\r\nCSeq: 2\r\n\r\n"
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    let outcome = probe_brand_rtsp_host_detailed(
        "192-168-1-61-via-1",
        &[IpAddr::V4(Ipv4Addr::LOCALHOST)],
        port,
        "TP-Link",
        "admin",
        "pass",
    )
    .await;

    match outcome {
        RtspProbeOutcome::Matched(matched) => {
            assert_eq!(matched.brand, "TP-Link");
            assert_eq!(
                matched.main_rtsp_url,
                format!("rtsp://192-168-1-61-via-1:{port}/stream1")
            );
            assert_eq!(
                matched.sub_rtsp_url.as_deref(),
                Some(format!("rtsp://192-168-1-61-via-1:{port}/stream2").as_str())
            );
        }
        other => panic!("Expected Matched for hostname Tier 3 probe, got {other:?}"),
    }

    server_task.abort();
}

#[test]
fn onvif_soap_parsers_and_time_sync_payload_work() {
    let env = build_soap_envelope("admin", "secret123", "<tds:GetDeviceInformation/>");
    assert!(env.contains("PasswordDigest"));
    assert!(env.contains("<wsse:Username>admin</wsse:Username>"));

    let info_xml = r#"
      <s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl">
        <s:Body><tds:GetDeviceInformationResponse>
          <tds:Manufacturer>Hikvision</tds:Manufacturer>
          <tds:Model>DS-2CD2143G2</tds:Model>
        </tds:GetDeviceInformationResponse></s:Body>
      </s:Envelope>"#;
    let (mfg, model) = parse_device_info(info_xml);
    assert_eq!(mfg, "Hikvision");
    assert_eq!(model, "DS-2CD2143G2");

    let caps_xml = r#"
      <s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema">
        <s:Body><GetCapabilitiesResponse><Capabilities>
          <tt:Media><tt:XAddr>http://192.168.1.50/onvif/media_service</tt:XAddr></tt:Media>
          <tt:PTZ><tt:XAddr>http://192.168.1.50/onvif/ptz_service</tt:XAddr></tt:PTZ>
          <tt:Events><tt:XAddr>http://192.168.1.50/onvif/event_service</tt:XAddr></tt:Events>
        </Capabilities></GetCapabilitiesResponse></s:Body>
      </s:Envelope>"#;
    let caps = parse_capabilities_or_services(caps_xml);
    assert_eq!(
        caps.media_xaddr.as_deref(),
        Some("http://192.168.1.50/onvif/media_service")
    );
    assert!(caps.ptz_xaddr.is_some());
    assert!(caps.events_xaddr.is_some());

    let profiles_xml = r#"
      <s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema">
        <s:Body><trt:GetProfilesResponse>
          <trt:Profiles token="MainProfile"><tt:Name>Main</tt:Name>
            <tt:VideoEncoderConfiguration><tt:Resolution><tt:Width>2560</tt:Width><tt:Height>1440</tt:Height></tt:Resolution></tt:VideoEncoderConfiguration>
            <tt:AudioEncoderConfiguration/>
          </trt:Profiles>
          <trt:Profiles token="SubProfile"><tt:Name>Sub</tt:Name>
            <tt:VideoEncoderConfiguration><tt:Resolution><tt:Width>640</tt:Width><tt:Height>480</tt:Height></tt:Resolution></tt:VideoEncoderConfiguration>
          </trt:Profiles>
        </trt:GetProfilesResponse></s:Body>
      </s:Envelope>"#;
    let profiles = parse_media_profiles(profiles_xml);
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0].width, 2560);
    assert!(profiles[0].has_audio);
    assert_eq!(profiles[1].width, 640);

    let uri_xml = r#"<trt:GetStreamUriResponse><trt:MediaUri><tt:Uri>rtsp://192.168.1.50:554/Streaming/Channels/101</tt:Uri></trt:MediaUri></trt:GetStreamUriResponse>"#;
    assert_eq!(
        extract_first_tag_value(uri_xml, "Uri").as_deref(),
        Some("rtsp://192.168.1.50:554/Streaming/Channels/101")
    );

    let sync_body = build_set_system_date_and_time_body(1_795_780_000);
    assert!(sync_body.contains("<tds:SetSystemDateAndTime>"));
    assert!(sync_body.contains("<tt:TZ>UTC0</tt:TZ>"));
}

#[tokio::test]
async fn brand_rtsp_matrix_has_25_plus_vendors_and_probes_mock_rtsp_server() {
    assert!(
        BRAND_RTSP_PROFILES.len() >= 25,
        "Expected at least 25 brand RTSP signatures"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let server_task = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                if let Ok(n) = sock.read(&mut buf).await {
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let resp = if req.contains("/Streaming/Channels/101")
                        || req.contains("/Streaming/Channels/102")
                    {
                        "RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Type: application/sdp\r\n\r\nv=0\r\n"
                    } else {
                        "RTSP/1.0 404 Not Found\r\nCSeq: 2\r\n\r\n"
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    let matched = probe_brand_rtsp_fallback(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        port,
        "Hikvision",
        "admin",
        "pass",
    )
    .await
    .expect("Should match Hikvision RTSP paths");

    assert_eq!(matched.brand, "Hikvision");
    assert!(matched.main_rtsp_url.ends_with("/Streaming/Channels/101"));
    assert!(
        matched
            .sub_rtsp_url
            .as_deref()
            .unwrap()
            .ends_with("/Streaming/Channels/102")
    );

    server_task.abort();
}

#[test]
fn auto_lan_scan_blocks_public_ips_and_expands_private_subnets() {
    let empty_arp: HashMap<String, (String, Option<String>)> = HashMap::new();

    // Pure public / CGNAT / link-local VPS host must return 0 targets (never scan datacenter neighbors)
    let public_only = vec![
        (
            "eth0".to_string(),
            "203.0.113.42/24".parse::<Ipv4Net>().unwrap(),
        ),
        ("eth0".to_string(), "8.8.8.8/32".parse::<Ipv4Net>().unwrap()),
        (
            "tailscale0".to_string(),
            "100.64.10.102/32".parse::<Ipv4Net>().unwrap(),
        ),
        (
            "eth0".to_string(),
            "169.254.169.254/32".parse::<Ipv4Net>().unwrap(),
        ),
    ];
    let public_scan = collect_auto_lan_ips_from_candidates(&public_only, &empty_arp);
    assert!(
        public_scan.is_empty(),
        "Auto LAN scan must never emit targets for public/CGNAT-only hosts"
    );

    // Mixed host with public IP + LAN /24 + Tailscale /23 subnet route + Docker bridge
    let mixed = vec![
        (
            "eth0".to_string(),
            "198.51.100.10/24".parse::<Ipv4Net>().unwrap(),
        ),
        (
            "enp0s6".to_string(),
            "10.20.24.102/24".parse::<Ipv4Net>().unwrap(),
        ),
        (
            "route".to_string(),
            "10.20.24.0/23".parse::<Ipv4Net>().unwrap(),
        ),
        (
            "docker0".to_string(),
            "172.17.0.1/16".parse::<Ipv4Net>().unwrap(),
        ),
    ];
    let ips = collect_auto_lan_ips_from_candidates(&mixed, &empty_arp);
    assert!(ips.iter().all(|ip| is_rfc1918_private_ipv4(*ip)));
    assert!(ips.contains(&Ipv4Addr::new(10, 20, 24, 1)));
    assert!(ips.contains(&Ipv4Addr::new(10, 20, 25, 1)));
    assert!(ips.contains(&Ipv4Addr::new(10, 20, 25, 2)));
    assert!(!ips.contains(&Ipv4Addr::new(198, 51, 100, 1)));
    assert!(!ips.contains(&Ipv4Addr::new(172, 17, 0, 1)));
}

#[test]
fn validate_scan_target_supports_ranges_and_comma_lists() {
    let short_range = validate_scan_target("10.20.30.1-5").unwrap();
    assert_eq!(short_range.len(), 5);
    assert_eq!(short_range[0], Ipv4Addr::new(10, 20, 30, 1));
    assert_eq!(short_range[4], Ipv4Addr::new(10, 20, 30, 5));

    let full_range = validate_scan_target("192.168.1.10-192.168.1.15").unwrap();
    assert_eq!(full_range.len(), 6);
    assert_eq!(full_range[0], Ipv4Addr::new(192, 168, 1, 10));
    assert_eq!(full_range[5], Ipv4Addr::new(192, 168, 1, 15));

    let comma_list =
        validate_scan_target("10.20.30.1, 10.20.30.2, 192.168.1.10-12, 10.20.30.1").unwrap();
    assert_eq!(comma_list.len(), 5);
    assert!(comma_list.contains(&Ipv4Addr::new(10, 20, 30, 1)));
    assert!(comma_list.contains(&Ipv4Addr::new(192, 168, 1, 12)));

    // Reject SSRF ranges & oversized ranges (> 1024 IPs)
    assert!(validate_scan_target("127.0.0.1-5").is_err());
    assert!(validate_scan_target("169.254.169.1-10").is_err());
    assert!(validate_scan_target("10.20.0.1-10.20.5.1").is_err());
    assert!(validate_scan_target("10.20.30.10-5").is_err());
}

#[test]
fn onvif_get_profiles_filters_mjpeg_and_keeps_snapshot_fallback() {
    let tapo_profiles_xml = r#"
      <s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema">
        <s:Body><trt:GetProfilesResponse>
          <trt:Profiles token="profile_1">
            <tt:Name>mainStream</tt:Name>
            <tt:VideoEncoderConfiguration>
              <tt:Encoding>H264</tt:Encoding>
              <tt:Resolution><tt:Width>1920</tt:Width><tt:Height>1080</tt:Height></tt:Resolution>
            </tt:VideoEncoderConfiguration>
            <tt:AudioEncoderConfiguration><tt:Encoding>G711</tt:Encoding></tt:AudioEncoderConfiguration>
          </trt:Profiles>
          <trt:Profiles token="profile_2">
            <tt:Name>minorStream</tt:Name>
            <tt:VideoEncoderConfiguration>
              <tt:Encoding>H264</tt:Encoding>
              <tt:Resolution><tt:Width>640</tt:Width><tt:Height>360</tt:Height></tt:Resolution>
            </tt:VideoEncoderConfiguration>
          </trt:Profiles>
          <trt:Profiles token="profile_8">
            <tt:Name>jpegStream</tt:Name>
            <tt:VideoEncoderConfiguration>
              <tt:Encoding>JPEG</tt:Encoding>
              <tt:Resolution><tt:Width>640</tt:Width><tt:Height>360</tt:Height></tt:Resolution>
            </tt:VideoEncoderConfiguration>
          </trt:Profiles>
        </trt:GetProfilesResponse></s:Body>
      </s:Envelope>"#;

    let parsed = parse_media_profiles(tapo_profiles_xml);
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[0].video_encoding.as_deref(), Some("H264"));
    assert_eq!(parsed[1].video_encoding.as_deref(), Some("H264"));
    assert_eq!(parsed[2].video_encoding.as_deref(), Some("JPEG"));

    let dtos: Vec<OnvifProfileDto> = parsed
        .into_iter()
        .zip([
            "rtsp://10.20.30.1:554/stream1",
            "rtsp://10.20.30.1:554/stream2",
            "rtsp://10.20.30.1:554/stream8",
        ])
        .map(|(p, uri)| OnvifProfileDto {
            token: p.token,
            name: p.name,
            width: p.width,
            height: p.height,
            video_encoding: p.video_encoding,
            rtsp_url: Some(uri.to_string()),
            snapshot_url: None,
        })
        .collect();

    let (main_url, sub_url, snap_url) = select_best_profile_streams(&dtos);
    assert_eq!(main_url.as_deref(), Some("rtsp://10.20.30.1:554/stream1"));
    assert_eq!(sub_url.as_deref(), Some("rtsp://10.20.30.1:554/stream2"));
    assert_eq!(snap_url.as_deref(), Some("rtsp://10.20.30.1:554/stream8"));
}

#[tokio::test]
async fn probe_returns_auth_error_on_401_wrong_password() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let server_task = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                if let Ok(n) = sock.read(&mut buf).await
                    && n > 0
                {
                    let resp = "RTSP/1.0 401 Unauthorized\r\nCSeq: 2\r\nWWW-Authenticate: Digest realm=\"TP-Link IP-Camera\", nonce=\"deadbeef1234\"\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    let outcome = probe_brand_rtsp_detailed(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        port,
        "TP-Link",
        "admin",
        "wrong_password",
    )
    .await;
    assert!(
        matches!(outcome, RtspProbeOutcome::AuthFailed { .. }),
        "Expected AuthFailed on 401 wrong password, got {outcome:?}"
    );
    assert!(
        probe_brand_rtsp_fallback(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
            "TP-Link",
            "admin",
            "wrong_password",
        )
        .await
        .is_none()
    );

    server_task.abort();
}

#[tokio::test]
async fn retina_ingest_falls_back_to_video_only_setup_on_play_eof() {
    assert!(should_retry_video_only(
        true,
        &AppError::BadGateway("RTSP PLAY thất bại (TCP, video+audio): EOF".into()),
    ));
    assert!(!should_retry_video_only(
        false,
        &AppError::BadGateway("RTSP PLAY thất bại (TCP, video-only): EOF".into()),
    ));
    assert!(!should_retry_video_only(
        true,
        &AppError::BadGateway("RTSP SETUP video thất bại (TCP): EOF".into()),
    ));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let audio_setups = Arc::new(AtomicUsize::new(0));
    let audio_setups_srv = audio_setups.clone();
    let play_ok_count = Arc::new(AtomicUsize::new(0));
    let play_ok_srv = play_ok_count.clone();

    let server_task = tokio::spawn(async move {
        let sdp = concat!(
            "v=0\r\n",
            "o=- 0 0 IN IP4 127.0.0.1\r\n",
            "s=TapoMock\r\n",
            "t=0 0\r\n",
            "m=video 0 RTP/AVP 96\r\n",
            "a=rtpmap:96 H264/90000\r\n",
            "a=fmtp:96 packetization-mode=1;sprop-parameter-sets=Z0IAKeKQFge2BqwYBBuHiRFQ,aM48gA==\r\n",
            "a=control:track1\r\n",
            "m=audio 0 RTP/AVP 8\r\n",
            "a=rtpmap:8 PCMA/8000\r\n",
            "a=control:track2\r\n",
        );

        for _ in 0..4 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let audio_counter = audio_setups_srv.clone();
            let play_counter = play_ok_srv.clone();
            tokio::spawn(async move {
                let mut saw_audio_setup = false;
                let mut buf = [0u8; 4096];
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let cseq = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("cseq:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim().to_string())
                        .unwrap_or_else(|| "1".to_string());

                    if first_line.starts_with("OPTIONS ") {
                        let resp = format!(
                            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nPublic: DESCRIBE, SETUP, PLAY, TEARDOWN\r\n\r\n"
                        );
                        if sock.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    } else if first_line.starts_with("DESCRIBE ") {
                        let resp = format!(
                            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Base: rtsp://127.0.0.1:{port}/stream1/\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
                            sdp.len()
                        );
                        if sock.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    } else if first_line.starts_with("SETUP ") {
                        let ch = if first_line.contains("track2") {
                            saw_audio_setup = true;
                            audio_counter.fetch_add(1, Ordering::SeqCst);
                            "2-3"
                        } else {
                            "0-1"
                        };
                        let resp = format!(
                            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: 12345678\r\nTransport: RTP/AVP/TCP;unicast;interleaved={ch}\r\n\r\n"
                        );
                        if sock.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    } else if first_line.starts_with("PLAY ") {
                        if saw_audio_setup {
                            // Simulate Tapo C200 firmware bug: drop TCP socket (EOF) on PLAY after audio SETUP
                            break;
                        }
                        play_counter.fetch_add(1, Ordering::SeqCst);
                        let resp = format!(
                            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: 12345678\r\nRTP-Info: url=rtsp://127.0.0.1:{port}/stream1/track1;seq=1;rtptime=0\r\n\r\n"
                        );
                        if sock.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    } else if first_line.starts_with("TEARDOWN ") {
                        let resp =
                            format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: 12345678\r\n\r\n");
                        let _ = sock.write_all(resp.as_bytes()).await;
                        break;
                    }
                }
            });
        }
    });

    let rtsp_url = Url::parse(&format!("rtsp://127.0.0.1:{port}/stream1")).unwrap();
    let group = Arc::new(SessionGroup::default());
    let mut source = RetinaIngestSource::new(rtsp_url, "", "", "tcp", group);
    let codec = source
        .connect()
        .await
        .expect("RetinaIngestSource must recover via video-only SETUP after PLAY EOF");

    assert_eq!(codec.video_codec.as_str(), "h264");
    assert!(
        codec.audio_codec.is_none(),
        "Fallback session must be video-only"
    );
    assert_eq!(audio_setups.load(Ordering::SeqCst), 1);
    assert_eq!(play_ok_count.load(Ordering::SeqCst), 1);

    source.disconnect().await;
    server_task.abort();
}
