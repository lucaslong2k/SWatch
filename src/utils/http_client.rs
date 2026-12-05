use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use md5_crate::{Digest as _, Md5};
use url::Url;

use super::api_response::AppError;
use super::crypto_helper::random_alphanumeric;

pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 5;
pub const MAX_RESPONSE_BODY_BYTES: usize = 512 * 1024;

pub type HttpBoxBody = BoxBody<Bytes, std::io::Error>;
pub type SharedHttpsClient = Client<HttpsConnector<HttpConnector>, HttpBoxBody>;

static SHARED_HTTPS_CLIENT: OnceLock<Result<SharedHttpsClient, String>> = OnceLock::new();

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
    let mut body = Vec::with_capacity(
        256 + file_field.map(|(_, _, _, b)| b.len()).unwrap_or(0),
    );

    let sanitize_quoted = |raw: &str| -> String {
        raw.replace(['\r', '\n', '"'], "_")
    };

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

/// Sends an HTTP/HTTPS request via `hyper` + `hyper-rustls`, following up to 5 HTTP redirects
/// (`301`/`302`/`303`/`307`/`308` as used by GitHub Releases) and returning bounded raw bytes.
pub async fn send_http_request_raw(
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body_bytes: Vec<u8>,
    timeout_dur: Duration,
    max_body_bytes: usize,
) -> Result<HttpRawResponseData, AppError> {
    let client = shared_https_client()?;
    let mut current_url = url.to_string();
    let mut current_method = method;
    let mut current_body = body_bytes;
    let mut current_headers = headers.to_vec();

    for hop in 0..=5 {
        let mut builder = Request::builder()
            .method(current_method.clone())
            .uri(&current_url)
            .header("user-agent", "SWatch-NVR/1.3")
            .header("content-length", current_body.len().to_string());

        for (k, v) in &current_headers {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| AppError::BadRequest(format!("Header HTTP không hợp lệ '{k}': {e}")))?;
            let val = HeaderValue::from_str(v)
                .map_err(|e| AppError::BadRequest(format!("Giá trị Header không hợp lệ: {e}")))?;
            builder = builder.header(name, val);
        }

        let req = builder
            .body(full_body(current_body.clone()))
            .map_err(|e| AppError::Internal(format!("Lỗi dựng request HTTP: {e}")))?;

        let resp = tokio::time::timeout(timeout_dur, client.request(req))
            .await
            .map_err(|_| AppError::BadGateway("Hết thời gian chờ phản hồi từ thiết bị".into()))?
            .map_err(|e| AppError::BadGateway(format!("Lỗi kết nối HTTP tới thiết bị: {e}")))?;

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
            && let Ok(base_parsed) = Url::parse(&current_url)
            && let Ok(next_parsed) = base_parsed.join(loc)
        {
            if next_parsed.host_str() != base_parsed.host_str() {
                current_headers.retain(|(k, _)| {
                    !k.eq_ignore_ascii_case("authorization") && !k.eq_ignore_ascii_case("x-api-key")
                });
            }
            if matches!(
                status,
                StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER
            ) {
                current_method = Method::GET;
                current_body.clear();
            }
            current_url = next_parsed.to_string();
            continue;
        }

        let raw =
            tokio::time::timeout(timeout_dur, read_limited_body(resp.into_body(), max_body_bytes))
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
    let raw = send_http_request_raw(
        method,
        url,
        headers,
        body_bytes,
        timeout_dur,
        MAX_RESPONSE_BODY_BYTES,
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
    let first = send_http_request_raw(
        Method::GET,
        url.as_str(),
        &[],
        Vec::new(),
        timeout_dur,
        max_bytes,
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
            let retry = send_http_request_raw(
                Method::GET,
                url.as_str(),
                &auth_headers,
                Vec::new(),
                timeout_dur,
                max_bytes,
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
