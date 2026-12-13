use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::crypto::ring::default_provider;
use tokio_rustls::rustls::pki_types::ServerName;

use crate::utils::time_formatter::unix_now_ms;

#[derive(Debug, Clone)]
pub struct MqttConnectParams {
    pub client_id: String,
    pub keepalive_secs: u16,
    pub clean_session: bool,
    pub username: Option<String>,
    pub password: Option<String>,
    pub will_topic: Option<String>,
    pub will_payload: Option<Vec<u8>>,
    pub will_retain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MqttPacket {
    ConnAck {
        session_present: bool,
        return_code: u8,
    },
    Publish {
        topic: String,
        payload: Vec<u8>,
        qos: u8,
        retain: bool,
        packet_id: Option<u16>,
    },
    PubAck {
        packet_id: u16,
    },
    SubAck {
        packet_id: u16,
        return_codes: Vec<u8>,
    },
    PingResp,
    Disconnect,
    Other {
        packet_type: u8,
    },
}

pub enum MqttStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl MqttStream {
    pub async fn write_all(&mut self, buf: &[u8]) -> Result<(), String> {
        match self {
            Self::Plain(s) => s
                .write_all(buf)
                .await
                .map_err(|e| format!("MQTT write: {e}")),
            Self::Tls(s) => s
                .write_all(buf)
                .await
                .map_err(|e| format!("MQTT TLS write: {e}")),
        }
    }

