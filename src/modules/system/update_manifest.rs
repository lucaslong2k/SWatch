use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::cli::install_manifest::resolve_lifecycle_root;
use crate::config::app_config::get_setting;
use crate::utils::api_response::AppError;
use crate::utils::ed25519_verifier::{
    ALLOW_TEST_KEYS_ENV, CanonicalManifestFields, canonical_manifest_payload,
    canonical_release_payload, verify_ed25519_any_trusted,
};
use crate::utils::http_stream_download::{MAX_DOWNLOAD_BYTES, MIN_DOWNLOAD_BYTES};
use crate::utils::time_formatter::utc_components;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_UPDATE_MANIFEST_URL: &str =
    "https://github.com/lucaslong24/SWatch/releases/latest/download/latest-manifest.json";
pub const UPDATE_PENDING_MARKER: &str = ".update_pending_verify";
pub const PRE_UPDATE_DB_BACKUP: &str = "swatch.db.pre-update.bak";
pub const MANIFEST_SCHEMA_V2: u32 = 2;
pub const RELEASE_CHANNEL_STABLE: &str = "stable";
pub const REQUIRED_ARCH_KEYS: [&str; 3] = ["linux-x86_64", "linux-aarch64", "linux-armv7"];
pub const ALLOWED_POLICIES: &[&str] = &["auto_apply", "notify_only", "disabled"];
const SHA256_HEX_LEN: usize = 64;
const ED25519_SIG_HEX_LEN: usize = 128;

fn default_manifest_schema() -> u32 {
    MANIFEST_SCHEMA_V2
}

fn default_channel() -> String {
    RELEASE_CHANNEL_STABLE.to_string()
}

fn default_min_schema() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedAsset {
    pub url: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub sig_ed25519: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateManifestV2 {
    #[serde(default = "default_manifest_schema")]
    pub manifest_schema: u32,
    pub version: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    pub published_at_ms: i64,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default = "default_min_schema")]
    pub min_compatible_schema_version: u32,
    #[serde(default)]
    pub has_db_migration: bool,
    #[serde(default)]
    pub changelog_vi: String,
    #[serde(default)]
    pub changelog_en: String,
    pub assets: BTreeMap<String, SignedAsset>,
    pub manifest_sig_ed25519: String,
}

pub type UpdateAssetEntry = SignedAsset;
pub type UpdateManifestDto = UpdateManifestV2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatePolicySettings {
    pub policy: String,
    pub check_times_local: Vec<String>,
    pub local_timezone: String,
    pub check_interval_hours: i64,
    pub maintenance_window: String,
}

