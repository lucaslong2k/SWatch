use std::fmt;
use std::path::Path;
use std::time::Duration;

use http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use url::Url;

use super::http_client::{full_body, shared_https_client};
use crate::modules::system::update_manifest::{is_local_http_allowed, validate_release_url};

pub const MIN_DOWNLOAD_BYTES: u64 = 1024 * 1024;
pub const MAX_DOWNLOAD_BYTES: u64 = 128 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 5;

#[derive(Debug, Clone)]
pub struct StreamDownloadOutcome {
    pub bytes_written: u64,
    pub sha256_hex: String,
}

#[derive(Debug, Clone)]
pub struct StreamDownloadError {
    pub message: String,
    pub transient: bool,
    pub retry_after_secs: Option<u64>,
}

impl StreamDownloadError {
    fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            transient: false,
            retry_after_secs: None,
        }
    }

    fn transient(message: impl Into<String>, retry_after_secs: Option<u64>) -> Self {
        Self {
            message: message.into(),
            transient: true,
            retry_after_secs,
        }
    }
}

impl fmt::Display for StreamDownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StreamDownloadError {}

fn parse_retry_after(headers: &http::HeaderMap) -> Option<u64> {
    headers
        .get(http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

pub async fn stream_http_to_file(
    url: &str,
    dest: &Path,
    min_bytes: u64,
    max_bytes: u64,
    timeout: Duration,
) -> Result<StreamDownloadOutcome, StreamDownloadError> {
    let client =
        shared_https_client().map_err(|e| StreamDownloadError::permanent(e.to_string()))?;
    let mut current = Url::parse(url)
        .map_err(|e| StreamDownloadError::permanent(format!("URL không hợp lệ: {e}")))?;

    for _ in 0..=MAX_REDIRECT_HOPS {
        let request = Request::builder()
            .method(Method::GET)
            .uri(current.as_str())
            .header("user-agent", "SWatch-NVR/1.0")
            .body(full_body(Vec::new()))
            .map_err(|e| StreamDownloadError::permanent(format!("Lỗi dựng request: {e}")))?;

        let response = tokio::time::timeout(timeout, client.request(request))
            .await
            .map_err(|_| {
                StreamDownloadError::transient("Hết thời gian chờ máy chủ phát hành", None)
            })?
            .map_err(|e| StreamDownloadError::transient(format!("Lỗi kết nối: {e}"), None))?;

        let status = response.status();
        if is_redirect(status) {
            let next = response
                .headers()
                .get(http::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|loc| current.join(loc.trim()).ok())
                .ok_or_else(|| {
                    StreamDownloadError::permanent("Chuyển hướng thiếu Location hợp lệ")
                })?;
            validate_release_url(next.as_str(), is_local_http_allowed())
                .map_err(|e| StreamDownloadError::permanent(e.to_string()))?;
            current = next;
            continue;
        }
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            return Err(StreamDownloadError::transient(
                format!("Máy chủ phát hành trả HTTP {status}"),
                parse_retry_after(response.headers()),
            ));
        }
        if !status.is_success() {
            return Err(StreamDownloadError::permanent(format!(
                "Máy chủ phát hành trả HTTP {status}"
            )));
        }
        if let Some(declared) = response
            .headers()
            .get(http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            && !(min_bytes..=max_bytes).contains(&declared)
        {
            return Err(StreamDownloadError::permanent(format!(
                "Kích thước tệp khai báo {declared} B nằm ngoài khoảng cho phép"
            )));
        }
        return write_body_to_file(response.into_body(), dest, min_bytes, max_bytes, timeout).await;
    }

    Err(StreamDownloadError::permanent(
        "Quá giới hạn chuyển hướng HTTP (tối đa 5 lần)",
    ))
}

async fn write_body_to_file(
    mut body: hyper::body::Incoming,
    dest: &Path,
    min_bytes: u64,
    max_bytes: u64,
    timeout: Duration,
) -> Result<StreamDownloadOutcome, StreamDownloadError> {
    let io_err = |e: std::io::Error| StreamDownloadError::permanent(format!("Lỗi ghi đĩa: {e}"));
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(io_err)?;
    }
    let mut file = tokio::fs::File::create(dest).await.map_err(io_err)?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;

    loop {
        let frame = tokio::time::timeout(timeout, body.frame())
            .await
            .map_err(|_| {
                StreamDownloadError::transient("Hết thời gian chờ dữ liệu tải về", None)
            })?;
        let Some(frame) = frame else { break };
        let frame =
            frame.map_err(|e| StreamDownloadError::transient(format!("Đứt kết nối: {e}"), None))?;
        let Some(chunk) = frame.data_ref() else {
            continue;
        };
        written += chunk.len() as u64;
        if written > max_bytes {
            drop(file);
            let _ = tokio::fs::remove_file(dest).await;
            return Err(StreamDownloadError::permanent(
                "Tệp tải về vượt trần kích thước",
            ));
        }
        hasher.update(chunk);
        file.write_all(chunk).await.map_err(io_err)?;
    }

    file.flush().await.map_err(io_err)?;
    file.sync_all().await.map_err(io_err)?;
    if written < min_bytes {
        let _ = tokio::fs::remove_file(dest).await;
        return Err(StreamDownloadError::permanent(
            "Tệp tải về nhỏ hơn mức tối thiểu cho phép",
        ));
    }
    Ok(StreamDownloadOutcome {
        bytes_written: written,
        sha256_hex: hex::encode(hasher.finalize()),
    })
}
