use std::fmt;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use md5::{Digest, Md5};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;

const RTSP_TIMEOUT: Duration = Duration::from_secs(4);
const G711_FRAME_BYTES: usize = 160; // 20 ms at 8000 Hz

#[derive(Debug, Clone)]
pub enum BackchannelError {
    Unsupported(String),
    Transport(String),
}

impl fmt::Display for BackchannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(msg) => write!(f, "{msg}"),
            Self::Transport(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for BackchannelError {}

#[derive(Debug)]
struct RtspResponse {
    status_code: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl RtspResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Direct Pure-Rust RTSP ONVIF Two-Way Audio (`www.onvif.org/ver20/backchannel`) TX client.
/// Negotiates `DESCRIBE` (with `Require: www.onvif.org/ver20/backchannel`), `SETUP`
/// (`RTP/AVP/TCP;unicast;interleaved=0-1;mode=play`), `PLAY`, and streams `$`-interleaved
/// G.711 RTP frames directly to IP camera speakers without `go2rtc`.
pub struct RtspOnvifBackchannelClient {
    stream: TcpStream,
    base_url: String,
    session_id: String,
    auth_header: Option<String>,
    cseq: u32,
    interleaved_channel: u8,
    payload_type: u8,
    rtp_seq: u16,
    rtp_ts: u32,
    rtp_ssrc: u32,
}

impl RtspOnvifBackchannelClient {
    pub async fn connect(
        rtsp_url: &str,
        username: &str,
        password: &str,
    ) -> Result<Self, BackchannelError> {
        let mut parsed = Url::parse(rtsp_url)
            .map_err(|e| BackchannelError::Transport(format!("URL RTSP không hợp lệ: {e}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| BackchannelError::Transport("Thiếu host trong RTSP URL".into()))?
            .to_string();
        let port = parsed.port().unwrap_or(554);
        let eff_user = if !username.is_empty() {
            username.to_string()
        } else {
            parsed.username().to_string()
        };
        let eff_pass = if !password.is_empty() {
            password.to_string()
        } else {
            parsed.password().unwrap_or("").to_string()
        };
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        let clean_url = parsed.to_string();

        let mut stream =
            tokio::time::timeout(RTSP_TIMEOUT, TcpStream::connect((host.as_str(), port)))
                .await
                .map_err(|_| {
                    BackchannelError::Transport("Kết nối RTSP backchannel quá thời gian".into())
                })?
                .map_err(|e| {
                    BackchannelError::Transport(format!("Không thể kết nối TCP RTSP: {e}"))
                })?;

        let mut cseq = 1u32;
        let mut auth_header: Option<String> = None;

        let mut desc = send_rtsp_request(
            &mut stream,
            "DESCRIBE",
            &clean_url,
            cseq,
            &[
                ("Accept", "application/sdp"),
                ("Require", "www.onvif.org/ver20/backchannel"),
            ],
            None,
        )
        .await?;
        cseq += 1;

        if desc.status_code == 401 && !eff_user.is_empty() {
            if let Some(www_auth) = desc.header("www-authenticate") {
                auth_header =
                    build_rtsp_auth_header(www_auth, "DESCRIBE", &clean_url, &eff_user, &eff_pass);
            }
            if let Some(ref auth) = auth_header {
                desc = send_rtsp_request(
                    &mut stream,
                    "DESCRIBE",
                    &clean_url,
                    cseq,
                    &[
                        ("Accept", "application/sdp"),
                        ("Require", "www.onvif.org/ver20/backchannel"),
                    ],
                    Some(auth.as_str()),
                )
                .await?;
                cseq += 1;
            }
        }

        if desc.status_code == 551 {
            return Err(BackchannelError::Unsupported(
                "Camera trả về 551 Option Not Supported cho ONVIF backchannel".into(),
            ));
        }
        if desc.status_code != 200 {
            return Err(BackchannelError::Unsupported(format!(
                "Camera từ chối RTSP DESCRIBE backchannel (HTTP/RTSP {})",
                desc.status_code
            )));
        }

        let (control_uri, payload_type) = parse_sendonly_audio_track(&desc.body, &clean_url)
            .ok_or_else(|| {
                BackchannelError::Unsupported(
                    "Camera SDP không có track audio a=sendonly (không hỗ trợ ONVIF backchannel)"
                        .into(),
                )
            })?;

        let setup_auth = desc
            .header("www-authenticate")
            .and_then(|w| build_rtsp_auth_header(w, "SETUP", &control_uri, &eff_user, &eff_pass))
            .or_else(|| auth_header.clone());
        let setup = send_rtsp_request(
            &mut stream,
            "SETUP",
            &control_uri,
            cseq,
            &[
                ("Require", "www.onvif.org/ver20/backchannel"),
                ("Transport", "RTP/AVP/TCP;unicast;interleaved=0-1;mode=play"),
            ],
            setup_auth.as_deref(),
        )
        .await?;
        cseq += 1;

        if setup.status_code != 200 {
            return Err(BackchannelError::Unsupported(format!(
                "Camera từ chối RTSP SETUP backchannel ({})",
                setup.status_code
            )));
        }

        let session_id = setup
            .header("session")
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                BackchannelError::Unsupported("Camera không trả về header Session khi SETUP".into())
            })?;
        let interleaved_channel = setup
            .header("transport")
            .and_then(parse_interleaved_channel)
            .unwrap_or(0);

        let play_auth = auth_header.clone();
        let play = send_rtsp_request(
            &mut stream,
            "PLAY",
            &clean_url,
            cseq,
            &[
                ("Session", session_id.as_str()),
                ("Require", "www.onvif.org/ver20/backchannel"),
            ],
            play_auth.as_deref(),
        )
        .await?;
        cseq += 1;

        if play.status_code != 200 {
            return Err(BackchannelError::Unsupported(format!(
                "Camera từ chối RTSP PLAY backchannel ({})",
                play.status_code
            )));
        }

        Ok(Self {
            stream,
            base_url: clean_url,
            session_id,
            auth_header,
            cseq,
            interleaved_channel,
            payload_type,
            rtp_seq: 1,
            rtp_ts: 0,
            rtp_ssrc: 0x5357_4243, // "SWBC"
        })
    }

    pub fn codec_name(&self) -> &'static str {
        if self.payload_type == 8 {
            "pcma"
        } else {
            "pcmu"
        }
    }

    pub async fn send_g711_audio(&mut self, g711_bytes: &[u8]) -> Result<(), BackchannelError> {
        for chunk in g711_bytes.chunks(G711_FRAME_BYTES) {
            if chunk.is_empty() {
                continue;
            }
            let rtp_len = 12 + chunk.len();
            let mut frame = Vec::with_capacity(4 + rtp_len);
            frame.push(b'$');
            frame.push(self.interleaved_channel);
            frame.extend_from_slice(&(rtp_len as u16).to_be_bytes());
            // RTP v2 header
            frame.push(0x80);
            frame.push(self.payload_type & 0x7F);
            frame.extend_from_slice(&self.rtp_seq.to_be_bytes());
            frame.extend_from_slice(&self.rtp_ts.to_be_bytes());
            frame.extend_from_slice(&self.rtp_ssrc.to_be_bytes());
            frame.extend_from_slice(chunk);

            tokio::time::timeout(RTSP_TIMEOUT, self.stream.write_all(&frame))
                .await
                .map_err(|_| {
                    BackchannelError::Transport("Gửi gói RTP backchannel quá thời gian".into())
                })?
                .map_err(|e| {
                    BackchannelError::Transport(format!("Lỗi ghi gói RTP backchannel: {e}"))
                })?;

            self.rtp_seq = self.rtp_seq.wrapping_add(1);
            self.rtp_ts = self.rtp_ts.wrapping_add(chunk.len() as u32);
        }
        Ok(())
    }

    pub async fn teardown(mut self) {
        let _ = send_rtsp_request(
            &mut self.stream,
            "TEARDOWN",
            &self.base_url,
            self.cseq,
            &[("Session", self.session_id.as_str())],
            self.auth_header.as_deref(),
        )
        .await;
    }
}

async fn send_rtsp_request(
    stream: &mut TcpStream,
    method: &str,
    uri: &str,
    cseq: u32,
    extra_headers: &[(&str, &str)],
    auth_header: Option<&str>,
) -> Result<RtspResponse, BackchannelError> {
    let mut req =
        format!("{method} {uri} RTSP/1.0\r\nCSeq: {cseq}\r\nUser-Agent: SWatch-NVR/1.0\r\n");
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(auth) = auth_header {
        req.push_str(&format!("Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");

    tokio::time::timeout(RTSP_TIMEOUT, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| BackchannelError::Transport("Ghi lệnh RTSP quá thời gian".into()))?
        .map_err(|e| BackchannelError::Transport(format!("Lỗi ghi lệnh RTSP: {e}")))?;

    read_rtsp_response(stream).await
}

async fn read_rtsp_response(stream: &mut TcpStream) -> Result<RtspResponse, BackchannelError> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            return Err(BackchannelError::Transport(
                "Header RTSP vượt 64 KiB".into(),
            ));
        }
        let n = tokio::time::timeout(RTSP_TIMEOUT, stream.read(&mut tmp))
            .await
            .map_err(|_| BackchannelError::Transport("Đọc phản hồi RTSP quá thời gian".into()))?
            .map_err(|e| BackchannelError::Transport(format!("Lỗi đọc RTSP: {e}")))?;
        if n == 0 {
            return Err(BackchannelError::Transport(
                "Camera đóng kết nối RTSP".into(),
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(500);

    let mut headers = Vec::new();
    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_len = val.parse().unwrap_or(0).min(64 * 1024);
            }
            headers.push((key, val));
        }
    }

    let body_start = header_end + 4;
    while buf.len() < body_start + content_len {
        let n = tokio::time::timeout(RTSP_TIMEOUT, stream.read(&mut tmp))
            .await
            .map_err(|_| BackchannelError::Transport("Đọc body SDP RTSP quá thời gian".into()))?
            .map_err(|e| BackchannelError::Transport(format!("Lỗi đọc body RTSP: {e}")))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body_end = (body_start + content_len).min(buf.len());
    let body = String::from_utf8_lossy(&buf[body_start..body_end]).to_string();

    Ok(RtspResponse {
        status_code,
        headers,
        body,
    })
}

fn parse_sendonly_audio_track(sdp: &str, base_url: &str) -> Option<(String, u8)> {
    let mut in_audio = false;
    let mut is_sendonly = false;
    let mut control: Option<String> = None;
    let mut pt: u8 = 0;
    let mut saw_pcma = false;
    let mut saw_pcmu = false;

    let finalize = |in_a: bool,
                    sendonly: bool,
                    ctrl: &Option<String>,
                    cur_pt: u8,
                    pcmu: bool,
                    pcma: bool|
     -> Option<(String, u8)> {
        if !in_a || !sendonly {
            return None;
        }
        let resolved_pt = if pcmu {
            0
        } else if pcma {
            8
        } else {
            cur_pt
        };
        let resolved_uri = match ctrl.as_deref() {
            Some(c) if c.starts_with("rtsp://") || c.starts_with("rtsps://") => c.to_string(),
            Some(c) if !c.is_empty() && c != "*" => {
                format!(
                    "{}/{}",
                    base_url.trim_end_matches('/'),
                    c.trim_start_matches('/')
                )
            }
            _ => base_url.to_string(),
        };
        Some((resolved_uri, resolved_pt))
    };

    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if line.starts_with("m=") {
            if let Some(found) = finalize(in_audio, is_sendonly, &control, pt, saw_pcmu, saw_pcma) {
                return Some(found);
            }
            in_audio = line.starts_with("m=audio ");
            is_sendonly = false;
            control = None;
            saw_pcma = false;
            saw_pcmu = false;
            pt = line
                .split_whitespace()
                .nth(3)
                .and_then(|p| p.parse::<u8>().ok())
                .unwrap_or(0);
            if pt == 0 {
                saw_pcmu = true;
            } else if pt == 8 {
                saw_pcma = true;
            }
        } else if in_audio {
            if line.eq_ignore_ascii_case("a=sendonly") {
                is_sendonly = true;
            } else if let Some(c) = line.strip_prefix("a=control:") {
                control = Some(c.trim().to_string());
            } else if let Some(rtpmap) = line.strip_prefix("a=rtpmap:") {
                let lower = rtpmap.to_ascii_lowercase();
                if lower.contains("pcmu") {
                    saw_pcmu = true;
                } else if lower.contains("pcma") {
                    saw_pcma = true;
                }
            }
        }
    }

    finalize(in_audio, is_sendonly, &control, pt, saw_pcmu, saw_pcma)
}

fn parse_interleaved_channel(transport: &str) -> Option<u8> {
    for part in transport.split(';') {
        if let Some(val) = part.trim().strip_prefix("interleaved=") {
            let ch = val.split('-').next()?.trim().parse::<u8>().ok()?;
            return Some(ch);
        }
    }
    None
}

fn build_rtsp_auth_header(
    www_auth: &str,
    method: &str,
    uri: &str,
    username: &str,
    password: &str,
) -> Option<String> {
    let trimmed = www_auth.trim();
    if trimmed.to_ascii_lowercase().starts_with("basic") {
        let token = B64.encode(format!("{username}:{password}"));
        return Some(format!("Basic {token}"));
    }
    if trimmed.to_ascii_lowercase().starts_with("digest") {
        let realm = extract_quoted_param(trimmed, "realm")?;
        let nonce = extract_quoted_param(trimmed, "nonce")?;
        let ha1 = md5_hex(&format!("{username}:{realm}:{password}"));
        let ha2 = md5_hex(&format!("{method}:{uri}"));
        let response = md5_hex(&format!("{ha1}:{nonce}:{ha2}"));
        return Some(format!(
            "Digest username=\"{username}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{response}\""
        ));
    }
    None
}

fn extract_quoted_param(header: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let start = header.find(&needle)? + needle.len();
    let rest = &header[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn md5_hex(input: &str) -> String {
    let digest = Md5::digest(input.as_bytes());
    let mut out = String::with_capacity(32);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}
