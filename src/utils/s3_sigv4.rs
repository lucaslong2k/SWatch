use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Method, Request, StatusCode, Uri};
use http_body_util::BodyExt;

use super::api_response::AppError;
use super::crypto_helper::{hmac_sha256, sha256_hex};
use super::http_client::{HttpBoxBody, SharedHttpsClient, full_body, shared_https_client};
use super::ssrf_guard::validate_outbound_service_url;
use super::time_formatter::{format_iso8601_utc, unix_now_secs};

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[derive(Debug, Clone)]
pub struct S3SignerConfig {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub force_path_style: bool,
}

impl S3SignerConfig {
    pub fn object_key(&self, key: &str) -> String {
        let clean_key = key.trim_start_matches('/');
        let clean_prefix = self.prefix.trim_matches('/');
        if clean_prefix.is_empty()
            || clean_key == clean_prefix
            || clean_key.starts_with(&format!("{clean_prefix}/"))
        {
            clean_key.to_string()
        } else {
            format!("{clean_prefix}/{clean_key}")
        }
    }

    pub fn build_target(
        &self,
        object_key: &str,
        query: Option<&str>,
    ) -> Result<(Uri, String, String), AppError> {
        let validated = validate_outbound_service_url(&self.endpoint)?;
        let scheme = validated.scheme();
        let raw_host = validated
            .host_str()
            .ok_or_else(|| AppError::BadRequest("Endpoint S3 thiếu tên miền".into()))?;
        let is_ip_or_localhost =
            raw_host == "localhost" || raw_host.parse::<std::net::IpAddr>().is_ok();
        let use_path_style = self.force_path_style || is_ip_or_localhost;

        let port_suffix = validated
            .port()
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        let host_part = if raw_host.contains(':') && !raw_host.starts_with('[') {
            format!("[{raw_host}]")
        } else {
            raw_host.to_string()
        };

        let base_path = validated.path().trim_end_matches('/');
        let encoded_bucket = aws_uri_encode(&self.bucket, false);
        let clean_key = object_key.trim_start_matches('/');

        let (authority, canonical_uri) = if use_path_style {
            let auth = format!("{host_part}{port_suffix}");
            let uri = if clean_key.is_empty() {
                format!("{base_path}/{encoded_bucket}")
            } else {
                format!(
                    "{base_path}/{encoded_bucket}/{}",
                    aws_uri_encode(clean_key, false)
                )
            };
            (auth, uri)
        } else {
            let auth = if raw_host.starts_with(&format!("{}.", self.bucket)) {
                format!("{host_part}{port_suffix}")
            } else {
                format!("{encoded_bucket}.{host_part}{port_suffix}")
            };
            let uri = if clean_key.is_empty() {
                if base_path.is_empty() {
                    "/".to_string()
                } else {
                    base_path.to_string()
                }
            } else {
                format!("{base_path}/{}", aws_uri_encode(clean_key, false))
            };
            (auth, uri)
        };

        let full_str = match query.filter(|q| !q.is_empty()) {
            Some(q) => format!("{scheme}://{authority}{canonical_uri}?{q}"),
            None => format!("{scheme}://{authority}{canonical_uri}"),
        };
        let uri: Uri = full_str
            .parse()
            .map_err(|e| AppError::Internal(format!("Lỗi tạo URI S3: {e}")))?;

        Ok((uri, authority, canonical_uri))
    }
}

pub fn shared_s3_client() -> Result<&'static SharedHttpsClient, AppError> {
    shared_https_client()
}

pub fn payload_sha256_hex(data: &[u8]) -> String {
    if data.is_empty() {
        EMPTY_SHA256.to_string()
    } else {
        sha256_hex(data)
    }
}