impl Default for UpdatePolicySettings {
    fn default() -> Self {
        Self {
            policy: "auto_apply".to_string(),
            check_times_local: vec!["00:00".to_string(), "12:00".to_string()],
            local_timezone: super::update_scheduler::detect_local_timezone_label(),
            check_interval_hours: 12,
            maintenance_window: String::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdatePolicySettingsRequest {
    pub policy: Option<String>,
    pub check_times: Option<Vec<String>>,
    pub check_interval_hours: Option<i64>,
    pub maintenance_window: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatusDto {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub state: String,
    pub status: String,
    pub update_type: Option<String>,
    pub require_confirm: bool,
    pub has_db_migration: bool,
    pub changelog_vi: String,
    pub changelog_en: String,
    pub environment: String,
    pub policy: String,
    pub check_times_local: Vec<String>,
    pub local_timezone: String,
    pub check_interval_hours: i64,
    pub maintenance_window: String,
    pub last_checked_at: Option<i64>,
    pub next_check_at_ms: Option<i64>,
    pub last_error: Option<String>,
    pub pending_version: Option<String>,
    pub deferred_count: u32,
    pub first_deferred_at_ms: Option<i64>,
    pub can_rollback: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateApplyOptions {
    pub manifest_url_override: Option<String>,
    pub target_bin_override: Option<PathBuf>,
    pub restart_process: bool,
    pub respect_apply_gate: bool,
    pub now_ms_override: Option<i64>,
}

impl Default for UpdateApplyOptions {
    fn default() -> Self {
        Self {
            manifest_url_override: None,
            target_bin_override: None,
            restart_process: true,
            respect_apply_gate: true,
            now_ms_override: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateClassification {
    pub is_newer: bool,
    pub update_type: String,
    pub require_confirm: bool,
}

pub fn normalize_update_policy(raw: &str) -> Result<String, AppError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto_apply" | "auto_patch" => Ok("auto_apply".to_string()),
        "notify_only" => Ok("notify_only".to_string()),
        "disabled" => Ok("disabled".to_string()),
        _ => Err(AppError::BadRequest(
            "update_policy chỉ chấp nhận: auto_apply, notify_only hoặc disabled".into(),
        )),
    }
}

pub fn is_valid_hex(value: &str, expected_len: usize) -> bool {
    let trimmed = value.trim();
    trimmed.len() == expected_len && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn is_local_http_allowed() -> bool {
    cfg!(test)
        || resolve_lifecycle_root().is_some()
        || std::env::var(ALLOW_TEST_KEYS_ENV).is_ok_and(|v| v == "1")
}

pub fn validate_release_url(raw: &str, allow_local_http: bool) -> Result<Url, AppError> {
    let parsed = Url::parse(raw.trim())
        .map_err(|e| AppError::BadRequest(format!("URL phát hành không hợp lệ: {e}")))?;
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if allow_local_http => {
            let host = parsed.host_str().unwrap_or_default();
            if matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
                Ok(parsed)
            } else {
                Err(AppError::BadRequest(
                    "URL phát hành HTTP chỉ được phép trên loopback khi kiểm thử".into(),
                ))
            }
        }
        _ => Err(AppError::BadRequest(
            "URL phát hành bắt buộc sử dụng giao thức HTTPS".into(),
        )),
    }
}

pub fn parse_semver3(raw: &str) -> Option<(u64, u64, u64)> {
    let cleaned = raw.trim().trim_start_matches(['v', 'V']);
    let core = cleaned.split(['-', '+']).next()?.trim();
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn classify_version_bump(
    current_version: &str,
    latest_version: &str,
    manifest_require_confirm: bool,
    _has_db_migration: bool,
) -> Result<UpdateClassification, AppError> {
    let cur = parse_semver3(current_version).ok_or_else(|| {
        AppError::Internal(format!(
            "Phiên bản hiện tại không hợp lệ: {current_version}"
        ))
    })?;
    let lat = parse_semver3(latest_version).ok_or_else(|| {
        AppError::BadGateway(format!("Phiên bản manifest không hợp lệ: {latest_version}"))
    })?;

    if lat <= cur {
        return Ok(UpdateClassification {
            is_newer: false,
            update_type: "none".to_string(),
            require_confirm: false,
        });
    }

    let update_type = if lat.0 > cur.0 {
        "major"
    } else if lat.1 > cur.1 {
        "minor"
    } else {
        "patch"
    };

    Ok(UpdateClassification {
        is_newer: true,
        update_type: update_type.to_string(),
        require_confirm: update_type == "major" || manifest_require_confirm,
    })
}

pub fn validate_and_verify_manifest(
    manifest: &UpdateManifestV2,
    allow_local_http: bool,
) -> Result<(), AppError> {
    if manifest.manifest_schema != MANIFEST_SCHEMA_V2 {
        return Err(AppError::BadGateway(format!(
            "Manifest cập nhật sai phiên bản lược đồ: {} (cần {})",
            manifest.manifest_schema, MANIFEST_SCHEMA_V2
        )));
    }
    if manifest.channel.trim() != RELEASE_CHANNEL_STABLE {
        return Err(AppError::BadGateway(format!(
            "Manifest cập nhật ngoài kênh phát hành '{}': {}",
            RELEASE_CHANNEL_STABLE, manifest.channel
        )));
    }
    if parse_semver3(&manifest.version).is_none() {
        return Err(AppError::BadGateway(format!(
            "Phiên bản trong manifest không hợp lệ: {}",
            manifest.version
        )));
    }
    if manifest.published_at_ms <= 0 {
        return Err(AppError::BadGateway(
            "Manifest thiếu dấu thời gian phát hành hợp lệ (published_at_ms)".into(),
        ));
    }
    if manifest.min_compatible_schema_version == 0 {
        return Err(AppError::BadGateway(
            "Manifest thiếu min_compatible_schema_version hợp lệ".into(),
        ));
    }
    if manifest.assets.len() != REQUIRED_ARCH_KEYS.len()
        || !REQUIRED_ARCH_KEYS
            .iter()
            .all(|key| manifest.assets.contains_key(*key))
    {
        return Err(AppError::BadGateway(
            "Manifest phải chứa đúng 3 kiến trúc Linux: linux-x86_64, linux-aarch64, linux-armv7"
                .into(),
        ));
    }
    if !is_valid_hex(&manifest.manifest_sig_ed25519, ED25519_SIG_HEX_LEN) {
        return Err(AppError::BadGateway(
            "Từ chối bản cập nhật: thiếu chữ ký ed25519 hợp lệ cho manifest".into(),
        ));
    }

    let mut canonical_rows: Vec<(String, String, u64, String)> =
        Vec::with_capacity(REQUIRED_ARCH_KEYS.len());
    for arch in REQUIRED_ARCH_KEYS {
        let asset = manifest.assets.get(arch).ok_or_else(|| {
            AppError::BadGateway(format!("Manifest thiếu tài nguyên cho kiến trúc {arch}"))
        })?;
        validate_release_url(&asset.url, allow_local_http)?;
        if !(MIN_DOWNLOAD_BYTES..=MAX_DOWNLOAD_BYTES).contains(&asset.size_bytes) {
            return Err(AppError::BadGateway(format!(
                "Kích thước gói {arch} ({} B) nằm ngoài giới hạn 1 MiB..=128 MiB",
                asset.size_bytes
            )));
        }
        if !is_valid_hex(&asset.sha256, SHA256_HEX_LEN) {
            return Err(AppError::BadGateway(format!(
                "Mã băm SHA-256 của gói {arch} không hợp lệ"
            )));
        }
        if !is_valid_hex(&asset.sig_ed25519, ED25519_SIG_HEX_LEN) {
            return Err(AppError::BadGateway(format!(
                "Từ chối bản cập nhật: gói {arch} thiếu chữ ký ed25519 hợp lệ"
            )));
        }
        let sha_lower = asset.sha256.trim().to_ascii_lowercase();
        let asset_payload = canonical_release_payload(&manifest.version, arch, &sha_lower);
        if !verify_ed25519_any_trusted(asset_payload.as_bytes(), &asset.sig_ed25519) {
            return Err(AppError::BadGateway(format!(
                "Từ chối bản cập nhật: chữ ký ed25519 của gói {arch} không khớp khóa tin cậy"
            )));
        }
        canonical_rows.push((
            arch.to_string(),
            asset.url.trim().to_string(),
            asset.size_bytes,
            sha_lower,
        ));
    }

    let borrowed: Vec<(&str, &str, u64, &str)> = canonical_rows
        .iter()
        .map(|(a, u, s, h)| (a.as_str(), u.as_str(), *s, h.as_str()))
        .collect();
    let manifest_payload = canonical_manifest_payload(&CanonicalManifestFields {
        version: manifest.version.trim(),
        published_at_ms: manifest.published_at_ms,
        min_compatible_schema_version: manifest.min_compatible_schema_version,
        assets: &borrowed,
    });
    if !verify_ed25519_any_trusted(manifest_payload.as_bytes(), &manifest.manifest_sig_ed25519) {
        return Err(AppError::BadGateway(
            "Từ chối bản cập nhật: chữ ký ed25519 của manifest không khớp khóa tin cậy".into(),
        ));
    }
    Ok(())
}

pub fn detect_runtime_environment_full(
    in_docker_env: Option<&str>,
    dockerenv_exists: bool,
    systemd_invocation: bool,
) -> &'static str {
    if in_docker_env.is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes")) || dockerenv_exists {
        "docker"
    } else if systemd_invocation {
        "linux_systemd"
    } else {
        "linux_standalone"
    }
}

pub fn detect_runtime_environment_with(
    in_docker_env: Option<&str>,
    dockerenv_exists: bool,
) -> &'static str {
    detect_runtime_environment_full(in_docker_env, dockerenv_exists, true)
}

pub fn detect_runtime_environment() -> &'static str {
    let env_val = std::env::var("SWATCH_IN_DOCKER").ok();
    let is_systemd = std::env::var_os("INVOCATION_ID").is_some();
    detect_runtime_environment_full(
        env_val.as_deref(),
        Path::new("/.dockerenv").exists(),
        is_systemd,
    )
}

pub fn current_arch_key() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(target_os = "linux", target_arch = "arm"))]
    {
        "linux-armv7"
    }
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "arm"),
    )))]
    {
        "linux-x86_64"
    }
}

