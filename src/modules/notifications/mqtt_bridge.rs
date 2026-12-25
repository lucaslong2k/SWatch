use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use url::Url;

use crate::app_state::AppState;
use crate::events::system_event::SystemEvent;
use crate::middlewares::auth_guard::{AuthUser, SubjectType};
use crate::modules::plugins::plugin_store::{
    list_enabled_plugins_decrypted, update_plugin_runtime_status,
};
use crate::modules::storage::storage_pool::check_volume_health;
use crate::modules::streaming::snapshot_service::fetch_validated_camera_snapshot;
use crate::utils::api_response::AppError;
use crate::utils::mqtt_codec::{
    MqttConnectParams, MqttPacket, MqttStream, connect_mqtt_transport, encode_connect_packet,
    encode_disconnect_packet, encode_pingreq_packet, encode_puback_packet, encode_publish_packet,
    encode_subscribe_packet,
};
use crate::utils::time_formatter::unix_now_ms;

use super::alert_mode_service::{set_alert_mode, snooze_alerts};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttRuntimeStatus {
    pub enabled: bool,
    pub connected: bool,
    pub broker_host: String,
    pub topic_prefix: String,
    pub ha_discovery_prefix: String,
    pub ha_discovery_published: bool,
    pub last_error: Option<String>,
    pub updated_at_ms: i64,
}