pub fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.as_bytes() {
        let safe = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (!encode_slash && *b == b'/');
        if safe {
            out.push(*b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

fn canonical_query_string(raw_query: &str) -> String {
    if raw_query.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(String, String)> = raw_query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|part| match part.split_once('=') {
            Some((k, v)) => (aws_uri_encode(k, true), aws_uri_encode(v, true)),
            None => (aws_uri_encode(part, true), String::new()),
        })
        .collect();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn amz_dates(ts_secs: i64) -> (String, String) {
    let iso = format_iso8601_utc(ts_secs);
    let amz = iso.replace(['-', ':'], "");
    let date_stamp = amz[..8].to_string();
    (amz, date_stamp)
}

/// Signs an S3/R2 HTTP request with AWS Signature Version 4 using pure-Rust HMAC-SHA256.
pub fn sign_s3_request_at(
    cfg: &S3SignerConfig,
    method: &Method,
    object_key: &str,
    query: Option<&str>,
    extra_headers: &[(&str, &str)],
    payload_bytes: &[u8],
    timestamp_secs: i64,
) -> Result<Request<HttpBoxBody>, AppError> {
    let (uri, host_header, canonical_uri) = cfg.build_target(object_key, query)?;
    let canonical_query = canonical_query_string(uri.query().unwrap_or(""));
    let payload_hash = payload_sha256_hex(payload_bytes);
    let (amz_date, date_stamp) = amz_dates(timestamp_secs);

    let mut headers_to_sign: Vec<(String, String)> = vec![
        ("host".into(), host_header.to_ascii_lowercase()),
        ("x-amz-content-sha256".into(), payload_hash.clone()),
        ("x-amz-date".into(), amz_date.clone()),
    ];
    for (k, v) in extra_headers {
        let lower_k = k.trim().to_ascii_lowercase();
        let trimmed_v = v.trim().to_string();
        if !lower_k.is_empty() && lower_k != "content-length" {
            headers_to_sign.push((lower_k, trimmed_v));
        }
    }
    headers_to_sign.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let canonical_headers = headers_to_sign
        .iter()
        .map(|(k, v)| format!("{k}:{v}\n"))
        .collect::<String>();
    let signed_headers = headers_to_sign
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");

    let canonical_request = format!(
        "{}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        method.as_str()
    );
    let scope = format!("{date_stamp}/{}/s3/aws4_request", cfg.region);
    let canonical_hash = sha256_hex(canonical_request.as_bytes());
    let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{canonical_hash}");

    let k_date = hmac_sha256(
        format!("AWS4{}", cfg.secret_access_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, cfg.region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        cfg.access_key_id
    );

    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header("host", &host_header)
        .header("x-amz-date", &amz_date)
        .header("x-amz-content-sha256", &payload_hash)
        .header("authorization", authorization);
    if !payload_bytes.is_empty() || matches!(*method, Method::PUT | Method::POST) {
        builder = builder.header("content-length", payload_bytes.len().to_string());
    }
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    let body = if payload_bytes.is_empty() {
        full_body(Bytes::new())
    } else {
        full_body(Bytes::copy_from_slice(payload_bytes))
    };
    builder
        .body(body)
        .map_err(|e| AppError::Internal(format!("Lỗi dựng HTTP request S3: {e}")))
}

pub fn sign_s3_request(
    cfg: &S3SignerConfig,
    method: &Method,
    object_key: &str,
    query: Option<&str>,
    extra_headers: &[(&str, &str)],
    payload_bytes: &[u8],
) -> Result<Request<HttpBoxBody>, AppError> {
    sign_s3_request_at(
        cfg,
        method,
        object_key,
        query,
        extra_headers,
        payload_bytes,
        unix_now_secs(),
    )
}

pub async fn send_s3_request(
    cfg: &S3SignerConfig,
    method: Method,
    object_key: &str,
    query: Option<&str>,
    extra_headers: &[(&str, &str)],
    payload_bytes: &[u8],
    timeout_secs: u64,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), AppError> {
    let req = sign_s3_request(
        cfg,
        &method,
        object_key,
        query,
        extra_headers,
        payload_bytes,
    )?;
    let client = shared_s3_client()?;
    let resp = tokio::time::timeout(Duration::from_secs(timeout_secs), client.request(req))
        .await
        .map_err(|_| {
            AppError::BadGateway("Hết thời gian kết nối tới Cloud Storage (S3/R2)".into())
        })?
        .map_err(|e| AppError::BadGateway(format!("Không kết nối được Cloud Storage: {e}")))?;

    let status = resp.status();
    let headers = resp.headers().clone();
    let collected = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        resp.into_body().collect(),
    )
    .await
    .map_err(|_| AppError::BadGateway("Hết thời gian đọc phản hồi từ Cloud Storage".into()))?
    .map_err(|e| AppError::BadGateway(format!("Lỗi đọc phản hồi Cloud Storage: {e}")))?;
    Ok((status, headers, collected.to_bytes().to_vec()))
}

pub fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim().to_string())
}

pub fn format_s3_http_error(action: &str, status: StatusCode, body: &[u8]) -> AppError {
    let text = String::from_utf8_lossy(body);
    let code = extract_xml_tag(&text, "Code");
    let msg = extract_xml_tag(&text, "Message");
    let detail = match (code, msg) {
        (Some(c), Some(m)) => format!("{c}: {m}"),
        (Some(c), None) => c,
        _ => text.trim().chars().take(240).collect(),
    };
    let suffix = if detail.is_empty() {
        String::new()
    } else {
        format!(" ({detail})")
    };
    AppError::BadGateway(format!(
        "S3/R2 {action} thất bại [HTTP {}]{suffix}",
        status.as_u16()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_aws_sigv4_headers_deterministically_for_r2_and_s3() {
        let cfg = S3SignerConfig {
            endpoint: "https://account123.r2.cloudflarestorage.com".into(),
            region: "auto".into(),
            bucket: "my-bucket".into(),
            prefix: "swatch".into(),
            access_key_id: "AKIAEXAMPLE".into(),
            secret_access_key: "SECRETEXAMPLEKEY".into(),
            force_path_style: true,
        };
        assert_eq!(
            cfg.object_key("1/2026-11-28/ev.mp4"),
            "swatch/1/2026-11-28/ev.mp4"
        );
        assert_eq!(
            cfg.object_key("swatch/1/2026-11-28/ev.mp4"),
            "swatch/1/2026-11-28/ev.mp4"
        );

        let req = sign_s3_request_at(
            &cfg,
            &Method::PUT,
            "swatch/1/2026-11-28/ev.mp4",
            Some("partNumber=1&uploadId=up_123"),
            &[("content-type", "video/mp4")],
            b"hello r2",
            1_732_345_678,
        )
        .unwrap();

        assert_eq!(req.headers().get("x-amz-date").unwrap(), "20241123T070758Z");
        let auth = req
            .headers()
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            auth.starts_with(
                "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/20241123/auto/s3/aws4_request,"
            )
        );
        assert!(auth.contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date,"));
        assert_eq!(auth.split("Signature=").nth(1).unwrap().len(), 64);

        let xml = "<InitiateMultipartUploadResult><UploadId>up_xyz</UploadId></InitiateMultipartUploadResult>";
        assert_eq!(extract_xml_tag(xml, "UploadId").as_deref(), Some("up_xyz"));
    }
}
