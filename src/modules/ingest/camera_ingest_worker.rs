use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use retina::client::{
    Credentials, Demuxed, InitialTimestampPolicy, PlayOptions, Session, SessionGroup,
    SessionOptions, SetupOptions, TcpTransportOptions, TeardownPolicy, Transport,
    UdpTransportOptions, UnknownRtcpSsrcPolicy,
};
use retina::codec::{CodecItem, FrameFormat, ParametersRef};
use url::Url;

use crate::extensions::camera_ingest_trait::CameraIngestSource;
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::unix_now_ms;

use super::media_packet::{
    AudioCodecType, MediaPacket, PacketTrack, StreamCodecInfo, VideoCodecType,
};

const STALE_STREAM_TIMEOUT: Duration = Duration::from_secs(15);
const RTSP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);

pub fn rtsp_udp_learned_setting_key(camera_id: i64) -> String {
    format!("rtsp_udp_learned_cam_{camera_id}")
}

pub struct RetinaIngestSource {
    rtsp_url: Url,
    creds: Option<Credentials>,
    transport_pref: String,
    session_group: Arc<SessionGroup>,
    demuxed: Option<Demuxed>,
    video_stream_idx: Option<usize>,
    audio_stream_idx: Option<usize>,
    last_codec_info: Option<Arc<StreamCodecInfo>>,
    session_epoch: u64,
    degraded_video_only: bool,
    prefer_udp_learned: bool,
}

impl RetinaIngestSource {
    pub fn new(
        rtsp_url: Url,
        username: &str,
        password: &str,
        transport_pref: &str,
        session_group: Arc<SessionGroup>,
    ) -> Self {
        let creds = if username.is_empty() {
            None
        } else {
            Some(Credentials {
                username: username.to_string(),
                password: password.to_string(),
            })
        };
        Self {
            rtsp_url,
            creds,
            transport_pref: transport_pref.to_string(),
            session_group,
            demuxed: None,
            video_stream_idx: None,
            audio_stream_idx: None,
            last_codec_info: None,
            session_epoch: 0,
            degraded_video_only: false,
            prefer_udp_learned: false,
        }
    }

    pub fn set_session_epoch(&mut self, epoch: u64) {
        self.session_epoch = epoch;
    }

    pub fn is_degraded_video_only(&self) -> bool {
        self.degraded_video_only
    }

    pub fn prefer_udp_learned(&self) -> bool {
        self.prefer_udp_learned
    }

    pub fn set_prefer_udp_learned(&mut self, prefer_udp: bool) {
        self.prefer_udp_learned = prefer_udp;
    }

    async fn connect_once(
        &mut self,
        transport: Transport,
        allow_audio: bool,
        transport_label: &str,
    ) -> Result<(StreamCodecInfo, bool), (AppError, bool)> {
        let stale = self.session_group.stale_sessions();
        if stale.num_sessions > 0 {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                self.session_group.await_stale_sessions(&stale),
            )
            .await;
        }
        let opts = SessionOptions::default()
            .creds(self.creds.clone())
            .session_group(self.session_group.clone())
            .user_agent("SWatch-NVR/1.0".to_string())
            .teardown(TeardownPolicy::Auto);

        let mut session = tokio::time::timeout(
            RTSP_HANDSHAKE_TIMEOUT,
            Session::describe(self.rtsp_url.clone(), opts),
        )
        .await
        .map_err(|_| {
            (
                AppError::BadGateway(format!("RTSP DESCRIBE quá thời gian ({transport_label})")),
                false,
            )
        })?
        .map_err(|e| {
            (
                AppError::BadGateway(format!("RTSP DESCRIBE thất bại ({transport_label}): {e}")),
                false,
            )
        })?;

        let video_idx = session
            .streams()
            .iter()
            .position(|s| s.media() == "video" && matches!(s.encoding_name(), "h264" | "h265"))
            .ok_or_else(|| {
                (
                    AppError::BadGateway("Không tìm thấy luồng video H.264/H.265".into()),
                    false,
                )
            })?;

        let candidate_audio_idx = session.streams().iter().position(|s| {
            s.media() == "audio"
                && matches!(
                    s.encoding_name().to_ascii_lowercase().as_str(),
                    "mpeg4-generic" | "aac" | "mp4a-latm" | "opus" | "pcmu" | "pcma"
                )
        });
        let sdp_had_audio = candidate_audio_idx.is_some();

