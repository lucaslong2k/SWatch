use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", content = "payload")]
pub enum SystemEvent {
    CameraConnected {
        camera_id: i64,
        stream_type: String,
    },
    CameraSignalLost {
        camera_id: i64,
        reason: String,
    },
    CameraStatusChanged {
        camera_id: i64,
        status: String,
        video_codec: Option<String>,
        audio_codec: Option<String>,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u64,
    },
    CameraEvent {
        event_uuid: String,
        camera_id: i64,
        segment_id: Option<i64>,
        event_type: String,
        label: String,
        confidence: f64,
        start_time_ms: i64,
    },
    CameraRecordingTriggered {
        camera_id: i64,
        active_until_ms: i64,
    },
    RecordingStalled {
        camera_id: i64,
        camera_name: String,
        stalled_secs: u64,
        restarted: bool,
        timestamp_ms: i64,
    },
    SegmentFinalized {
        camera_id: i64,
        segment_id: i64,
        duration_ms: i64,
        size_bytes: i64,
    },
    SegmentRecovered {
        camera_id: i64,
        segment_id: i64,
        duration_ms: i64,
    },
    StorageSafetyFloorHit {
        volume_id: i64,
        mount_path: String,
        free_percent: f64,
        paused: bool,
    },
    StorageVolumeOffline {
        volume_id: i64,
        mount_path: String,
        reason: String,
    },
    StorageFloorReached {
        volume_id: i64,
        mount_path: String,
        free_percent: f64,
        free_bytes: u64,
        paused: bool,
    },
    PowerAcLost {
        battery_pct: Option<f64>,
        eco_power_save: bool,
        timestamp_ms: i64,
    },
    PowerAcRestored {
        battery_pct: Option<f64>,
        eco_power_save: bool,
        timestamp_ms: i64,
    },
    EmergencyBatteryFlushTriggered {
        battery_pct: f64,
        flushed_hubs: usize,
        timestamp_ms: i64,
    },
    ThermalWarning {
        cpu_temp_c: f64,
        threshold_c: f64,
        timestamp_ms: i64,
    },
    DiskSmartWarning {
        device: String,
        status: String,
        temp_c: Option<i32>,
        reason: String,
        timestamp_ms: i64,
    },
    AlertModeChanged {
        alert_mode: String,
        alerts_snoozed_until_ms: i64,
        is_snoozed: bool,
    },
    PluginCircuitOpened {
        plugin_id: i64,
        plugin_name: String,
        last_error: String,
        reopen_at_ms: i64,
    },
    OffsiteSyncUpdated {
        event_id: i64,
        camera_id: i64,
        status: String,
        object_key: Option<String>,
    },
    TimeSyncCompleted {
        camera_id: i64,
        success: bool,
        message: String,
    },
    UpdateStatusChanged {
        state: String,
        current_version: String,
        latest_version: Option<String>,
        update_type: Option<String>,
        require_confirm: bool,
        has_db_migration: bool,
        changelog_vi: String,
        changelog_en: String,
    },
    AuthEvent {
        action: String,
        client_ip: String,
    },
}
