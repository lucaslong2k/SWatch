PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL,
    value_type TEXT NOT NULL DEFAULT 'string',
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'viewer' CHECK (role IN ('admin', 'operator', 'viewer')),
    totp_secret_enc TEXT NULL,
    totp_enabled INTEGER NOT NULL DEFAULT 0,
    is_active INTEGER NOT NULL DEFAULT 1,
    last_login_ip TEXT NULL,
    last_login_at INTEGER NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS api_keys (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    key_prefix TEXT NOT NULL,
    key_hash TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'api_client' CHECK (role IN ('admin', 'operator', 'viewer', 'api_client')),
    expires_at INTEGER NULL,
    last_used_at INTEGER NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_api_keys_prefix ON api_keys(key_prefix);

CREATE TABLE IF NOT EXISTS storage_volumes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    mount_path TEXT NOT NULL UNIQUE,
    max_quota_bytes INTEGER NOT NULL DEFAULT 0,
    reserved_free_bytes INTEGER NOT NULL DEFAULT 0,
    min_free_percent REAL NOT NULL DEFAULT 10.0,
    retention_continuous_days INTEGER NOT NULL DEFAULT 7,
    retention_event_days INTEGER NOT NULL DEFAULT 30,
    status TEXT NOT NULL DEFAULT 'online' CHECK (status IN ('online', 'missing_meta', 'full_paused', 'offline')),
    is_default INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS cameras (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    ip_address TEXT NOT NULL,
    onvif_port INTEGER NOT NULL DEFAULT 80,
    rtsp_port INTEGER NOT NULL DEFAULT 554,
    brand TEXT NOT NULL DEFAULT 'Generic',
    model TEXT NOT NULL DEFAULT '',
    username TEXT NOT NULL DEFAULT '',
    password_enc TEXT NOT NULL DEFAULT '',
    ingest_engine TEXT NOT NULL DEFAULT 'retina' CHECK (ingest_engine IN ('retina', 'ffmpeg_fallback', 'go2rtc')),
    main_rtsp_url TEXT NOT NULL,
    sub_rtsp_url TEXT NULL,
    snapshot_url TEXT NULL,
    onvif_xaddr TEXT NULL,
    ptz_xaddr TEXT NULL,
    events_xaddr TEXT NULL,
    sync_time_onvif INTEGER NOT NULL DEFAULT 1,
    rtsp_transport TEXT NOT NULL DEFAULT 'auto' CHECK (rtsp_transport IN ('auto', 'tcp', 'udp')),
    record_mode TEXT NOT NULL DEFAULT 'always' CHECK (record_mode IN ('always', 'events_only', 'disabled')),
    record_schedule_json TEXT NOT NULL DEFAULT '{}',
    record_stream TEXT NOT NULL DEFAULT 'main' CHECK (record_stream IN ('main', 'sub')),
    detect_source TEXT NOT NULL DEFAULT 'onvif' CHECK (detect_source IN ('onvif', 'sub_keyframe', 'both', 'disabled')),
    pre_record_secs INTEGER NOT NULL DEFAULT 6,
    post_record_secs INTEGER NOT NULL DEFAULT 10,
    storage_volume_id INTEGER NOT NULL REFERENCES storage_volumes(id),
    rotate_offset_sec INTEGER NOT NULL DEFAULT 0,
    has_ptz INTEGER NOT NULL DEFAULT 0,
    has_audio INTEGER NOT NULL DEFAULT 0,
    has_two_way_audio INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'offline' CHECK (status IN ('offline', 'connecting', 'online', 'recording', 'error')),
    last_time_sync_at INTEGER NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_cameras_enabled_status ON cameras(enabled, status);

CREATE TABLE IF NOT EXISTS camera_permissions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    subject_type TEXT NOT NULL CHECK (subject_type IN ('user', 'api_key')),
    subject_id INTEGER NOT NULL,
    camera_id INTEGER NOT NULL REFERENCES cameras(id) ON DELETE CASCADE,
    can_view_live INTEGER NOT NULL DEFAULT 0,
    can_view_playback INTEGER NOT NULL DEFAULT 0,
    can_export INTEGER NOT NULL DEFAULT 0,
    can_ptz INTEGER NOT NULL DEFAULT 0,
    can_configure INTEGER NOT NULL DEFAULT 0,
    UNIQUE(subject_type, subject_id, camera_id)
);

CREATE TABLE IF NOT EXISTS recording_segments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    camera_id INTEGER NOT NULL REFERENCES cameras(id) ON DELETE CASCADE,
    volume_id INTEGER NOT NULL REFERENCES storage_volumes(id),
    stream_type TEXT NOT NULL DEFAULT 'main' CHECK (stream_type IN ('main', 'sub')),
    relative_path TEXT NOT NULL,
    start_time_ms INTEGER NOT NULL,
    end_time_ms INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    size_bytes INTEGER NOT NULL DEFAULT 0,
    video_codec TEXT NOT NULL,
    audio_codec TEXT NULL,
    width INTEGER NOT NULL DEFAULT 0,
    height INTEGER NOT NULL DEFAULT 0,
    fps REAL NOT NULL DEFAULT 0.0,
    has_events INTEGER NOT NULL DEFAULT 0,
    max_event_severity INTEGER NOT NULL DEFAULT 0,
    is_pinned INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'in_progress' CHECK (status IN ('in_progress', 'completed', 'recovered')),
    gop_index_blob BLOB NOT NULL DEFAULT x'',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_segments_cover ON recording_segments(
    camera_id, stream_type, start_time_ms, end_time_ms, duration_ms, has_events, max_event_severity, is_pinned, status
);
CREATE INDEX IF NOT EXISTS idx_prune ON recording_segments(
    volume_id, is_pinned, has_events, end_time_ms
);

CREATE TABLE IF NOT EXISTS zones (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    camera_id INTEGER NOT NULL REFERENCES cameras(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    zone_type TEXT NOT NULL CHECK (zone_type IN ('detection', 'motion_mask', 'privacy_mask')),
    polygon_norm_json TEXT NOT NULL,
    target_labels_json TEXT NOT NULL DEFAULT '[]',
    min_confidence REAL NOT NULL DEFAULT 0.5,
    color_hex TEXT NOT NULL DEFAULT '#16804d',
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_zones_camera ON zones(camera_id, zone_type, enabled);

CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_uuid TEXT NOT NULL UNIQUE,
    camera_id INTEGER NOT NULL REFERENCES cameras(id) ON DELETE CASCADE,
    segment_id INTEGER NULL REFERENCES recording_segments(id) ON DELETE SET NULL,
    event_type TEXT NOT NULL CHECK (event_type IN ('motion', 'onvif', 'ai_object', 'audio', 'camera_offline', 'tamper')),
    label TEXT NOT NULL,
    confidence REAL NOT NULL DEFAULT 1.0,
    zone_id INTEGER NULL REFERENCES zones(id) ON DELETE SET NULL,
    start_time_ms INTEGER NOT NULL,
    end_time_ms INTEGER NOT NULL,
    thumbnail_path TEXT NULL,
    bbox_json TEXT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    is_pinned INTEGER NOT NULL DEFAULT 0,
    offsite_sync_status TEXT NOT NULL DEFAULT 'none' CHECK (offsite_sync_status IN ('none', 'pending', 'synced', 'failed')),
    offsite_object_key TEXT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_camera_time ON events(camera_id, start_time_ms DESC);
CREATE INDEX IF NOT EXISTS idx_events_label_time ON events(label, start_time_ms DESC);
CREATE INDEX IF NOT EXISTS idx_events_offsite ON events(offsite_sync_status);

CREATE TABLE IF NOT EXISTS plugins (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    plugin_type TEXT NOT NULL CHECK (plugin_type IN ('codeproject_ai', 'local_ai_sidecar', 'vision_api', 's3_offsite', 'mqtt', 'go2rtc_sidecar')),
    endpoint_url TEXT NOT NULL,
    config_enc_json TEXT NOT NULL DEFAULT '{}',
    max_fps REAL NOT NULL DEFAULT 2.0,
    timeout_ms INTEGER NOT NULL DEFAULT 2000,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_status TEXT NOT NULL DEFAULT 'idle',
    last_error TEXT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_plugins_type ON plugins(plugin_type, enabled);

CREATE TABLE IF NOT EXISTS notification_channels (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    channel_type TEXT NOT NULL CHECK (channel_type IN ('telegram', 'zalo_bot', 'zalo_oa', 'discord', 'webhook', 'mqtt')),
    config_enc_json TEXT NOT NULL DEFAULT '{}',
    attach_snapshot INTEGER NOT NULL DEFAULT 1,
    attach_clip INTEGER NOT NULL DEFAULT 0,
    cooldown_secs INTEGER NOT NULL DEFAULT 30,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_notification_channels_type ON notification_channels(channel_type, enabled);

CREATE TABLE IF NOT EXISTS alert_rules (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    camera_id INTEGER NULL REFERENCES cameras(id) ON DELETE CASCADE,
    zone_id INTEGER NULL REFERENCES zones(id) ON DELETE SET NULL,
    active_modes_json TEXT NOT NULL DEFAULT '["away","night"]',
    trigger_types_json TEXT NOT NULL DEFAULT '["motion","onvif","ai_object"]',
    target_labels_json TEXT NOT NULL DEFAULT '[]',
    min_confidence REAL NOT NULL DEFAULT 0.5,
    schedule_json TEXT NOT NULL DEFAULT '{}',
    channel_ids_json TEXT NOT NULL DEFAULT '[]',
    sync_offsite INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_alert_rules_camera ON alert_rules(camera_id, enabled);

CREATE TABLE IF NOT EXISTS share_links (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    token_hash TEXT NOT NULL UNIQUE,
    camera_id INTEGER NOT NULL REFERENCES cameras(id) ON DELETE CASCADE,
    event_id INTEGER NULL REFERENCES events(id) ON DELETE SET NULL,
    start_time_ms INTEGER NOT NULL,
    end_time_ms INTEGER NOT NULL,
    password_hash TEXT NULL,
    expires_at INTEGER NOT NULL,
    max_views INTEGER NOT NULL DEFAULT 0,
    view_count INTEGER NOT NULL DEFAULT 0,
    created_by INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_share_links_expires ON share_links(expires_at);

CREATE TABLE IF NOT EXISTS audit_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NULL,
    username TEXT NOT NULL DEFAULT 'system',
    category TEXT NOT NULL,
    action TEXT NOT NULL,
    target_id TEXT NULL,
    client_ip TEXT NOT NULL DEFAULT '127.0.0.1',
    details_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_audit_logs_created_at ON audit_logs(created_at DESC);

CREATE TABLE IF NOT EXISTS system_health (
    timestamp_ms INTEGER PRIMARY KEY NOT NULL,
    cpu_usage_pct REAL NOT NULL DEFAULT 0.0,
    mem_used_mb INTEGER NOT NULL DEFAULT 0,
    disk_write_bps INTEGER NOT NULL DEFAULT 0,
    cpu_temp_c REAL NULL,
    ac_online INTEGER NULL,
    battery_pct INTEGER NULL,
    active_cameras INTEGER NOT NULL DEFAULT 0,
    dropped_frames INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_system_health_ts ON system_health(timestamp_ms);