        tokio::time::timeout(
            RTSP_HANDSHAKE_TIMEOUT,
            session.setup(
                video_idx,
                SetupOptions::default()
                    .transport(transport.clone())
                    .frame_format(FrameFormat::MP4),
            ),
        )
        .await
        .map_err(|_| {
            (
                AppError::BadGateway(format!(
                    "RTSP SETUP video quá thời gian ({transport_label})"
                )),
                false,
            )
        })?
        .map_err(|e| {
            (
                AppError::BadGateway(format!(
                    "RTSP SETUP video thất bại ({transport_label}): {e}"
                )),
                false,
            )
        })?;

        let mut effective_audio_idx = None;
        if allow_audio && let Some(a_idx) = candidate_audio_idx {
            match tokio::time::timeout(
                RTSP_HANDSHAKE_TIMEOUT,
                session.setup(
                    a_idx,
                    SetupOptions::default()
                        .transport(transport)
                        .frame_format(FrameFormat::MP4),
                ),
            )
            .await
            {
                Ok(Ok(())) => effective_audio_idx = Some(a_idx),
                Ok(Err(e)) => {
                    tracing::warn!(
                        "RTSP SETUP audio thất bại ({transport_label}, tiếp tục không kèm audio): {}",
                        crate::utils::crypto_helper::redact_url_credentials(&e.to_string())
                    );
                }
                Err(_) => {
                    tracing::warn!(
                        "RTSP SETUP audio quá thời gian ({transport_label}, tiếp tục không kèm audio)"
                    );
                }
            }
        }

        let audio_was_setup = effective_audio_idx.is_some();
        let mode_label = if audio_was_setup {
            "video+audio"
        } else {
            "video-only"
        };

        let initial_codec =
            extract_stream_codec_info(session.streams(), video_idx, effective_audio_idx);
        let placeholder =
            fallback_placeholder_codec(session.streams(), video_idx, effective_audio_idx);
        let play_opts = PlayOptions::default()
            .initial_timestamp(InitialTimestampPolicy::Permissive)
            .unknown_rtcp_ssrc(UnknownRtcpSsrcPolicy::Default);

        let demuxed = tokio::time::timeout(RTSP_HANDSHAKE_TIMEOUT, session.play(play_opts))
            .await
            .map_err(|_| {
                (
                    AppError::BadGateway(format!(
                        "RTSP PLAY quá thời gian ({transport_label}, {mode_label})"
                    )),
                    audio_was_setup,
                )
            })?
            .map_err(|e| {
                (
                    AppError::BadGateway(format!(
                        "RTSP PLAY thất bại ({transport_label}, {mode_label}): {e}"
                    )),
                    audio_was_setup,
                )
            })?
            .demuxed()
            .map_err(|e| {
                (
                    AppError::BadGateway(format!(
                        "RTSP demuxed thất bại ({transport_label}, {mode_label}): {e}"
                    )),
                    audio_was_setup,
                )
            })?;

        self.video_stream_idx = Some(video_idx);
        self.audio_stream_idx = effective_audio_idx;
        self.last_codec_info = initial_codec.clone().map(Arc::new);
        self.degraded_video_only = sdp_had_audio && effective_audio_idx.is_none();
        self.demuxed = Some(demuxed);

        Ok((initial_codec.unwrap_or(placeholder), sdp_had_audio))
    }

    async fn connect_with_transport(
        &mut self,
        transport: Transport,
        transport_label: &str,
    ) -> Result<StreamCodecInfo, AppError> {
        match self
            .connect_once(transport.clone(), true, transport_label)
            .await
        {
            Ok((info, _)) => Ok(info),
            Err((err, audio_was_setup)) if should_retry_video_only(audio_was_setup, &err) => {
                let first_line =
                    crate::utils::crypto_helper::redact_url_credentials(&err.to_string());
                let brief = first_line.lines().next().unwrap_or(&first_line);
                tracing::warn!(
                    "RTSP {transport_label} (video+audio) thất bại ({brief}); tự động thử lại {transport_label} với video-only SETUP"
                );
                self.connect_once(transport, false, transport_label)
                    .await
                    .map(|(info, _)| {
                        tracing::info!(
                            "RTSP {transport_label} fallback video-only SETUP thành công"
                        );
                        info
                    })
                    .map_err(|(e, _)| e)
            }
            Err((err, _)) => Err(err),
        }
    }
}

pub fn should_retry_video_only(audio_was_setup: bool, err: &AppError) -> bool {
    if !audio_was_setup {
        return false;
    }
    let msg = err.to_string();
    (msg.contains("RTSP PLAY") || msg.contains("RTSP demuxed")) && msg.contains("video+audio")
}

