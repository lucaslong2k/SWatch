use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use bytes::Bytes;
use ipnet::IpNet;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::config::app_config::{BootstrapReport, WatchdogSettingsCache, read_system_settings};
use crate::config::hardware_profile::HardwareProfile;
use crate::db::db_batch_writer::DbBatchWriter;
use crate::db::sqlite_pool::SqlitePool;
use crate::events::event_bus::EventBus;
use crate::events::task_manager::TaskManager;
use crate::middlewares::rate_limiter::RateLimiter;
use crate::middlewares::trusted_proxy_extractor::parse_trusted_proxies;
use crate::modules::auth::stream_ticket_service::StreamTicketService;
use crate::modules::hardware::watchdog_service::HardwareHealthSnapshot;
use crate::modules::ingest::bitstream_motion_detector::BitstreamMotionDetector;
use crate::modules::ingest::media_hub::{MediaHub, SubStreamCoord};
use crate::modules::notifications::alert_mode_snapshot::AlertModeSnapshot;
use crate::modules::notifications::mqtt_bridge::MqttRuntimeStatus;
use crate::modules::plugins::external_plugin_manager::ExternalPluginManager;
use crate::modules::streaming::backchannel_ws_handler::BackchannelLockEntry;
use crate::modules::streaming::ll_hls_service::HlsStreamBuffer;
use crate::modules::streaming::whep_go2rtc_proxy::WhepSessionEntry;
use crate::modules::system::updater_service::UpdaterRuntimeState;
use crate::modules::zones::zone_service::ZoneDto;
use crate::utils::api_response::AppError;
use crate::utils::time_formatter::unix_now_ms;

pub type MediaHubMap = Arc<Mutex<HashMap<i64, MediaHub>>>;
pub type SnapshotCacheMap = Arc<Mutex<HashMap<i64, (i64, Bytes)>>>;
pub type HlsBufferMap = Arc<Mutex<HashMap<(i64, String), Arc<HlsStreamBuffer>>>>;

pub type NotificationCooldownKey = (i64, i64, String, String);
pub type NotificationCooldownMap = Arc<Mutex<HashMap<NotificationCooldownKey, i64>>>;

#[derive(Clone)]
pub struct AppState {
    pub data_dir: PathBuf,
    pub db_uuid: String,
    pub master_enc_key: String,
    pub jwt_secret: String,
    pub pool: Arc<SqlitePool>,
    pub writer: DbBatchWriter,
    pub event_bus: EventBus,
    pub task_manager: Arc<TaskManager>,
    pub hardware: HardwareProfile,
    pub rate_limiter: Arc<RateLimiter>,
    pub trusted_proxies: Arc<RwLock<Vec<IpNet>>>,
    pub media_hubs: MediaHubMap,
    pub sub_media_hubs: MediaHubMap,
    pub sub_media_hub_kinds: Arc<std::sync::Mutex<HashMap<i64, String>>>,
    pub sub_hub_locks: Arc<Mutex<HashMap<i64, Arc<Mutex<()>>>>>,
    pub sub_coords: Arc<std::sync::Mutex<HashMap<i64, Arc<SubStreamCoord>>>>,
    pub onvif_event_workers: Arc<Mutex<HashMap<i64, JoinHandle<()>>>>,
    pub snapshot_cache: SnapshotCacheMap,
    pub snapshot_locks: Arc<Mutex<HashMap<i64, Arc<Mutex<()>>>>>,
    pub hls_buffers: HlsBufferMap,
    pub eco_power_save: Arc<portable_atomic::AtomicBool>,
    pub active_events_only_cams: Arc<portable_atomic::AtomicUsize>,
    pub active_export_or_upload_tasks: Arc<portable_atomic::AtomicUsize>,
    pub started_at_ms: i64,
    pub alert_mode_cache: Arc<RwLock<AlertModeSnapshot>>,
    pub watchdog_settings: Arc<RwLock<WatchdogSettingsCache>>,
    pub stream_tickets: Arc<StreamTicketService>,
    pub bitstream_motion: Arc<BitstreamMotionDetector>,
    pub hardware_snapshot: Arc<RwLock<HardwareHealthSnapshot>>,
    pub zone_cache: Arc<RwLock<HashMap<i64, Vec<ZoneDto>>>>,
    pub plugin_manager: Arc<ExternalPluginManager>,
    pub notification_cooldowns: NotificationCooldownMap,
    pub whep_sessions: Arc<Mutex<HashMap<String, WhepSessionEntry>>>,
    pub active_backchannels: Arc<Mutex<HashMap<i64, BackchannelLockEntry>>>,
    pub mqtt_runtime_status: Arc<RwLock<MqttRuntimeStatus>>,
    pub updater_state: Arc<RwLock<UpdaterRuntimeState>>,
    pub update_apply_lock: Arc<Mutex<()>>,
    pub shutdown_notify: Arc<tokio::sync::Notify>,
}

