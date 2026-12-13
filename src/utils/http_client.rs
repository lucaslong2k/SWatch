use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_rustls::{ConfigBuilderExt, HttpsConnector};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use md5_crate::{Digest as _, Md5};
use rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;
use url::Url;

use super::api_response::AppError;
use super::crypto_helper::random_alphanumeric;
use super::ssrf_guard::{
    resolve_and_validate_outbound_addrs, resolve_and_validate_probe_host, validate_probe_url,
};

pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 5;
pub const MAX_RESPONSE_BODY_BYTES: usize = 512 * 1024;

pub type HttpBoxBody = BoxBody<Bytes, std::io::Error>;
pub type SharedHttpsClient = Client<HttpsConnector<HttpConnector>, HttpBoxBody>;

static SHARED_HTTPS_CLIENT: OnceLock<Result<SharedHttpsClient, String>> = OnceLock::new();
static PINNED_TLS_CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct HttpResponseData {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

pub fn shared_https_client() -> Result<&'static SharedHttpsClient, AppError> {
    let init = SHARED_HTTPS_CLIENT.get_or_init(|| {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_native_roots(provider)
            .map_err(|e| format!("Không nạp được chứng chỉ gốc TLS hệ thống: {e}"))?;
        let https = builder.https_or_http().enable_http1().build();
        Ok(Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(30))
            .build(https))
    });
    init.as_ref().map_err(|e| AppError::Internal(e.clone()))
}

pub fn full_body(data: impl Into<Bytes>) -> HttpBoxBody {
    Full::new(data.into())
        .map_err(|never| match never {})
        .boxed()
}