pub fn release_binary_filename(arch_key: &str) -> String {
    format!("swatch-{arch_key}")
}

pub fn current_release_asset_name() -> &'static str {
    match current_arch_key() {
        "linux-aarch64" => "swatch-linux-aarch64",
        "linux-armv7" => "swatch-linux-armv7",
        _ => "swatch-linux-x86_64",
    }
}

pub fn read_update_policy_settings(conn: &Connection) -> Result<UpdatePolicySettings, AppError> {
    let schedule = super::update_scheduler::read_schedule_config(conn)?;
    let check_interval_hours = get_setting(conn, "update_check_interval_hours")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(12)
        .clamp(1, 168);
    let maintenance_window = get_setting(conn, "update_maintenance_window")?
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    Ok(UpdatePolicySettings {
        policy: schedule.policy,
        check_times_local: schedule.check_times,
        local_timezone: schedule.local_timezone,
        check_interval_hours,
        maintenance_window,
    })
}

pub fn validate_maintenance_window(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let Some((start_s, end_s)) = trimmed.split_once('-') else {
        return Err(AppError::BadRequest(
            "maintenance_window phải có dạng HH:MM-HH:MM (UTC) hoặc để trống".into(),
        ));
    };
    let parse_hm = |part: &str| -> Option<(u8, u8)> {
        let (h_s, m_s) = part.trim().split_once(':')?;
        let h = h_s.parse::<u8>().ok()?;
        let m = m_s.parse::<u8>().ok()?;
        if h < 24 && m < 60 { Some((h, m)) } else { None }
    };
    let (Some((sh, sm)), Some((eh, em))) = (parse_hm(start_s), parse_hm(end_s)) else {
        return Err(AppError::BadRequest(
            "Giờ bảo trì phải hợp lệ dạng HH:MM-HH:MM (UTC)".into(),
        ));
    };
    Ok(format!("{sh:02}:{sm:02}-{eh:02}:{em:02}"))
}

