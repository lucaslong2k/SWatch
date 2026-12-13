use std::fmt::Write as _;
use std::time::Instant;

use async_trait::async_trait;
use http::Method;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use crate::utils::api_response::AppError;
use crate::utils::s3_sigv4::{
    S3SignerConfig, aws_uri_encode, extract_xml_tag, format_s3_http_error, send_s3_request,
};

use super::offsite_uploader_trait::{BoxedAsyncRead, OffsiteEvidenceUploader};

pub const DEFAULT_S3_PART_SIZE: usize = 8 * 1024 * 1024;
const S3_OP_TIMEOUT_SECS: u64 = 120;
const S3_HEAD_TIMEOUT_SECS: u64 = 15;

pub struct S3EvidenceUploader {
    cfg: S3SignerConfig,
    part_size: usize,
}

struct MultipartAbortGuard {
    cfg: S3SignerConfig,
    object_key: String,
    upload_id: Option<String>,
}

impl MultipartAbortGuard {
    fn disarm(&mut self) {
        self.upload_id = None;
    }

    async fn abort_now(&mut self) {
        if let Some(id) = self.upload_id.take() {
            let query = format!("uploadId={}", aws_uri_encode(&id, true));
            let _ = send_s3_request(
                &self.cfg,
                Method::DELETE,
                &self.object_key,
                Some(&query),
                &[],
                b"",
                30,
            )
            .await;
        }
    }
}

impl Drop for MultipartAbortGuard {
    fn drop(&mut self) {
        if let Some(id) = self.upload_id.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let cfg = self.cfg.clone();
            let key = self.object_key.clone();
            handle.spawn(async move {
                let query = format!("uploadId={}", aws_uri_encode(&id, true));
                let _ =
                    send_s3_request(&cfg, Method::DELETE, &key, Some(&query), &[], b"", 30).await;
            });
        }
    }
}

impl S3EvidenceUploader {
    pub fn from_plugin_config(endpoint_url: &str, cfg_val: &Value) -> Result<Self, AppError> {
        let preset = cfg_val
            .get("provider_preset")
            .or_else(|| cfg_val.get("provider"))
            .and_then(|v| v.as_str())
            .unwrap_or("cloudflare_r2")
            .trim()
            .to_ascii_lowercase();

        let bucket = cfg_val
            .get("bucket")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let access_key_id = cfg_val
            .get("access_key_id")
            .or_else(|| cfg_val.get("access_key"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let secret_access_key = cfg_val
            .get("secret_access_key")
            .or_else(|| cfg_val.get("secret_key"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        if endpoint_url.trim().is_empty()
            || bucket.is_empty()
            || access_key_id.is_empty()
            || secret_access_key.is_empty()
        {
            return Err(AppError::BadRequest(
                "Plugin S3/R2 yêu cầu endpoint_url, bucket, access_key_id và secret_access_key"
                    .into(),
            ));
        }

        let default_region = match preset.as_str() {
            "cloudflare_r2" | "r2" => "auto",
            "backblaze_b2" | "b2" => "us-west-004",
            _ => "us-east-1",
        };
        let region = cfg_val
            .get("region")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_region)
            .to_string();

        let prefix = cfg_val
            .get("key_prefix")
            .or_else(|| cfg_val.get("prefix"))
            .and_then(|v| v.as_str())
            .unwrap_or("swatch")
            .trim()
            .to_string();

        let force_path_style = cfg_val
            .get("force_path_style")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        Ok(Self {
            cfg: S3SignerConfig {
                endpoint: endpoint_url.trim().to_string(),
                region,
                bucket,
                prefix,
                access_key_id,
                secret_access_key,
                force_path_style,
            },
            part_size: DEFAULT_S3_PART_SIZE,
        })
    }

    pub fn resolved_object_key(&self, key: &str) -> String {
        self.cfg.object_key(key)
    }

    /// Lightweight HeadBucket connectivity check measuring roundtrip latency (0 objects written).
    pub async fn head_bucket(&self) -> Result<u64, AppError> {
        let started = Instant::now();
        let (status, _, body) = send_s3_request(
            &self.cfg,
            Method::HEAD,
            "",
            None,
            &[],
            b"",
            S3_HEAD_TIMEOUT_SECS,
        )
        .await?;
        let latency_ms = started.elapsed().as_millis() as u64;
        if status.is_success() {
            Ok(latency_ms)
        } else {
            Err(format_s3_http_error("HeadBucket", status, &body))
        }
    }

    pub async fn put_single_object(
        &self,
        key: &str,
        payload: &[u8],
        content_type: &str,
    ) -> Result<String, AppError> {
        let object_key = self.resolved_object_key(key);
        let (status, _, body) = send_s3_request(
            &self.cfg,
            Method::PUT,
            &object_key,
            None,
            &[("content-type", content_type)],
            payload,
            S3_OP_TIMEOUT_SECS,
        )
        .await?;
        if status.is_success() {
            Ok(object_key)
        } else {
            Err(format_s3_http_error("PutObject", status, &body))
        }
    }

    async fn initiate_multipart(&self, object_key: &str) -> Result<String, AppError> {
        let (status, _, body) = send_s3_request(
            &self.cfg,
            Method::POST,
            object_key,
            Some("uploads="),
            &[("content-type", "application/octet-stream")],
            b"",
            30,
        )
        .await?;
        if !status.is_success() {
            return Err(format_s3_http_error("CreateMultipartUpload", status, &body));
        }
        let xml = String::from_utf8_lossy(&body);
        extract_xml_tag(&xml, "UploadId").ok_or_else(|| {
            AppError::BadGateway("S3/R2 không trả về UploadId khi khởi tạo Multipart".into())
        })
    }

    async fn upload_part(
        &self,
        object_key: &str,
        upload_id: &str,
        part_number: usize,
        payload: &[u8],
    ) -> Result<String, AppError> {
        let query = format!(
            "partNumber={part_number}&uploadId={}",
            aws_uri_encode(upload_id, true)
        );
        let (status, headers, body) = send_s3_request(
            &self.cfg,
            Method::PUT,
            object_key,
            Some(&query),
            &[("content-type", "application/octet-stream")],
            payload,
            S3_OP_TIMEOUT_SECS,
        )
        .await?;
        if !status.is_success() {
            return Err(format_s3_http_error(
                &format!("UploadPart #{part_number}"),
                status,
                &body,
            ));
        }
        headers
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().trim_matches('"').to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadGateway("Thiếu ETag trong phản hồi UploadPart".into()))
    }

    async fn complete_multipart(
        &self,
        object_key: &str,
        upload_id: &str,
        parts: &[(usize, String)],
    ) -> Result<(), AppError> {
        let mut xml = String::with_capacity(parts.len() * 64 + 64);
        let _ = write!(xml, "<CompleteMultipartUpload>");
        for (num, etag) in parts {
            let _ = write!(
                xml,
                "<Part><PartNumber>{num}</PartNumber><ETag>\"{etag}\"</ETag></Part>"
            );
        }
        let _ = write!(xml, "</CompleteMultipartUpload>");

        let query = format!("uploadId={}", aws_uri_encode(upload_id, true));
        let (status, _, body) = send_s3_request(
            &self.cfg,
            Method::POST,
            object_key,
            Some(&query),
            &[("content-type", "application/xml")],
            xml.as_bytes(),
            60,
        )
        .await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format_s3_http_error(
                "CompleteMultipartUpload",
                status,
                &body,
            ))
        }
    }
}