/// Builds a `multipart/form-data` request body with optional attached binary file part.
pub fn build_multipart_form_body(
    fields: &[(&str, &str)],
    file_field: Option<(&str, &str, &str, &[u8])>,
) -> (String, Vec<u8>) {
    let boundary = format!("----SWatchBoundary{}", random_alphanumeric(16));
    let mut body = Vec::with_capacity(256 + file_field.map(|(_, _, _, b)| b.len()).unwrap_or(0));

    let sanitize_quoted = |raw: &str| -> String { raw.replace(['\r', '\n', '"'], "_") };

    for (name, val) in fields {
        let safe_name = sanitize_quoted(name);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{safe_name}\"\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(val.as_bytes());
        body.extend_from_slice(b"\r\n");
    }

    if let Some((field_name, filename, content_type, data)) = file_field {
        let safe_field = sanitize_quoted(field_name);
        let safe_file = sanitize_quoted(filename);
        let safe_ct = content_type.replace(['\r', '\n'], "");
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"{safe_field}\"; filename=\"{safe_file}\"\r\n\
                 Content-Type: {safe_ct}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }

    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// Escapes untrusted camera/label strings before rendering HTML notifications (e.g. Telegram HTML parse mode).
pub fn escape_html_caption(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

async fn read_limited_body(mut body: Incoming, max_bytes: usize) -> Result<Vec<u8>, AppError> {
    let mut out = Vec::new();
    while let Some(frame_res) = body.frame().await {
        let frame = frame_res.map_err(|e| AppError::BadGateway(format!("Lỗi đọc HTTP: {e}")))?;
        if let Some(chunk) = frame.data_ref() {
            let remaining = max_bytes.saturating_sub(out.len());
            if remaining == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct HttpRawResponseData {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectSsrfPolicy {
    OutboundService,
    CameraProbe,
}

fn shared_tls_config() -> Result<Arc<rustls::ClientConfig>, AppError> {
    let init = PINNED_TLS_CONFIG.get_or_init(|| {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("Không khởi tạo được phiên bản TLS mặc định: {e}"))?
            .with_native_roots()
            .map_err(|e| format!("Không nạp được chứng chỉ gốc TLS hệ thống: {e}"))?
            .with_no_client_auth();
        Ok(Arc::new(cfg))
    });
    init.as_ref()
        .map(Arc::clone)
        .map_err(|e| AppError::Internal(e.clone()))
}

async fn resolve_target_for_policy(
    target_url: &str,
    policy: RedirectSsrfPolicy,
    strict_probe_literal: bool,
) -> Result<(Url, Vec<SocketAddr>), AppError> {
    match policy {
        RedirectSsrfPolicy::OutboundService => {
            resolve_and_validate_outbound_addrs(target_url, &["http", "https"]).await
        }
        RedirectSsrfPolicy::CameraProbe => {
            let parsed = if strict_probe_literal {
                validate_probe_url(target_url)?
            } else {
                let u = Url::parse(target_url.trim())
                    .map_err(|e| AppError::BadRequest(format!("URL không hợp lệ: {e}")))?;
                if !matches!(u.scheme(), "http" | "https") {
                    return Err(AppError::Forbidden(format!(
                        "Giao thức '{}' không được phép cho camera probe",
                        u.scheme()
                    )));
                }
                u
            };
            let raw_host = parsed
                .host_str()
                .ok_or_else(|| AppError::BadRequest("URL thiếu địa chỉ máy chủ".into()))?;
            let clean = raw_host
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']');
            let port = parsed.port_or_known_default().unwrap_or(80);
            if let Ok(ip) = clean.parse::<IpAddr>() {
                Ok((parsed, vec![SocketAddr::new(ip, port)]))
            } else {
                let (_, ips) = resolve_and_validate_probe_host(raw_host).await?;
                let addrs = ips
                    .into_iter()
                    .map(|ip| SocketAddr::new(ip, port))
                    .collect();
                Ok((parsed, addrs))
            }
        }
    }
}

#[cfg(test)]
async fn validate_redirect_target(
    target_url: &str,
    policy: RedirectSsrfPolicy,
) -> Result<Vec<SocketAddr>, AppError> {
    resolve_target_for_policy(target_url, policy, true)
        .await
        .map(|(_, addrs)| addrs)
}

async fn send_pinned_http1_request(
    target_url: &Url,
    pinned_addrs: &[SocketAddr],
    method: Method,
    headers: &[(String, String)],
    body_bytes: &[u8],
    timeout_dur: Duration,
) -> Result<hyper::Response<Incoming>, AppError> {
    let raw_host = target_url
        .host_str()
        .ok_or_else(|| AppError::BadRequest("URL thiếu địa chỉ máy chủ".into()))?;
    let authority = match target_url.port() {
        Some(p) => format!("{raw_host}:{p}"),
        None => raw_host.to_string(),
    };
    let path = if target_url.path().is_empty() {
        "/"
    } else {
        target_url.path()
    };
    let path_and_query = match target_url.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_string(),
    };

    let has_host_hdr = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
    let mut builder = Request::builder()
        .method(method)
        .uri(&path_and_query)
        .header("user-agent", "SWatch-NVR/1.3")
        .header("content-length", body_bytes.len().to_string())
        .header("connection", "close");
    if !has_host_hdr {
        builder = builder.header("host", &authority);
    }

    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| AppError::BadRequest(format!("Header HTTP không hợp lệ '{k}': {e}")))?;
        let val = HeaderValue::from_str(v)
            .map_err(|e| AppError::BadRequest(format!("Giá trị Header không hợp lệ: {e}")))?;
        builder = builder.header(name, val);
    }

    let req = builder
        .body(full_body(body_bytes.to_vec()))
        .map_err(|e| AppError::Internal(format!("Lỗi dựng request HTTP: {e}")))?;

    let is_https = target_url.scheme().eq_ignore_ascii_case("https");
    let sni_host = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();

    tokio::time::timeout(timeout_dur, async move {
        let tcp = tokio::net::TcpStream::connect(pinned_addrs)
            .await
            .map_err(|e| AppError::BadGateway(format!("Lỗi kết nối HTTP tới thiết bị: {e}")))?;
        let _ = tcp.set_nodelay(true);

        if is_https {
            let tls_cfg = shared_tls_config()?;
            let server_name = ServerName::try_from(sni_host)
                .map_err(|e| AppError::BadRequest(format!("Tên máy chủ TLS không hợp lệ: {e}")))?;
            let tls_stream = TlsConnector::from(tls_cfg)
                .connect(server_name, tcp)
                .await
                .map_err(|e| AppError::BadGateway(format!("Lỗi bắt tay TLS tới thiết bị: {e}")))?;
            let (mut sender, conn) =
                hyper::client::conn::http1::handshake(TokioIo::new(tls_stream))
                    .await
                    .map_err(|e| {
                        AppError::BadGateway(format!("Lỗi kết nối HTTP/TLS tới thiết bị: {e}"))
                    })?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            sender.send_request(req).await.map_err(|e| {
                AppError::BadGateway(format!("Lỗi gửi request HTTP tới thiết bị: {e}"))
            })
        } else {
            let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
                .await
                .map_err(|e| AppError::BadGateway(format!("Lỗi kết nối HTTP tới thiết bị: {e}")))?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            sender.send_request(req).await.map_err(|e| {
                AppError::BadGateway(format!("Lỗi gửi request HTTP tới thiết bị: {e}"))
            })
        }
    })
    .await
    .map_err(|_| AppError::BadGateway("Hết thời gian chờ phản hồi từ thiết bị".into()))?
}

/// Sends an HTTP/HTTPS request via pinned SSRF-validated `SocketAddr`s, following up to 5 HTTP
/// redirects (`301`/`302`/`303`/`307`/`308`) with DNS + SSRF validation on every hop.
pub async fn send_http_request_raw(
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body_bytes: Vec<u8>,
    timeout_dur: Duration,
    max_body_bytes: usize,
) -> Result<HttpRawResponseData, AppError> {
    send_http_request_raw_with_policy(
        method,
        url,
        headers,
        body_bytes,
        timeout_dur,
        max_body_bytes,
        RedirectSsrfPolicy::OutboundService,
    )
    .await
}

pub async fn send_http_request_raw_with_policy(
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body_bytes: Vec<u8>,
    timeout_dur: Duration,
    max_body_bytes: usize,
    redirect_policy: RedirectSsrfPolicy,
) -> Result<HttpRawResponseData, AppError> {
    let (mut current_parsed, mut pinned_addrs) =
        resolve_target_for_policy(url, redirect_policy, false).await?;
    let mut current_method = method;
    let mut current_body = body_bytes;
    let mut current_headers = headers.to_vec();

    for hop in 0..=5 {
        let resp = send_pinned_http1_request(
            &current_parsed,
            &pinned_addrs,
            current_method.clone(),
            &current_headers,
            &current_body,
            timeout_dur,
        )
        .await?;

        let status = resp.status();
        let resp_headers = resp.headers().clone();

        if hop < 5
            && matches!(
                status,
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            )
            && let Some(loc) = resp_headers
                .get(http::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            && let Ok(next_candidate) = current_parsed.join(loc)
        {
            let (next_parsed, next_addrs) =
                resolve_target_for_policy(next_candidate.as_str(), redirect_policy, true).await?;
            if next_parsed.host_str() != current_parsed.host_str()
                || next_parsed.port_or_known_default() != current_parsed.port_or_known_default()
                || next_parsed.scheme() != current_parsed.scheme()
            {
                current_headers.retain(|(k, _)| {
                    !k.eq_ignore_ascii_case("authorization")
                        && !k.eq_ignore_ascii_case("x-api-key")
                        && !k.eq_ignore_ascii_case("cookie")
                });
            }
            if matches!(
                status,
                StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER
            ) {
                current_method = Method::GET;
                current_body.clear();
            }
            current_parsed = next_parsed;
            pinned_addrs = next_addrs;
            continue;
        }

        let raw = tokio::time::timeout(
            timeout_dur,
            read_limited_body(resp.into_body(), max_body_bytes),
        )
        .await
        .map_err(|_| AppError::BadGateway("Hết thời gian đọc phản hồi từ thiết bị".into()))??;

        return Ok(HttpRawResponseData {
            status,
            headers: resp_headers,
            body: Bytes::from(raw),
        });
    }

    Err(AppError::BadGateway(
        "Quá giới hạn chuyển hướng HTTP (tối đa 5 lần)".into(),
    ))
}

/// Sends an HTTP/HTTPS request via `hyper` + `hyper-rustls` returning UTF-8 lossy text.
pub async fn send_http_request(
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body_bytes: Vec<u8>,
    timeout_dur: Duration,
) -> Result<HttpResponseData, AppError> {
    send_http_request_with_policy(
        method,
        url,
        headers,
        body_bytes,
        timeout_dur,
        RedirectSsrfPolicy::OutboundService,
    )
    .await
}

pub async fn send_http_request_with_policy(
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body_bytes: Vec<u8>,
    timeout_dur: Duration,
    redirect_policy: RedirectSsrfPolicy,
) -> Result<HttpResponseData, AppError> {
    let raw = send_http_request_raw_with_policy(
        method,
        url,
        headers,
        body_bytes,
        timeout_dur,
        MAX_RESPONSE_BODY_BYTES,
        redirect_policy,
    )
    .await?;
    Ok(HttpResponseData {
        status: raw.status,
        headers: raw.headers,
        body: String::from_utf8_lossy(&raw.body).into_owned(),
    })
}

/// Fetches binary bytes via HTTP GET with automatic HTTP Digest or Basic auth fallback.
pub async fn http_get_bytes_with_auth(
    url: &Url,
    username: &str,
    password: &str,
    timeout_dur: Duration,
    max_bytes: usize,
) -> Result<Bytes, AppError> {
    let first = send_http_request_raw_with_policy(
        Method::GET,
        url.as_str(),
        &[],
        Vec::new(),
        timeout_dur,
        max_bytes,
        RedirectSsrfPolicy::CameraProbe,
    )
    .await?;

    if first.status.is_success() {
        return Ok(first.body);
    }

    if first.status == StatusCode::UNAUTHORIZED && !username.is_empty() {
        let www_auth = first
            .headers
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let req_uri = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_string(),
        };
        let auth_header = if www_auth.to_ascii_lowercase().starts_with("digest ") {
            build_digest_auth_header(www_auth, "GET", &req_uri, username, password)
        } else {
            let creds = B64.encode(format!("{username}:{password}"));
            Some(format!("Basic {creds}"))
        };

        if let Some(hdr) = auth_header {
            let auth_headers = vec![("authorization".to_string(), hdr)];
            let retry = send_http_request_raw_with_policy(
                Method::GET,
                url.as_str(),
                &auth_headers,
                Vec::new(),
                timeout_dur,
                max_bytes,
                RedirectSsrfPolicy::CameraProbe,
            )
            .await?;
            if retry.status.is_success() {
                return Ok(retry.body);
            }
            return Err(AppError::BadGateway(format!(
                "Camera từ chối Snapshot ({})",
                retry.status
            )));
        }
    }

    Err(AppError::BadGateway(format!(
        "Camera trả về HTTP {} khi lấy snapshot",
        first.status
    )))
}

/// Builds an HTTP Digest `Authorization` header from a `WWW-Authenticate: Digest ...` challenge.
pub fn build_digest_auth_header(
    challenge: &str,
    method: &str,
    uri: &str,
    username: &str,
    password: &str,
) -> Option<String> {
    let rest = challenge
        .strip_prefix("Digest ")
        .or_else(|| challenge.strip_prefix("digest "))?;
    let mut params = HashMap::new();
    for part in rest.split(',') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            params.insert(
                k.trim().to_ascii_lowercase(),
                v.trim().trim_matches('"').to_string(),
            );
        }
    }
    let realm = params.get("realm")?;
    let nonce = params.get("nonce")?;
    let qop = params.get("qop").map(|q| {
        if q.split(',').any(|item| item.trim() == "auth") {
            "auth"
        } else {
            q.split(',').next().unwrap_or("auth").trim()
        }
    });

    let md5_hex = |s: &str| {
        let mut h = Md5::new();
        h.update(s.as_bytes());
        hex::encode(h.finalize())
    };
    let ha1 = md5_hex(&format!("{username}:{realm}:{password}"));
    let ha2 = md5_hex(&format!("{method}:{uri}"));

    if let Some(qop_val) = qop {
        let nc = "00000001";
        let cnonce = random_alphanumeric(12);
        let resp = md5_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:{qop_val}:{ha2}"));
        let opaque = params
            .get("opaque")
            .map(|o| format!(", opaque=\"{o}\""))
            .unwrap_or_default();
        Some(format!(
            "Digest username=\"{username}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", qop={qop_val}, nc={nc}, cnonce=\"{cnonce}\", response=\"{resp}\"{opaque}"
        ))
    } else {
        let resp = md5_hex(&format!("{ha1}:{nonce}:{ha2}"));
        Some(format!(
            "Digest username=\"{username}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{resp}\""
        ))
    }
}