pub fn is_within_maintenance_window(window: &str, now_ms: i64) -> bool {
    let trimmed = window.trim();
    if trimmed.is_empty() {
        return true;
    }
    let Some((start_s, end_s)) = trimmed.split_once('-') else {
        return true;
    };
    let parse_min = |part: &str| -> Option<u32> {
        let (h_s, m_s) = part.trim().split_once(':')?;
        let h = h_s.parse::<u32>().ok()?;
        let m = m_s.parse::<u32>().ok()?;
        if h < 24 && m < 60 {
            Some(h * 60 + m)
        } else {
            None
        }
    };
    let (Some(start_min), Some(end_min)) = (parse_min(start_s), parse_min(end_s)) else {
        return true;
    };
    let (_, _, _, hh, mm, _, _) = utc_components(now_ms / 1_000);
    let cur = u32::from(hh) * 60 + u32::from(mm);
    if start_min <= end_min {
        cur >= start_min && cur <= end_min
    } else {
        cur >= start_min || cur <= end_min
    }
}

pub fn resolve_manifest_url(override_url: Option<&str>) -> String {
    if let Some(u) = override_url.map(str::trim).filter(|s| !s.is_empty()) {
        return u.to_string();
    }
    if let Ok(env_u) = std::env::var("SWATCH_UPDATE_MANIFEST_URL")
        && !env_u.trim().is_empty()
    {
        return env_u.trim().to_string();
    }
    DEFAULT_UPDATE_MANIFEST_URL.to_string()
}

pub fn parse_sha256sums_entry(text: &str, asset_name: &str) -> Option<String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(fname) = parts.next() else { continue };
        let normalized_name = fname.trim_start_matches("./");
        if normalized_name == asset_name && is_valid_hex(hash, SHA256_HEX_LEN) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