async fn fill_part_buffer(
    reader: &mut BoxedAsyncRead,
    buf: &mut [u8],
    already_filled: usize,
) -> Result<(usize, bool), AppError> {
    let mut filled = already_filled;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..]).await.map_err(|e| {
            AppError::BadGateway(format!("Luồng dữ liệu bằng chứng gián đoạn: {e}"))
        })?;
        if n == 0 {
            return Ok((filled, true));
        }
        filled += n;
    }
    Ok((filled, false))
}

#[async_trait]
impl OffsiteEvidenceUploader for S3EvidenceUploader {
    /// Streams evidence from an `AsyncRead` into an 8 MiB rolling RAM buffer (zero temp files on disk).
    /// Uses single `PutObject` for payloads `<= 8 MiB`, or multipart upload with abort-guard for `> 8 MiB`.
    async fn upload_evidence(
        &self,
        key: &str,
        mut reader: BoxedAsyncRead,
        _size_hint: u64,
    ) -> Result<String, AppError> {
        let object_key = self.resolved_object_key(key);
        let mut buf = vec![0u8; self.part_size];
        let (first_len, mut eof) = fill_part_buffer(&mut reader, &mut buf, 0).await?;

        if eof {
            let (status, _, body) = send_s3_request(
                &self.cfg,
                Method::PUT,
                &object_key,
                None,
                &[("content-type", "application/octet-stream")],
                &buf[..first_len],
                S3_OP_TIMEOUT_SECS,
            )
            .await?;
            if status.is_success() {
                return Ok(object_key);
            }
            return Err(format_s3_http_error("PutObject", status, &body));
        }

        // More than 8 MiB: peek next byte to confirm EOF wasn't at exact boundary.
        let mut extra_byte = [0u8; 1];
        let n_peek = reader.read(&mut extra_byte).await.map_err(|e| {
            AppError::BadGateway(format!("Luồng dữ liệu bằng chứng gián đoạn: {e}"))
        })?;
        if n_peek == 0 {
            let (status, _, body) = send_s3_request(
                &self.cfg,
                Method::PUT,
                &object_key,
                None,
                &[("content-type", "application/octet-stream")],
                &buf[..first_len],
                S3_OP_TIMEOUT_SECS,
            )
            .await?;
            if status.is_success() {
                return Ok(object_key);
            }
            return Err(format_s3_http_error("PutObject", status, &body));
        }

        let upload_id = self.initiate_multipart(&object_key).await?;
        let mut guard = MultipartAbortGuard {
            cfg: self.cfg.clone(),
            object_key: object_key.clone(),
            upload_id: Some(upload_id.clone()),
        };

        let mut parts = Vec::new();
        let etag1 = match self
            .upload_part(&object_key, &upload_id, 1, &buf[..first_len])
            .await
        {
            Ok(et) => et,
            Err(err) => {
                guard.abort_now().await;
                return Err(err);
            }
        };
        parts.push((1, etag1));

        buf[0] = extra_byte[0];
        let mut prefilled = 1usize;
        let mut part_num = 2usize;

        while prefilled > 0 || !eof {
            let (len, hit_eof) = fill_part_buffer(&mut reader, &mut buf, prefilled).await?;
            eof = hit_eof;
            prefilled = 0;
            if len == 0 {
                break;
            }
            let etag = match self
                .upload_part(&object_key, &upload_id, part_num, &buf[..len])
                .await
            {
                Ok(et) => et,
                Err(err) => {
                    guard.abort_now().await;
                    return Err(err);
                }
            };
            parts.push((part_num, etag));
            part_num += 1;
            if eof {
                break;
            }
        }

        if let Err(err) = self
            .complete_multipart(&object_key, &upload_id, &parts)
            .await
        {
            guard.abort_now().await;
            return Err(err);
        }
        guard.disarm();
        Ok(object_key)
    }
}
