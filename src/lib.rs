pub mod app_state;
pub mod cli;
pub mod config;
pub mod db;
pub mod events;
pub mod extensions;
pub mod middlewares;
pub mod modules;
pub mod utils;

use axum::Router;
use axum::routing::{delete, get, post, put};
use tower_http::cors::CorsLayer;

use crate::app_state::AppState;
use crate::modules::auth::auth_controller;
use crate::modules::cameras::camera_controller;
use crate::modules::discovery::discovery_controller;
use crate::modules::embedded_ui::serve_spa;
use crate::modules::events::event_controller;
use crate::modules::hardware::health_controller;
use crate::modules::hardware::watchdog_service::spawn_watchdog_service;
use crate::modules::ingest::luma_motion_detector::spawn_luma_motion_loop;
use crate::modules::notifications::mqtt_bridge::spawn_mqtt_bridge_loop;
use crate::modules::notifications::notification_dispatcher::spawn_notification_dispatcher_loop;
use crate::modules::notifications::{alert_mode_controller, notification_controller};
use crate::modules::openapi_controller::get_openapi_spec;
use crate::modules::playback::playback_controller;
use crate::modules::plugins::external_plugin_manager::spawn_external_plugin_worker;
use crate::modules::plugins::plugin_controller;
use crate::modules::storage::fifo_pruner::spawn_storage_pruner_loop;
use crate::modules::storage::{recording_controller, storage_controller};
use crate::modules::streaming::stream_controller;
use crate::modules::system::system_controller;
use crate::modules::system::updater_service::spawn_auto_updater_loop;
use crate::modules::zones::zone_controller;

