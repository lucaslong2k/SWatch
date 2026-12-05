use axum::Json;
use axum::extract::{Path, State};
use serde_json::{Value, json};

use crate::app_state::AppState;
use crate::extensions::event_detector_trait::EventDetectorPlugin;
use crate::extensions::s3_evidence_uploader::S3EvidenceUploader;
use crate::middlewares::auth_guard::AuthUser;
use crate::modules::ingest::go2rtc_bridge::probe_go2rtc_health;
use crate::modules::notifications::mqtt_bridge::parse_mqtt_settings;
use crate::utils::api_response::AppError;
use crate::utils::http_client::send_http_request;
use crate::utils::mqtt_codec::probe_mqtt_connack;
use crate::utils::ssrf_guard::validate_outbound_service_url;

use super::codeproject_ai_adapter::CodeProjectAiAdapter;
use super::plugin_store::{
    CreatePluginRequest, PluginDto, UpdatePluginRequest, create_plugin, delete_plugin,
    get_plugin_decrypted, list_plugins, update_plugin, update_plugin_runtime_status,
};

fn ensure_admin(user: &AuthUser) -> Result<(), AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "Chỉ quản trị viên mới có quyền quản lý plugin".into(),
        ));
    }
    Ok(())
}

pub async fn handle_list_plugins(
    State(state): State<AppState>,
    user: AuthUser,
) -> Result<Json<Vec<PluginDto>>, AppError> {
    ensure_admin(&user)?;
    Ok(Json(list_plugins(&state)?))
}

pub async fn handle_create_plugin(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreatePluginRequest>,
) -> Result<Json<PluginDto>, AppError> {
    ensure_admin(&user)?;
    Ok(Json(create_plugin(&state, &user, req).await?))
}

pub async fn handle_update_plugin(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
    Json(req): Json<UpdatePluginRequest>,
) -> Result<Json<PluginDto>, AppError> {
    ensure_admin(&user)?;
    Ok(Json(update_plugin(&state, &user, id, req).await?))
}

pub async fn handle_delete_plugin(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    ensure_admin(&user)?;
    delete_plugin(&state, &user, id).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn handle_test_plugin(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<Value>, AppError> {
    ensure_admin(&user)?;
    let plugin = get_plugin_decrypted(&state, id)?;

    let res: Result<(u64, String), AppError> = match plugin.plugin_type.as_str() {
        "codeproject_ai" | "vision_api" | "local_ai_sidecar" => {
            let adapter = CodeProjectAiAdapter::from_plugin_row(&plugin)?;
            let health = adapter.health_check().await?;
            Ok((health.latency_ms, health.detail))
        }
        "s3_offsite" => {
            let uploader =
                S3EvidenceUploader::from_plugin_config(&plugin.endpoint_url, &plugin.config)?;
            let latency_ms = uploader.head_bucket().await?;
            Ok((latency_ms, "S3/R2 HeadBucket OK".to_string()))
        }
        "mqtt" => {
            let settings = parse_mqtt_settings(
                plugin.id,
                &plugin.name,
                &plugin.endpoint_url,
                &plugin.config,
                plugin.timeout_ms,
            )
            .map_err(AppError::BadRequest)?;
            let latency_ms = probe_mqtt_connack(
                &settings.broker_host,
                settings.broker_port,
                settings.use_tls,
                settings.username.as_deref(),
                settings.password.as_deref(),
                settings.timeout_ms,
            )
            .await
            .map_err(AppError::BadGateway)?;
            Ok((
                latency_ms,
                format!(
                    "MQTT CONNACK OK ({}:{})",
                    settings.broker_host, settings.broker_port
                ),
            ))
        }
        "go2rtc_sidecar" => {
            let _ = validate_outbound_service_url(&plugin.endpoint_url)?;
            let latency_ms =
                probe_go2rtc_health(&plugin.endpoint_url, plugin.timeout_ms as u64)
                    .await
                    .map_err(AppError::BadGateway)?;
            Ok((latency_ms, "go2rtc /api OK".to_string()))
        }
        _ => {
            let url = validate_outbound_service_url(&plugin.endpoint_url)?;
            let started = std::time::Instant::now();
            let resp = send_http_request(
                http::Method::GET,
                url.as_str(),
                &[],
                Vec::new(),
                std::time::Duration::from_secs(4),
            )
            .await?;
            Ok((
                started.elapsed().as_millis() as u64,
                format!("HTTP {}", resp.status.as_u16()),
            ))
        }
    };

    match res {
        Ok((latency_ms, detail)) => {
            update_plugin_runtime_status(&state, id, "online", None).await;
            state.plugin_manager.reset_circuit(id).await;
            Ok(Json(json!({
                "healthy": true,
                "status": "online",
                "latency_ms": latency_ms,
                "detail": detail,
            })))
        }
        Err(e) => {
            let msg = e.to_string();
            update_plugin_runtime_status(&state, id, "error", Some(&msg)).await;
            Ok(Json(json!({
                "healthy": false,
                "status": "error",
                "latency_ms": 0,
                "detail": msg,
            })))
        }
    }
}