impl Default for MqttRuntimeStatus {
    fn default() -> Self {
        Self {
            enabled: false,
            connected: false,
            broker_host: String::new(),
            topic_prefix: "swatch".to_string(),
            ha_discovery_prefix: "homeassistant".to_string(),
            ha_discovery_published: false,
            last_error: None,
            updated_at_ms: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MqttBridgeSettings {
    pub plugin_id: i64,
    pub plugin_name: String,
    pub broker_host: String,
    pub broker_port: u16,
    pub use_tls: bool,
    pub username: Option<String>,
    pub password: Option<String>,
    pub topic_prefix: String,
    pub ha_discovery_prefix: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone)]
pub struct MqttCameraRef {
    pub id: i64,
    pub name: String,
    pub brand: String,
    pub model: String,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct HaDiscoveryMessage {
    pub topic: String,
    pub payload_json: String,
}

pub fn parse_mqtt_settings(
    plugin_id: i64,
    plugin_name: &str,
    endpoint_url: &str,
    cfg: &Value,
    timeout_ms: i64,
) -> Result<MqttBridgeSettings, String> {
    let mut broker_host = cfg
        .get("broker_host")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_default();
    let mut use_tls = cfg.get("tls").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut broker_port = cfg
        .get("broker_port")
        .and_then(|v| v.as_u64())
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(if use_tls { 8883 } else { 1883 });

    if !endpoint_url.trim().is_empty()
        && let Ok(parsed) = Url::parse(endpoint_url.trim())
    {
        if broker_host.is_empty()
            && let Some(h) = parsed.host_str()
        {
            broker_host = h.to_string();
        }
        if cfg.get("broker_port").is_none()
            && let Some(p) = parsed.port()
        {
            broker_port = p;
        }
        if cfg.get("tls").is_none() && parsed.scheme() == "mqtts" {
            use_tls = true;
            if broker_port == 1883 {
                broker_port = 8883;
            }
        }
    }

    if broker_host.is_empty() {
        return Err("Thiếu broker_host MQTT".to_string());
    }

    let topic_prefix = cfg
        .get("topic_prefix")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or("swatch")
        .to_string();

    let ha_discovery_prefix = cfg
        .get("ha_discovery_prefix")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or("homeassistant")
        .to_string();

    let username = cfg
        .get("username")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let password = cfg
        .get("password")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Ok(MqttBridgeSettings {
        plugin_id,
        plugin_name: plugin_name.to_string(),
        broker_host,
        broker_port,
        use_tls,
        username,
        password,
        topic_prefix,
        ha_discovery_prefix,
        timeout_ms: timeout_ms.clamp(500, 10_000) as u64,
    })
}

pub fn build_ha_discovery_configs(
    node_id: &str,
    topic_prefix: &str,
    ha_prefix: &str,
    cameras: &[MqttCameraRef],
) -> Vec<HaDiscoveryMessage> {
    let mut msgs = Vec::new();
    let short_node: String = node_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(12)
        .collect();
    let nvr_id = format!(
        "swatch_{}",
        if short_node.is_empty() {
            "nvr"
        } else {
            &short_node
        }
    );
    let avail_topic = format!("{topic_prefix}/system/availability");
    let sys_device = json!({
        "identifiers": [nvr_id],
        "name": "SWatch NVR Core",
        "manufacturer": "SWatch",
        "model": "Pure Rust NVR v1.1.0",
    });

    msgs.push(HaDiscoveryMessage {
        topic: format!("{ha_prefix}/select/{nvr_id}/alert_mode/config"),
        payload_json: json!({
            "name": "SWatch Alert Mode",
            "unique_id": format!("{nvr_id}_alert_mode"),
            "state_topic": format!("{topic_prefix}/system/alert_mode"),
            "command_topic": format!("{topic_prefix}/system/alert_mode/set"),
            "options": ["home", "away", "night"],
            "availability_topic": avail_topic,
            "device": sys_device,
        })
        .to_string(),
    });

    msgs.push(HaDiscoveryMessage {
        topic: format!("{ha_prefix}/button/{nvr_id}/snooze/config"),
        payload_json: json!({
            "name": "SWatch Snooze 30m",
            "unique_id": format!("{nvr_id}_snooze"),
            "command_topic": format!("{topic_prefix}/system/snooze/set"),
            "payload_press": "30",
            "availability_topic": avail_topic,
            "device": sys_device,
        })
        .to_string(),
    });
    msgs.push(HaDiscoveryMessage {
        topic: format!("{ha_prefix}/button/{nvr_id}/snooze_60m/config"),
        payload_json: json!({
            "name": "SWatch Snooze 60m",
            "unique_id": format!("{nvr_id}_snooze_60m"),
            "command_topic": format!("{topic_prefix}/alerts/snooze_60m"),
            "payload_press": "60",
            "availability_topic": avail_topic,
            "device": sys_device,
        })
        .to_string(),
    });
    msgs.push(HaDiscoveryMessage {
        topic: format!("{ha_prefix}/button/{nvr_id}/unsnooze/config"),
        payload_json: json!({
            "name": "SWatch Unsnooze Alerts",
            "unique_id": format!("{nvr_id}_unsnooze"),
            "command_topic": format!("{topic_prefix}/alerts/unsnooze"),
            "payload_press": "0",
            "availability_topic": avail_topic,
            "device": sys_device,
        })
        .to_string(),
    });

    let power_topic = format!("{topic_prefix}/host/power");
    let thermal_topic = format!("{topic_prefix}/host/thermal");
    let storage_topic = format!("{topic_prefix}/host/storage");

    msgs.push(HaDiscoveryMessage {
        topic: format!("{ha_prefix}/binary_sensor/{nvr_id}/ac_power/config"),
        payload_json: json!({
            "name": "SWatch Host AC Power",
            "unique_id": format!("{nvr_id}_ac_power"),
            "device_class": "plug",
            "state_topic": power_topic,
            "value_template": "{{ 'ON' if value_json.ac_online else 'OFF' }}",
            "payload_on": "ON",
            "payload_off": "OFF",
            "availability_topic": avail_topic,
            "device": sys_device,
        })
        .to_string(),
    });
    msgs.push(HaDiscoveryMessage {
        topic: format!("{ha_prefix}/sensor/{nvr_id}/battery_pct/config"),
        payload_json: json!({
            "name": "SWatch Host Battery",
            "unique_id": format!("{nvr_id}_battery_pct"),
            "device_class": "battery",
            "unit_of_measurement": "%",
            "state_topic": power_topic,
            "value_template": "{{ value_json.battery_percent }}",
            "availability_topic": avail_topic,
            "device": sys_device,
        })
        .to_string(),
    });
    msgs.push(HaDiscoveryMessage {
        topic: format!("{ha_prefix}/binary_sensor/{nvr_id}/eco_mode/config"),
        payload_json: json!({
            "name": "SWatch Eco Power-Save Mode",
            "unique_id": format!("{nvr_id}_eco_mode"),
            "state_topic": power_topic,
            "value_template": "{{ 'ON' if value_json.eco_mode else 'OFF' }}",
            "payload_on": "ON",
            "payload_off": "OFF",
            "availability_topic": avail_topic,
            "device": sys_device,
        })
        .to_string(),
    });
    msgs.push(HaDiscoveryMessage {
        topic: format!("{ha_prefix}/sensor/{nvr_id}/cpu_temp/config"),
        payload_json: json!({
            "name": "SWatch Host CPU Temp",
            "unique_id": format!("{nvr_id}_cpu_temp"),
            "device_class": "temperature",
            "unit_of_measurement": "°C",
            "state_topic": thermal_topic,
            "value_template": "{{ value_json.temp_c }}",
            "availability_topic": avail_topic,
            "device": sys_device,
        })
        .to_string(),
    });
    msgs.push(HaDiscoveryMessage {
        topic: format!("{ha_prefix}/sensor/{nvr_id}/storage_free_pct/config"),
        payload_json: json!({
            "name": "SWatch Storage Free",
            "unique_id": format!("{nvr_id}_storage_free_pct"),
            "unit_of_measurement": "%",
            "state_topic": storage_topic,
            "value_template": "{{ value_json.free_pct }}",
            "availability_topic": avail_topic,
            "device": sys_device,
        })
        .to_string(),
    });

    for cam in cameras {
        let cam_uid = format!("{nvr_id}_cam_{}", cam.id);
        let cam_device = json!({
            "identifiers": [cam_uid],
            "name": cam.name,
            "manufacturer": if cam.brand.is_empty() { "ONVIF" } else { &cam.brand },
            "model": if cam.model.is_empty() { "IP Camera" } else { &cam.model },
            "via_device": nvr_id,
        });
        let cam_avail = format!("{topic_prefix}/cameras/{}/availability", cam.id);

        msgs.push(HaDiscoveryMessage {
            topic: format!("{ha_prefix}/binary_sensor/{cam_uid}/motion/config"),
            payload_json: json!({
                "name": format!("{} Motion", cam.name),
                "unique_id": format!("{cam_uid}_motion"),
                "device_class": "motion",
                "state_topic": format!("{topic_prefix}/cameras/{}/motion", cam.id),
                "payload_on": "ON",
                "payload_off": "OFF",
                "off_delay": 30,
                "availability_topic": cam_avail,
                "device": cam_device,
            })
            .to_string(),
        });

        msgs.push(HaDiscoveryMessage {
            topic: format!("{ha_prefix}/binary_sensor/{cam_uid}/person/config"),
            payload_json: json!({
                "name": format!("{} Person AI", cam.name),
                "unique_id": format!("{cam_uid}_person"),
                "device_class": "occupancy",
                "state_topic": format!("{topic_prefix}/cameras/{}/person", cam.id),
                "payload_on": "ON",
                "payload_off": "OFF",
                "off_delay": 30,
                "availability_topic": cam_avail,
                "device": cam_device,
            })
            .to_string(),
        });

        msgs.push(HaDiscoveryMessage {
            topic: format!("{ha_prefix}/binary_sensor/{cam_uid}/connectivity/config"),
            payload_json: json!({
                "name": format!("{} Online", cam.name),
                "unique_id": format!("{cam_uid}_online"),
                "device_class": "connectivity",
                "state_topic": cam_avail,
                "payload_on": "online",
                "payload_off": "offline",
                "device": cam_device,
            })
            .to_string(),
        });

        msgs.push(HaDiscoveryMessage {
            topic: format!("{ha_prefix}/camera/{cam_uid}/snapshot/config"),
            payload_json: json!({
                "name": format!("{} Snapshot", cam.name),
                "unique_id": format!("{cam_uid}_snapshot"),
                "topic": format!("{topic_prefix}/cameras/{}/snapshot", cam.id),
                "availability_topic": cam_avail,
                "device": cam_device,
            })
            .to_string(),
        });
    }

    msgs
}

fn mqtt_system_actor() -> AuthUser {
    AuthUser {
        subject_type: SubjectType::ApiKey,
        subject_id: 0,
        user_id: 0,
        username: "mqtt_bridge".to_string(),
        role: "admin".to_string(),
        client_ip: "127.0.0.1".to_string(),
    }
}

pub async fn handle_inbound_mqtt_command(
    state: &AppState,
    topic_prefix: &str,
    topic: &str,
    payload: &str,
) -> Result<Option<(String, String)>, AppError> {
    let trimmed_payload = payload.trim();
    let mode_set_topic = format!("{topic_prefix}/system/alert_mode/set");
    let snooze_set_topic = format!("{topic_prefix}/system/snooze/set");
    let snooze_30m_topic = format!("{topic_prefix}/alerts/snooze_30m");
    let snooze_60m_topic = format!("{topic_prefix}/alerts/snooze_60m");
    let unsnooze_topic = format!("{topic_prefix}/alerts/unsnooze");
    let actor = mqtt_system_actor();

    if topic == mode_set_topic {
        let dto = set_alert_mode(state, &actor, trimmed_payload).await?;
        return Ok(Some((
            format!("{topic_prefix}/system/alert_mode"),
            dto.alert_mode,
        )));
    }
    if topic == snooze_set_topic {
        let mins = trimmed_payload
            .parse::<i64>()
            .unwrap_or(
                if trimmed_payload.eq_ignore_ascii_case("OFF") || trimmed_payload == "0" {
                    0
                } else {
                    30
                },
            )
            .clamp(0, 1440);
        let dto = snooze_alerts(state, &actor, mins).await?;
        return Ok(Some((
            format!("{topic_prefix}/system/snooze"),
            if dto.is_snoozed { "ON" } else { "OFF" }.to_string(),
        )));
    }
    if topic == snooze_30m_topic {
        let dto = snooze_alerts(state, &actor, 30).await?;
        return Ok(Some((
            format!("{topic_prefix}/system/snooze"),
            if dto.is_snoozed { "ON" } else { "OFF" }.to_string(),
        )));
    }
    if topic == snooze_60m_topic {
        let dto = snooze_alerts(state, &actor, 60).await?;
        return Ok(Some((
            format!("{topic_prefix}/system/snooze"),
            if dto.is_snoozed { "ON" } else { "OFF" }.to_string(),
        )));
    }
    if topic == unsnooze_topic {
        let dto = snooze_alerts(state, &actor, 0).await?;
        return Ok(Some((
            format!("{topic_prefix}/system/snooze"),
            if dto.is_snoozed { "ON" } else { "OFF" }.to_string(),
        )));
    }
    Ok(None)
}

fn load_enabled_mqtt_config(state: &AppState) -> Result<Option<MqttBridgeSettings>, AppError> {
    let plugins = list_enabled_plugins_decrypted(state, &["mqtt"])?;
    let Some(row) = plugins.into_iter().next() else {
        return Ok(None);
    };
    let parsed = parse_mqtt_settings(
        row.id,
        &row.name,
        &row.endpoint_url,
        &row.config,
        row.timeout_ms,
    )
    .map_err(AppError::BadRequest)?;
    Ok(Some(parsed))
}

fn load_mqtt_cameras(state: &AppState) -> Result<Vec<MqttCameraRef>, AppError> {
    state.pool.read(|conn| {
        let mut stmt =
            conn.prepare("SELECT id, name, brand, model, status FROM cameras ORDER BY id ASC")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(MqttCameraRef {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    brand: r.get(2)?,
                    model: r.get(3)?,
                    status: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

async fn update_mqtt_status(state: &AppState, status: MqttRuntimeStatus) {
    if let Ok(mut guard) = state.mqtt_runtime_status.write() {
        *guard = status;
    }
}

pub fn spawn_mqtt_bridge_loop(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut backoff_secs = 2u64;
        loop {
            let Ok(Some(cfg)) = load_enabled_mqtt_config(&state) else {
                update_mqtt_status(&state, MqttRuntimeStatus::default()).await;
                tokio::time::sleep(Duration::from_secs(8)).await;
                continue;
            };

            match run_mqtt_session(&state, &cfg).await {
                Ok(()) => {
                    backoff_secs = 2;
                }
                Err(err) => {
                    let safe_err = crate::utils::crypto_helper::redact_url_credentials(&err);
                    tracing::warn!("MQTT bridge lỗi ({}): {}", cfg.broker_host, safe_err);
                    update_plugin_runtime_status(&state, cfg.plugin_id, "error", Some(&safe_err))
                        .await;
                    update_mqtt_status(
                        &state,
                        MqttRuntimeStatus {
                            enabled: true,
                            connected: false,
                            broker_host: cfg.broker_host.clone(),
                            topic_prefix: cfg.topic_prefix.clone(),
                            ha_discovery_prefix: cfg.ha_discovery_prefix.clone(),
                            ha_discovery_published: false,
                            last_error: Some(safe_err),
                            updated_at_ms: unix_now_ms(),
                        },
                    )
                    .await;
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(30);
                }
            }
        }
    })
}

async fn run_mqtt_session(state: &AppState, cfg: &MqttBridgeSettings) -> Result<(), String> {
    let mut stream = connect_mqtt_transport(
        &cfg.broker_host,
        cfg.broker_port,
        cfg.use_tls,
        cfg.timeout_ms,
    )
    .await?;

    let avail_topic = format!("{}/system/availability", cfg.topic_prefix);
    let connect_pkt = encode_connect_packet(&MqttConnectParams {
        client_id: format!(
            "swatch-nvr-{}",
            state.db_uuid.chars().take(8).collect::<String>()
        ),
        keepalive_secs: 30,
        clean_session: true,
        username: cfg.username.clone(),
        password: cfg.password.clone(),
        will_topic: Some(avail_topic.clone()),
        will_payload: Some(b"offline".to_vec()),
        will_retain: true,
    })?;
    stream.write_all(&connect_pkt).await?;

    match tokio::time::timeout(Duration::from_millis(cfg.timeout_ms), stream.read_packet())
        .await
        .map_err(|_| "MQTT CONNACK timeout".to_string())??
    {
        MqttPacket::ConnAck { return_code: 0, .. } => {}
        MqttPacket::ConnAck { return_code, .. } => {
            return Err(format!("MQTT CONNACK rejected code {return_code}"));
        }
        other => return Err(format!("MQTT expected CONNACK, got {other:?}")),
    }

    stream
        .write_all(&encode_publish_packet(
            &avail_topic,
            b"online",
            true,
            0,
            None,
        )?)
        .await?;

    let cameras = load_mqtt_cameras(state).unwrap_or_default();
    let discoveries = build_ha_discovery_configs(
        &state.db_uuid,
        &cfg.topic_prefix,
        &cfg.ha_discovery_prefix,
        &cameras,
    );
    for msg in discoveries {
        stream
            .write_all(&encode_publish_packet(
                &msg.topic,
                msg.payload_json.as_bytes(),
                true,
                0,
                None,
            )?)
            .await?;
    }

    if let Ok(mode_dto) = super::alert_mode_service::read_alert_mode_state(state) {
        let mode_topic = format!("{}/system/alert_mode", cfg.topic_prefix);
        stream
            .write_all(&encode_publish_packet(
                &mode_topic,
                mode_dto.alert_mode.as_bytes(),
                true,
                0,
                None,
            )?)
            .await?;
    }

    for cam in &cameras {
        let cam_avail = format!("{}/cameras/{}/availability", cfg.topic_prefix, cam.id);
        let online_val = if matches!(cam.status.as_str(), "recording" | "online") {
            b"online".as_slice()
        } else {
            b"offline".as_slice()
        };
        stream
            .write_all(&encode_publish_packet(
                &cam_avail, online_val, true, 0, None,
            )?)
            .await?;
    }

    publish_host_telemetry(state, &mut stream, &cfg.topic_prefix).await?;

    let cmd_mode = format!("{}/system/alert_mode/set", cfg.topic_prefix);
    let cmd_snooze = format!("{}/system/snooze/set", cfg.topic_prefix);
    let cmd_alerts = format!("{}/alerts/#", cfg.topic_prefix);
    let sub_pkt =
        encode_subscribe_packet(1, &[(&cmd_mode, 0), (&cmd_snooze, 0), (&cmd_alerts, 0)])?;
    stream.write_all(&sub_pkt).await?;

    update_plugin_runtime_status(state, cfg.plugin_id, "online", None).await;
    update_mqtt_status(
        state,
        MqttRuntimeStatus {
            enabled: true,
            connected: true,
            broker_host: cfg.broker_host.clone(),
            topic_prefix: cfg.topic_prefix.clone(),
            ha_discovery_prefix: cfg.ha_discovery_prefix.clone(),
            ha_discovery_published: true,
            last_error: None,
            updated_at_ms: unix_now_ms(),
        },
    )
    .await;

    let mut rx = state.event_bus.subscribe();
    let mut ping_interval = tokio::time::interval(Duration::from_secs(20));
    let mut telemetry_interval = tokio::time::interval(Duration::from_secs(30));
    telemetry_interval.tick().await;
    let mut cfg_check = tokio::time::interval(Duration::from_secs(10));

    loop {
        tokio::select! {
            _ = ping_interval.tick() => {
                stream.write_all(&encode_pingreq_packet()).await?;
            }
            _ = telemetry_interval.tick() => {
                publish_host_telemetry(state, &mut stream, &cfg.topic_prefix).await?;
            }
            _ = cfg_check.tick() => {
                match load_enabled_mqtt_config(state) {
                    Ok(Some(latest)) if latest.plugin_id == cfg.plugin_id
                        && latest.broker_host == cfg.broker_host
                        && latest.broker_port == cfg.broker_port => {}
                    _ => {
                        let _ = stream.write_all(&encode_disconnect_packet()).await;
                        return Ok(());
                    }
                }
            }
            pkt_res = stream.read_packet() => {
                match pkt_res {
                    Ok(MqttPacket::Publish { topic, payload, packet_id, .. }) => {
                        if let Some(pid) = packet_id {
                            let _ = stream.write_all(&encode_puback_packet(pid)).await;
                        }
                        let payload_str = String::from_utf8_lossy(&payload);
                        if let Ok(Some((state_topic, state_val))) = handle_inbound_mqtt_command(
                            state,
                            &cfg.topic_prefix,
                            &topic,
                            &payload_str,
                        ).await {
                            let _ = stream
                                .write_all(&encode_publish_packet(&state_topic, state_val.as_bytes(), true, 0, None)?)
                                .await;
                        }
                    }
                    Ok(MqttPacket::Disconnect) => return Err("Broker closed MQTT session".into()),
                    Ok(_) => {}
                    Err(e) => return Err(e),
                }
            }
            ev_res = rx.recv() => {
                match ev_res {
                    Ok(SystemEvent::CameraStatusChanged { camera_id, status, .. }) => {
                        let cam_avail = format!("{}/cameras/{camera_id}/availability", cfg.topic_prefix);
                        let val = if matches!(status.as_str(), "recording" | "online") {
                            b"online".as_slice()
                        } else {
                            b"offline".as_slice()
                        };
                        stream
                            .write_all(&encode_publish_packet(&cam_avail, val, true, 0, None)?)
                            .await?;
                    }
                    Ok(SystemEvent::CameraEvent { camera_id, event_type, label, .. }) => {
                        let is_person = label.eq_ignore_ascii_case("person");
                        let sensor = if is_person { "person" } else { "motion" };
                        let topic = format!("{}/cameras/{camera_id}/{sensor}", cfg.topic_prefix);
                        stream
                            .write_all(&encode_publish_packet(&topic, b"ON", false, 0, None)?)
                            .await?;
                        if is_person || event_type == "motion" || event_type == "onvif" {
                            let motion_topic = format!("{}/cameras/{camera_id}/motion", cfg.topic_prefix);
                            stream
                                .write_all(&encode_publish_packet(&motion_topic, b"ON", false, 0, None)?)
                                .await?;
                        }
                        if let Some(jpeg) = fetch_validated_camera_snapshot(state, camera_id).await {
                            let snap_topic = format!("{}/cameras/{camera_id}/snapshot", cfg.topic_prefix);
                            if let Ok(pkt) = encode_publish_packet(&snap_topic, &jpeg, false, 0, None) {
                                let _ = stream.write_all(&pkt).await;
                            }
                        }
                    }
                    Ok(SystemEvent::AlertModeChanged { alert_mode, is_snoozed, .. }) => {
                        let topic = format!("{}/system/alert_mode", cfg.topic_prefix);
                        stream
                            .write_all(&encode_publish_packet(&topic, alert_mode.as_bytes(), true, 0, None)?)
                            .await?;
                        let snooze_topic = format!("{}/system/snooze", cfg.topic_prefix);
                        let sn_val = if is_snoozed { b"ON".as_slice() } else { b"OFF".as_slice() };
                        stream
                            .write_all(&encode_publish_packet(&snooze_topic, sn_val, true, 0, None)?)
                            .await?;
                    }
                    Ok(
                        SystemEvent::PowerAcLost { .. }
                        | SystemEvent::PowerAcRestored { .. }
                        | SystemEvent::ThermalWarning { .. }
                        | SystemEvent::StorageFloorReached { .. }
                        | SystemEvent::StorageSafetyFloorHit { .. },
                    ) => {
                        publish_host_telemetry(state, &mut stream, &cfg.topic_prefix).await?;
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return Ok(()),
                }
            }
        }
    }
}

async fn publish_host_telemetry(
    state: &AppState,
    stream: &mut MqttStream,
    topic_prefix: &str,
) -> Result<(), String> {
    let snap = state
        .hardware_snapshot
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    let power_payload = json!({
        "ac_online": snap.ac_online,
        "battery_percent": snap.battery_pct,
        "eco_mode": snap.eco_power_save,
        "updated_at_ms": snap.updated_at_ms,
    })
    .to_string();
    stream
        .write_all(&encode_publish_packet(
            &format!("{topic_prefix}/host/power"),
            power_payload.as_bytes(),
            true,
            0,
            None,
        )?)
        .await?;

    let thermal_payload = json!({
        "temp_c": snap.cpu_temp_c,
        "warning": snap.thermal_warning,
        "updated_at_ms": snap.updated_at_ms,
    })
    .to_string();
    stream
        .write_all(&encode_publish_packet(
            &format!("{topic_prefix}/host/thermal"),
            thermal_payload.as_bytes(),
            true,
            0,
            None,
        )?)
        .await?;

    let storage_free_pct = state
        .pool
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uuid, mount_path, min_free_percent, reserved_free_bytes FROM storage_volumes",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, f64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .ok()
        .and_then(|rows| {
            rows.into_iter()
                .filter_map(|(uuid, mp, floor, res)| {
                    check_volume_health(
                        Path::new(&mp),
                        &uuid,
                        &state.db_uuid,
                        floor,
                        res.max(0) as u64,
                    )
                    .ok()
                    .map(|h| (h.disk.free_percent * 10.0).round() / 10.0)
                })
                .min_by(|a, b| a.total_cmp(b))
        });
    let storage_payload = json!({
        "free_pct": storage_free_pct,
        "updated_at_ms": unix_now_ms(),
    })
    .to_string();
    stream
        .write_all(&encode_publish_packet(
            &format!("{topic_prefix}/host/storage"),
            storage_payload.as_bytes(),
            true,
            0,
            None,
        )?)
        .await?;
    Ok(())
}