fn fallback_placeholder_codec(
    streams: &[retina::client::Stream],
    video_idx: usize,
    audio_idx: Option<usize>,
) -> StreamCodecInfo {
    let video_codec = streams
        .get(video_idx)
        .map(|s| match s.encoding_name().to_ascii_lowercase().as_str() {
            "h265" | "hevc" => VideoCodecType::H265,
            "jpeg" => VideoCodecType::Jpeg,
            _ => VideoCodecType::H264,
        })
        .unwrap_or(VideoCodecType::H264);

    let (audio_codec, audio_sample_rate, audio_channels, audio_sample_entry) = audio_idx
        .and_then(|ai| streams.get(ai))
        .map(|ast| {
            let kind = match ast.encoding_name().to_ascii_lowercase().as_str() {
                "mpeg4-generic" | "aac" | "mp4a-latm" => Some(AudioCodecType::Aac),
                "opus" => Some(AudioCodecType::Opus),
                "pcmu" => Some(AudioCodecType::Pcmu),
                "pcma" => Some(AudioCodecType::Pcma),
                _ => None,
            };
            let (rate, ch, entry) = match ast.parameters() {
                Some(ParametersRef::Audio(ap)) => (
                    ap.clock_rate(),
                    ap.channels().get(),
                    ap.mp4_sample_entry().build().ok(),
                ),
                _ => (ast.clock_rate_hz(), 1, None),
            };
            (kind, rate, ch, entry)
        })
        .unwrap_or((None, 0, 0, None));

    StreamCodecInfo {
        video_codec,
        width: 1920,
        height: 1080,
        fps: 25,
        video_sample_entry: Vec::new(),
        pixel_aspect_ratio: None,
        param_fingerprint: b"pending".to_vec(),
        audio_codec,
        audio_sample_rate,
        audio_channels,
        audio_sample_entry,
    }
}

fn extract_stream_codec_info(
    streams: &[retina::client::Stream],
    video_idx: usize,
    audio_idx: Option<usize>,
) -> Option<StreamCodecInfo> {
    let v_stream = streams.get(video_idx)?;
    let v_params = match v_stream.parameters()? {
        ParametersRef::Video(vp) => vp,
        _ => return None,
    };
    let a_tuple = audio_idx.and_then(|ai| {
        let ast = streams.get(ai)?;
        match ast.parameters()? {
            ParametersRef::Audio(ap) => Some((ast.encoding_name(), ap)),
            _ => None,
        }
    });
    Some(StreamCodecInfo::from_retina(v_params, a_tuple))
}

#[async_trait]
impl CameraIngestSource for RetinaIngestSource {
    async fn connect(&mut self) -> Result<StreamCodecInfo, AppError> {
        let tcp = Transport::Tcp(TcpTransportOptions::default());
        let udp = Transport::Udp(UdpTransportOptions::default());
        match self.transport_pref.as_str() {
            "udp" => self.connect_with_transport(udp, "UDP").await,
            "tcp" => self.connect_with_transport(tcp, "TCP").await,
            _ => {
                if self.prefer_udp_learned {
                    if let Ok(info) = self.connect_with_transport(udp.clone(), "UDP").await {
                        return Ok(info);
                    }
                    self.prefer_udp_learned = false;
                }
                match self.connect_once(tcp.clone(), true, "TCP").await {
                    Ok((info, _)) => Ok(info),
                    Err((tcp_err, tcp_audio_setup)) => {
                        let brief = crate::utils::crypto_helper::redact_url_credentials(
                            &tcp_err.to_string(),
                        );
                        let first_line = brief.lines().next().unwrap_or("TCP handshake failed");
                        if should_retry_video_only(tcp_audio_setup, &tcp_err) {
                            tracing::warn!(
                                "RTSP TCP (video+audio) thất bại tại PLAY ({first_line}); thử lại TCP video-only (giữ slot RTSP)"
                            );
                            let is_loopback = self
                                .rtsp_url
                                .host_str()
                                .is_some_and(|h| h == "127.0.0.1" || h == "localhost");
                            if !is_loopback {
                                tokio::time::sleep(Duration::from_millis(300)).await;
                            }
                            if let Ok((info, _)) = self.connect_once(tcp, false, "TCP").await {
                                tracing::warn!(
                                    "RTSP TCP fallback video-only SETUP thành công (tạm mất audio, sẽ thử khôi phục định kỳ)"
                                );
                                return Ok(info);
                            }
                            tracing::warn!(
                                "RTSP TCP fallback video-only cũng thất bại, chuyển sang fallback UDP"
                            );
                            let res = self.connect_with_transport(udp, "UDP").await;
                            if res.is_ok() {
                                self.prefer_udp_learned = true;
                            }
                            return res;
                        }
                        tracing::warn!(
                            "RTSP TCP Interleaved thất bại ({first_line}), chuyển sang fallback UDP (video+audio)"
                        );
                        let res = self.connect_with_transport(udp, "UDP").await;
                        if res.is_ok() {
                            self.prefer_udp_learned = true;
                        }
                        res
                    }
                }
            }
        }
    }