pub fn build_router(state: AppState) -> Router {
    let api_v1 = Router::new()
        .route("/health", get(system_controller::handle_health))
        .route("/openapi.json", get(get_openapi_spec))
        .route("/auth/login", post(auth_controller::handle_login))
        .route("/auth/refresh", post(auth_controller::handle_refresh))
        .route("/auth/logout", post(auth_controller::handle_logout))
        .route("/auth/me", get(auth_controller::handle_me))
        .route(
            "/auth/stream-ticket",
            post(auth_controller::handle_create_stream_ticket),
        )
        .route(
            "/auth/change-password",
            post(auth_controller::handle_change_password)
                .put(auth_controller::handle_change_password),
        )
        .route(
            "/users",
            get(auth_controller::handle_list_users).post(auth_controller::handle_create_user),
        )
        .route(
            "/users/{id}",
            put(auth_controller::handle_update_user).delete(auth_controller::handle_delete_user),
        )
        .route(
            "/api-keys",
            get(auth_controller::handle_list_api_keys).post(auth_controller::handle_create_api_key),
        )
        .route(
            "/api-keys/{id}",
            delete(auth_controller::handle_delete_api_key),
        )
        .route(
            "/camera-permissions",
            get(auth_controller::handle_get_camera_permissions)
                .put(auth_controller::handle_update_camera_permissions),
        )
        .route("/discovery/scan", post(discovery_controller::handle_scan))
        .route("/discovery/probe", post(discovery_controller::handle_probe))
        .route(
            "/discovery/test-onvif-events",
            post(discovery_controller::handle_test_onvif_events),
        )
        .route(
            "/cameras",
            get(camera_controller::handle_list_cameras)
                .post(camera_controller::handle_create_camera),
        )
        .route(
            "/cameras/{id}",
            get(camera_controller::handle_get_camera)
                .put(camera_controller::handle_update_camera)
                .delete(camera_controller::handle_delete_camera),
        )
        .route(
            "/cameras/{id}/schedule",
            put(camera_controller::handle_update_schedule),
        )
        .route(
            "/cameras/{id}/sync-time",
            post(camera_controller::handle_sync_time),
        )
        .route(
            "/cameras/{id}/test-onvif-events",
            post(camera_controller::handle_test_onvif_events),
        )
        .route(
            "/recordings/segments",
            get(recording_controller::handle_list_segments),
        )
        .route(
            "/recordings/segments/{id}/download",
            get(recording_controller::handle_download_segment),
        )
        .route(
            "/recordings/segments/{id}/pin",
            post(recording_controller::handle_pin_segment),
        )
        .route(
            "/recordings/segments/{id}",
            delete(recording_controller::handle_delete_segment),
        )
        .route(
            "/storage/browse",
            get(storage_controller::handle_browse_storage),
        )
        .route(
            "/storage/mkdir",
            post(storage_controller::handle_create_storage_dir),
        )
        .route(
            "/storage/volumes",
            get(storage_controller::handle_list_volumes)
                .post(storage_controller::handle_create_volume),
        )
        .route(
            "/storage/volumes/{id}",
            put(storage_controller::handle_update_volume)
                .delete(storage_controller::handle_delete_volume),
        )
        .route(
            "/storage/volumes/{id}/default",
            put(storage_controller::handle_set_default_volume),
        )
        .route(
            "/storage/volumes/{id}/prune",
            post(storage_controller::handle_prune_volume),
        )
        .route("/system/info", get(system_controller::handle_system_info))
        .route("/system/overview", get(system_controller::handle_overview))
        .route(
            "/system/config-backup",
            get(system_controller::handle_export_config_backup),
        )
        .route(
            "/system/config-restore",
            post(system_controller::handle_restore_config_backup),
        )
        .route(
            "/settings",
            get(system_controller::handle_get_settings)
                .put(system_controller::handle_update_settings),
        )
        .route(
            "/settings/kv",
            put(system_controller::handle_upsert_setting_kv),
        )
        .route(
            "/system/update/status",
            get(system_controller::handle_get_update_status),
        )
        .route(
            "/system/update/check",
            post(system_controller::handle_check_updates),
        )
        .route(
            "/system/update/apply",
            post(system_controller::handle_apply_update),
        )
        .route(
            "/system/update/settings",
            put(system_controller::handle_update_policy_settings),
        )
        .route(
            "/audit-logs",
            get(system_controller::handle_list_audit_logs),
        )
        .route("/streams/{id}/mse", get(stream_controller::route_mse_ws))
        .route(
            "/streams/{id}/whep",
            post(stream_controller::route_whep_offer),
        )
        .route(
            "/streams/{id}/whep/{session_id}",
            delete(stream_controller::route_whep_delete),
        )
        .route(
            "/streams/{id}/backchannel",
            get(stream_controller::route_backchannel_ws),
        )
        .route(
            "/streams/{id}/live.mp4",
            get(stream_controller::route_live_fmp4_mp4),
        )
        .route(
            "/streams/{id}/audio-pcm",
            get(stream_controller::route_audio_pcm_ws),
        )
        .route(
            "/streams/{id}/hls/index.m3u8",
            get(stream_controller::handle_hls_playlist),
        )
        .route(
            "/streams/{id}/hls/init.mp4",
            get(stream_controller::handle_hls_init_segment),
        )
        .route(
            "/streams/{id}/hls/{segment}",
            get(stream_controller::handle_hls_media_segment),
        )
        .route(
            "/streams/{id}/snapshot.jpg",
            get(stream_controller::handle_camera_snapshot),
        )
        .route("/events", get(event_controller::handle_list_events))
        .route("/events/{id}/pin", post(event_controller::handle_pin_event))
        .route(
            "/events/{id}/thumbnail.jpg",
            get(event_controller::handle_event_thumbnail),
        )
        .route(
            "/events/{id}/retry-offsite",
            post(event_controller::handle_retry_offsite),
        )
        .route("/ws/events", get(event_controller::handle_events_ws))
        .route(
            "/recordings/{id}/timeline",
            get(playback_controller::handle_get_timeline),
        )
        .route(
            "/recordings/{id}/play.mp4",
            get(playback_controller::handle_stream_playback_mp4),
        )
        .route(
            "/recordings/{id}/audio.wav",
            get(playback_controller::handle_stream_playback_audio_wav),
        )
        .route(
            "/recordings/{id}/export.mp4",
            get(playback_controller::handle_export_mp4),
        )
        .route(
            "/share",
            get(playback_controller::handle_list_share_links)
                .post(playback_controller::handle_create_share_link),
        )
        .route(
            "/share/{id}",
            delete(playback_controller::handle_revoke_share_link),
        )
        .route(
            "/public/share/{token}",
            get(playback_controller::handle_public_share_info),
        )
        .route(
            "/public/share/{token}/unlock",
            post(playback_controller::handle_public_share_unlock),
        )
        .route(
            "/public/share/{token}/video.mp4",
            get(playback_controller::handle_public_share_video),
        )
        .route(
            "/public/share/{token}/audio.wav",
            get(playback_controller::handle_public_share_audio_wav),
        )
        .route(
            "/public/share/{token}/download",
            get(playback_controller::handle_public_share_download),
        )
        .route(
            "/health/hardware",
            get(health_controller::handle_get_hardware_health),
        )
        .route(
            "/health/history",
            get(health_controller::handle_get_health_history),
        )
        .route(
            "/health/smart-scan",
            post(health_controller::handle_trigger_smart_scan),
        )
        .route(
            "/cameras/{id}/zones",
            get(zone_controller::handle_list_zones).post(zone_controller::handle_create_zone),
        )
        .route(
            "/zones/{zone_id}",
            put(zone_controller::handle_update_zone).delete(zone_controller::handle_delete_zone),
        )
        .route(
            "/cameras/{id}/ptz/move",
            post(camera_controller::handle_ptz_move),
        )
        .route(
            "/cameras/{id}/ptz/stop",
            post(camera_controller::handle_ptz_stop),
        )
        .route(
            "/cameras/{id}/ptz/presets",
            get(camera_controller::handle_ptz_list_presets)
                .post(camera_controller::handle_ptz_create_preset),
        )
        .route(
            "/cameras/{id}/ptz/presets/{token}",
            delete(camera_controller::handle_ptz_delete_preset),
        )
        .route(
            "/cameras/{id}/ptz/goto",
            post(camera_controller::handle_ptz_goto_preset),
        )
        .route(
            "/system/alert-mode",
            get(alert_mode_controller::handle_get_alert_mode)
                .put(alert_mode_controller::handle_update_alert_mode),
        )
        .route(
            "/system/alerts/snooze",
            post(alert_mode_controller::handle_snooze_alerts),
        )
        .route(
            "/plugins",
            get(plugin_controller::handle_list_plugins)
                .post(plugin_controller::handle_create_plugin),
        )
        .route(
            "/plugins/{id}",
            put(plugin_controller::handle_update_plugin)
                .delete(plugin_controller::handle_delete_plugin),
        )
        .route(
            "/plugins/{id}/test",
            post(plugin_controller::handle_test_plugin),
        )
        .route(
            "/notifications/channels",
            get(notification_controller::handle_list_channels)
                .post(notification_controller::handle_create_channel),
        )
        .route(
            "/notifications/channels/{id}",
            put(notification_controller::handle_update_channel)
                .delete(notification_controller::handle_delete_channel),
        )
        .route(
            "/notifications/channels/{id}/test",
            post(notification_controller::handle_test_channel),
        )
        .route(
            "/notifications/rules",
            get(notification_controller::handle_list_rules)
                .post(notification_controller::handle_create_rule),
        )
        .route(
            "/notifications/rules/{id}",
            put(notification_controller::handle_update_rule)
                .delete(notification_controller::handle_delete_rule),
        );

    Router::new()
        .nest("/api/v1", api_v1)
        .fallback(serve_spa)
        .layer(CorsLayer::permissive())
        .with_state(state)
}

pub fn start_background_services(state: &AppState) -> Vec<tokio::task::JoinHandle<()>> {
    vec![
        spawn_storage_pruner_loop(state.clone()),
        spawn_watchdog_service(state.clone()),
        spawn_luma_motion_loop(state.clone()),
        spawn_external_plugin_worker(state.clone()),
        spawn_notification_dispatcher_loop(state.clone()),
        spawn_mqtt_bridge_loop(state.clone()),
        spawn_auto_updater_loop(state.clone()),
    ]
}