impl AppState {
    pub fn from_bootstrap(
        data_dir: PathBuf,
        pool: Arc<SqlitePool>,
        writer: DbBatchWriter,
        boot: BootstrapReport,
        hardware: HardwareProfile,
    ) -> Result<Self, AppError> {
        let sys_settings = pool.read(read_system_settings)?;
        let proxies = parse_trusted_proxies(&sys_settings.trusted_proxies);
        let initial_alert_mode = AlertModeSnapshot::new(
            &sys_settings.alert_mode,
            sys_settings.alerts_snoozed_until_ms,
        );
        let initial_watchdog_settings = WatchdogSettingsCache::from_system_settings(&sys_settings);
        let initial_updater_state = UpdaterRuntimeState::load_from_disk(&data_dir);
        let task_manager = Arc::new(TaskManager::new(&hardware));
        Ok(Self {
            data_dir,
            db_uuid: boot.db_uuid,
            master_enc_key: boot.master_enc_key,
            jwt_secret: boot.jwt_secret,
            pool,
            writer,
            event_bus: EventBus::new(256),
            task_manager,
            hardware,
            rate_limiter: Arc::new(RateLimiter::new()),
            trusted_proxies: Arc::new(RwLock::new(proxies)),
            media_hubs: Arc::new(Mutex::new(HashMap::new())),
            sub_media_hubs: Arc::new(Mutex::new(HashMap::new())),
            sub_media_hub_kinds: Arc::new(std::sync::Mutex::new(HashMap::new())),
            sub_hub_locks: Arc::new(Mutex::new(HashMap::new())),
            sub_coords: Arc::new(std::sync::Mutex::new(HashMap::new())),
            onvif_event_workers: Arc::new(Mutex::new(HashMap::new())),
            snapshot_cache: Arc::new(Mutex::new(HashMap::new())),
            snapshot_locks: Arc::new(Mutex::new(HashMap::new())),
            hls_buffers: Arc::new(Mutex::new(HashMap::new())),
            eco_power_save: Arc::new(portable_atomic::AtomicBool::new(false)),
            active_events_only_cams: Arc::new(portable_atomic::AtomicUsize::new(0)),
            active_export_or_upload_tasks: Arc::new(portable_atomic::AtomicUsize::new(0)),
            started_at_ms: unix_now_ms(),
            alert_mode_cache: Arc::new(RwLock::new(initial_alert_mode)),
            watchdog_settings: Arc::new(RwLock::new(initial_watchdog_settings)),
            stream_tickets: Arc::new(StreamTicketService::new()),
            bitstream_motion: Arc::new(BitstreamMotionDetector::new()),
            hardware_snapshot: Arc::new(RwLock::new(HardwareHealthSnapshot {
                ac_online: true,
                ..Default::default()
            })),
            zone_cache: Arc::new(RwLock::new(HashMap::new())),
            plugin_manager: Arc::new(ExternalPluginManager::new()),
            notification_cooldowns: Arc::new(Mutex::new(HashMap::new())),
            whep_sessions: Arc::new(Mutex::new(HashMap::new())),
            active_backchannels: Arc::new(Mutex::new(HashMap::new())),
            mqtt_runtime_status: Arc::new(RwLock::new(MqttRuntimeStatus::default())),
            updater_state: Arc::new(RwLock::new(initial_updater_state)),
            update_apply_lock: Arc::new(Mutex::new(())),
            shutdown_notify: Arc::new(tokio::sync::Notify::new()),
        })
    }

    pub fn sub_coord(&self, camera_id: i64) -> Arc<SubStreamCoord> {
        let mut map = self.sub_coords.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(camera_id)
            .or_insert_with(|| Arc::new(SubStreamCoord::default()))
            .clone()
    }
}