    async fn next_packet(&mut self) -> Result<Option<Arc<MediaPacket>>, AppError> {
        loop {
            let Some(ref mut demuxed) = self.demuxed else {
                return Ok(None);
            };
            let next_item = tokio::time::timeout(STALE_STREAM_TIMEOUT, demuxed.next())
                .await
                .map_err(|_| {
                    AppError::BadGateway(
                        "Quá 15 giây không có gói RTP mới (Stale Stream Watchdog)".into(),
                    )
                })?;
            let Some(item_res) = next_item else {
                return Ok(None);
            };
            let item =
                item_res.map_err(|e| AppError::BadGateway(format!("Lỗi đọc gói RTP/RTSP: {e}")))?;
            let now_ms = unix_now_ms();

            match item {
                CodecItem::VideoFrame(vf) => {
                    let codec_info = if vf.has_new_parameters() || self.last_codec_info.is_none() {
                        if let Some(vi) = self.video_stream_idx {
                            let updated = extract_stream_codec_info(
                                demuxed.streams(),
                                vi,
                                self.audio_stream_idx,
                            )
                            .map(Arc::new);
                            if updated.is_some() {
                                self.last_codec_info = updated.clone();
                            }
                            updated
                        } else {
                            None
                        }
                    } else {
                        self.last_codec_info.clone()
                    };

                    let is_key = vf.is_random_access_point();
                    let ts = vf.timestamp().timestamp();
                    let rtp_loss = vf.loss();
                    let payload = Bytes::from(vf.into_data());
                    return Ok(Some(Arc::new(MediaPacket {
                        track: PacketTrack::Video,
                        data: payload,
                        pts_90k: ts,
                        dts_90k: ts,
                        duration_90k: 0,
                        wall_clock_ms: now_ms,
                        is_keyframe: is_key,
                        codec_info,
                        session_epoch: self.session_epoch,
                        rtp_loss,
                    })));
                }
                CodecItem::AudioFrame(af) => {
                    let clock_rate = i128::from(af.timestamp().clock_rate().get().max(1));
                    let pts_90k =
                        ((i128::from(af.timestamp().timestamp()) * 90_000) / clock_rate) as i64;
                    let frame_len = af.frame_length().get();
                    let rtp_loss = af.loss();
                    let payload = Bytes::copy_from_slice(af.data());
                    return Ok(Some(Arc::new(MediaPacket {
                        track: PacketTrack::Audio,
                        data: payload,
                        pts_90k,
                        dts_90k: pts_90k,
                        duration_90k: frame_len,
                        wall_clock_ms: now_ms,
                        is_keyframe: true,
                        codec_info: self.last_codec_info.clone(),
                        session_epoch: self.session_epoch,
                        rtp_loss,
                    })));
                }
                _ => continue,
            }
        }
    }

    async fn send_backchannel_audio(&self, _pcm_or_g711: Bytes) -> Result<(), AppError> {
        Err(AppError::BadRequest(
            "Phiên thu nhận RTSP chính chỉ đọc; đàm thoại 2 chiều được xử lý riêng qua kênh backchannel (/api/v1/streams/{id}/backchannel)".into(),
        ))
    }

    async fn disconnect(&mut self) {
        self.demuxed.take();
        let _ = tokio::time::timeout(
            Duration::from_millis(800),
            self.session_group.await_teardown(),
        )
        .await;
    }

    fn engine_name(&self) -> &str {
        "retina"
    }
}

pub fn reconnect_backoff_duration(attempt: u32, camera_id: i64) -> Duration {
    const SCHEDULE_SECS: [u64; 6] = [1, 2, 4, 8, 15, 30];
    let idx = (attempt as usize).min(SCHEDULE_SECS.len() - 1);
    let base_ms = SCHEDULE_SECS[idx] * 1_000;
    let jitter_ms = ((camera_id.unsigned_abs() * 137 + u64::from(attempt) * 97) % 450) + 50;
    Duration::from_millis(base_ms + jitter_ms)
}