    pub async fn read_packet(&mut self) -> Result<MqttPacket, String> {
        match self {
            Self::Plain(s) => read_mqtt_packet(s).await,
            Self::Tls(s) => read_mqtt_packet(s).await,
        }
    }
}

pub async fn connect_mqtt_transport(
    host: &str,
    port: u16,
    use_tls: bool,
    timeout_ms: u64,
) -> Result<MqttStream, String> {
    let addr = format!("{host}:{port}");
    let tcp = tokio::time::timeout(
        Duration::from_millis(timeout_ms.max(500)),
        TcpStream::connect(&addr),
    )
    .await
    .map_err(|_| format!("Hết thời gian kết nối MQTT {addr} ({timeout_ms}ms)"))?
    .map_err(|e| format!("Không thể kết nối MQTT {addr}: {e}"))?;
    let _ = tcp.set_nodelay(true);

    if !use_tls {
        return Ok(MqttStream::Plain(tcp));
    }

    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    let loaded = rustls_native_certs::load_native_certs();
    for cert in loaded.certs {
        let _ = roots.add(cert);
    }
    let tls_cfg = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("Lỗi cấu hình TLS version cho MQTT: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(tls_cfg));
    let server_name = ServerName::try_from(host.to_string())
        .map_err(|e| format!("Tên máy chủ MQTT TLS không hợp lệ '{host}': {e}"))?;
    let tls_stream = tokio::time::timeout(
        Duration::from_millis(timeout_ms.max(500)),
        connector.connect(server_name, tcp),
    )
    .await
    .map_err(|_| format!("Hết thời gian bắt tay MQTT TLS {addr}"))?
    .map_err(|e| format!("Lỗi bắt tay MQTT TLS {addr}: {e}"))?;

    Ok(MqttStream::Tls(Box::new(tls_stream)))
}

pub async fn probe_mqtt_connack(
    host: &str,
    port: u16,
    use_tls: bool,
    username: Option<&str>,
    password: Option<&str>,
    timeout_ms: u64,
) -> Result<u64, String> {
    let started = unix_now_ms();
    let mut stream = connect_mqtt_transport(host, port, use_tls, timeout_ms).await?;
    let connect_pkt = encode_connect_packet(&MqttConnectParams {
        client_id: format!("swatch-probe-{}", started % 100_000),
        keepalive_secs: 30,
        clean_session: true,
        username: username.map(str::to_string).filter(|s| !s.is_empty()),
        password: password.map(str::to_string).filter(|s| !s.is_empty()),
        will_topic: None,
        will_payload: None,
        will_retain: false,
    })?;
    stream.write_all(&connect_pkt).await?;

    let pkt = tokio::time::timeout(
        Duration::from_millis(timeout_ms.max(500)),
        stream.read_packet(),
    )
    .await
    .map_err(|_| "Timeout chờ MQTT CONNACK".to_string())??;

    match pkt {
        MqttPacket::ConnAck { return_code: 0, .. } => {
            let _ = stream.write_all(&encode_disconnect_packet()).await;
            Ok((unix_now_ms() - started).max(0) as u64)
        }
        MqttPacket::ConnAck { return_code, .. } => Err(format!(
            "MQTT broker từ chối kết nối (CONNACK code {return_code})"
        )),
        other => Err(format!("Phản hồi MQTT không phải CONNACK: {other:?}")),
    }
}

pub fn encode_remaining_length(mut len: usize, out: &mut Vec<u8>) {
    loop {
        let mut encoded_byte = (len % 128) as u8;
        len /= 128;
        if len > 0 {
            encoded_byte |= 0x80;
        }
        out.push(encoded_byte);
        if len == 0 {
            break;
        }
    }
}

fn push_utf8_field(out: &mut Vec<u8>, value: &str) -> Result<(), String> {
    let bytes = value.as_bytes();
    if bytes.len() > u16::MAX as usize {
        return Err("Chuỗi MQTT vượt quá 65535 byte".to_string());
    }
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn push_bytes_field(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > u16::MAX as usize {
        return Err("Payload MQTT vượt quá 65535 byte".to_string());
    }
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

pub fn encode_connect_packet(params: &MqttConnectParams) -> Result<Vec<u8>, String> {
    let mut body = Vec::with_capacity(64);
    push_utf8_field(&mut body, "MQTT")?;
    body.push(4); // Protocol level 4 = MQTT 3.1.1

    let mut flags = 0u8;
    if params.clean_session {
        flags |= 0x02;
    }
    if params.will_topic.is_some() {
        flags |= 0x04;
        if params.will_retain {
            flags |= 0x20;
        }
    }
    if params.username.is_some() {
        flags |= 0x80;
    }
    if params.password.is_some() {
        flags |= 0x40;
    }
    body.push(flags);
    body.extend_from_slice(&params.keepalive_secs.to_be_bytes());

    push_utf8_field(&mut body, &params.client_id)?;
    if let Some(ref wt) = params.will_topic {
        push_utf8_field(&mut body, wt)?;
        let wp = params.will_payload.as_deref().unwrap_or_default();
        push_bytes_field(&mut body, wp)?;
    }
    if let Some(ref u) = params.username {
        push_utf8_field(&mut body, u)?;
    }
    if let Some(ref p) = params.password {
        push_utf8_field(&mut body, p)?;
    }

    let mut pkt = Vec::with_capacity(body.len() + 5);
    pkt.push(0x10); // CONNECT
    encode_remaining_length(body.len(), &mut pkt);
    pkt.extend_from_slice(&body);
    Ok(pkt)
}

pub fn encode_publish_packet(
    topic: &str,
    payload: &[u8],
    retain: bool,
    qos: u8,
    packet_id: Option<u16>,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::with_capacity(topic.len() + payload.len() + 4);
    push_utf8_field(&mut body, topic)?;
    if qos > 0 {
        let pid = packet_id.unwrap_or(1);
        body.extend_from_slice(&pid.to_be_bytes());
    }
    body.extend_from_slice(payload);

    let mut header = 0x30u8;
    if retain {
        header |= 0x01;
    }
    header |= (qos & 0x03) << 1;

    let mut pkt = Vec::with_capacity(body.len() + 5);
    pkt.push(header);
    encode_remaining_length(body.len(), &mut pkt);
    pkt.extend_from_slice(&body);
    Ok(pkt)
}

pub fn encode_subscribe_packet(packet_id: u16, topics: &[(&str, u8)]) -> Result<Vec<u8>, String> {
    let mut body = Vec::with_capacity(64);
    body.extend_from_slice(&packet_id.to_be_bytes());
    for (topic, qos) in topics {
        push_utf8_field(&mut body, topic)?;
        body.push(*qos & 0x03);
    }

    let mut pkt = Vec::with_capacity(body.len() + 5);
    pkt.push(0x82); // SUBSCRIBE QoS 1 flag required by MQTT 3.1.1
    encode_remaining_length(body.len(), &mut pkt);
    pkt.extend_from_slice(&body);
    Ok(pkt)
}

pub fn encode_puback_packet(packet_id: u16) -> Vec<u8> {
    let pid = packet_id.to_be_bytes();
    vec![0x40, 0x02, pid[0], pid[1]]
}

pub fn encode_pingreq_packet() -> Vec<u8> {
    vec![0xC0, 0x00]
}

pub fn encode_disconnect_packet() -> Vec<u8> {
    vec![0xE0, 0x00]
}

async fn read_remaining_length<R: AsyncRead + Unpin>(reader: &mut R) -> Result<usize, String> {
    let mut multiplier = 1usize;
    let mut value = 0usize;
    for _ in 0..4 {
        let mut buf = [0u8; 1];
        reader
            .read_exact(&mut buf)
            .await
            .map_err(|e| format!("MQTT EOF/read len: {e}"))?;
        let encoded = buf[0];
        value += usize::from(encoded & 0x7F) * multiplier;
        if (encoded & 0x80) == 0 {
            return Ok(value);
        }
        multiplier *= 128;
    }
    Err("Malformed MQTT remaining length".to_string())
}

pub async fn read_mqtt_packet<R: AsyncRead + Unpin>(reader: &mut R) -> Result<MqttPacket, String> {
    let mut first = [0u8; 1];
    reader
        .read_exact(&mut first)
        .await
        .map_err(|e| format!("MQTT read header: {e}"))?;
    let packet_type = first[0] >> 4;
    let flags = first[0] & 0x0F;
    let rem_len = read_remaining_length(reader).await?;
    if rem_len > 16 * 1024 * 1024 {
        return Err(format!("MQTT packet quá lớn: {rem_len} bytes"));
    }
    let mut payload = vec![0u8; rem_len];
    if rem_len > 0 {
        reader
            .read_exact(&mut payload)
            .await
            .map_err(|e| format!("MQTT read payload: {e}"))?;
    }
    decode_mqtt_packet_body(packet_type, flags, &payload)
}

pub fn decode_mqtt_packet_body(
    packet_type: u8,
    flags: u8,
    body: &[u8],
) -> Result<MqttPacket, String> {
    match packet_type {
        2 => {
            if body.len() < 2 {
                return Err("CONNACK quá ngắn".to_string());
            }
            Ok(MqttPacket::ConnAck {
                session_present: (body[0] & 0x01) != 0,
                return_code: body[1],
            })
        }
        3 => {
            if body.len() < 2 {
                return Err("PUBLISH quá ngắn".to_string());
            }
            let topic_len = usize::from(u16::from_be_bytes([body[0], body[1]]));
            if body.len() < 2 + topic_len {
                return Err("PUBLISH topic truncated".to_string());
            }
            let topic = String::from_utf8_lossy(&body[2..2 + topic_len]).to_string();
            let qos = (flags >> 1) & 0x03;
            let retain = (flags & 0x01) != 0;
            let mut offset = 2 + topic_len;
            let packet_id = if qos > 0 {
                if body.len() < offset + 2 {
                    return Err("PUBLISH packet_id truncated".to_string());
                }
                let pid = u16::from_be_bytes([body[offset], body[offset + 1]]);
                offset += 2;
                Some(pid)
            } else {
                None
            };
            Ok(MqttPacket::Publish {
                topic,
                payload: body[offset..].to_vec(),
                qos,
                retain,
                packet_id,
            })
        }
        4 => {
            if body.len() < 2 {
                return Err("PUBACK quá ngắn".to_string());
            }
            Ok(MqttPacket::PubAck {
                packet_id: u16::from_be_bytes([body[0], body[1]]),
            })
        }
        9 => {
            if body.len() < 2 {
                return Err("SUBACK quá ngắn".to_string());
            }
            Ok(MqttPacket::SubAck {
                packet_id: u16::from_be_bytes([body[0], body[1]]),
                return_codes: body[2..].to_vec(),
            })
        }
        13 => Ok(MqttPacket::PingResp),
        14 => Ok(MqttPacket::Disconnect),
        other => Ok(MqttPacket::Other { packet_type: other }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn encode_and_decode_mqtt_publish_roundtrip() {
        let pkt = encode_publish_packet("swatch/system/alert_mode", b"away", true, 1, Some(42))
            .expect("encode publish");
        let packet_type = pkt[0] >> 4;
        let flags = pkt[0] & 0x0F;
        // remaining length fits in 1 byte here
        let rem_len = usize::from(pkt[1]);
        assert_eq!(rem_len, pkt.len() - 2);
        let decoded = decode_mqtt_packet_body(packet_type, flags, &pkt[2..]).expect("decode");
        assert_eq!(
            decoded,
            MqttPacket::Publish {
                topic: "swatch/system/alert_mode".to_string(),
                payload: b"away".to_vec(),
                qos: 1,
                retain: true,
                packet_id: Some(42),
            }
        );
    }

    #[tokio::test]
    async fn read_mqtt_packet_handles_multibyte_remaining_length() {
        let big_payload = vec![b'x'; 260];
        let pkt = encode_publish_packet("swatch/cam/1/snapshot", &big_payload, false, 0, None)
            .expect("encode");
        let (mut client, mut server) = tokio::io::duplex(2048);
        tokio::spawn(async move {
            let _ = server.write_all(&pkt).await;
        });
        let decoded = read_mqtt_packet(&mut client)
            .await
            .expect("read big publish");
        match decoded {
            MqttPacket::Publish { topic, payload, .. } => {
                assert_eq!(topic, "swatch/cam/1/snapshot");
                assert_eq!(payload.len(), 260);
            }
            other => panic!("unexpected packet: {other:?}"),
        }
    }
}