// Re-use `md-5` crate aliased explicitly to avoid collision
use md5 as md5_crate;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn redirect_policy_blocks_ssrf_metadata_and_loopback_camera_redirects() {
        assert!(
            validate_redirect_target(
                "http://169.254.169.254/latest/meta-data/",
                RedirectSsrfPolicy::OutboundService
            )
            .await
            .is_err()
        );
        assert!(
            validate_redirect_target(
                "http://127.0.0.1:8080/api/v1/users",
                RedirectSsrfPolicy::CameraProbe
            )
            .await
            .is_err()
        );
        assert!(
            validate_redirect_target(
                "http://192.168.1.50:80/onvif/media",
                RedirectSsrfPolicy::CameraProbe
            )
            .await
            .is_ok()
        );
    }

    #[tokio::test]
    async fn pinned_http_client_strips_sensitive_headers_on_redirect_and_fails_closed_on_dns() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        assert!(
            send_http_request(
                Method::GET,
                "http://nonexistent.invalid/hook",
                &[],
                Vec::new(),
                Duration::from_secs(2),
            )
            .await
            .is_err()
        );

        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_srv = tokio::spawn(async move {
            let (mut sock, _) = target_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let lower = req_text.to_ascii_lowercase();
            assert!(
                !lower.contains("cookie:"),
                "cookie must be stripped: {req_text}"
            );
            assert!(
                !lower.contains("authorization:"),
                "auth must be stripped: {req_text}"
            );
            let body = "ok-final";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let hop0_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hop0_port = hop0_listener.local_addr().unwrap().port();
        let hop0_srv = tokio::spawn(async move {
            let (mut sock, _) = hop0_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await.unwrap();
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/done\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let headers = vec![
            ("authorization".to_string(), "Bearer secret".to_string()),
            ("cookie".to_string(), "sid=abc".to_string()),
        ];
        let res = send_http_request(
            Method::GET,
            &format!("http://127.0.0.1:{hop0_port}/start"),
            &headers,
            Vec::new(),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(res.status, StatusCode::OK);
        assert_eq!(res.body, "ok-final");
        hop0_srv.await.unwrap();
        target_srv.await.unwrap();
    }
}
