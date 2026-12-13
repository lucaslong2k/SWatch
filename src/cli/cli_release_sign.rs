use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use crate::db::schema_migrator::LATEST_SCHEMA_VERSION;
use crate::modules::system::update_manifest::{
    MANIFEST_SCHEMA_V2, RELEASE_CHANNEL_STABLE, REQUIRED_ARCH_KEYS, SignedAsset, UpdateManifestV2,
    is_local_http_allowed, parse_semver3, release_binary_filename, validate_release_url,
};
use crate::utils::api_response::AppError;
use crate::utils::crypto_helper::sha256_file_hex;
use crate::utils::ed25519_verifier::{
    CanonicalManifestFields, canonical_manifest_payload, canonical_release_payload,
    derive_public_key_hex, sign_ed25519_hex, verify_ed25519_with_key,
};
use crate::utils::http_stream_download::{MAX_DOWNLOAD_BYTES, MIN_DOWNLOAD_BYTES};
use crate::utils::time_formatter::{format_iso8601_utc, unix_now_ms};

use super::cli_exit_codes::CliError;
use super::cli_json_output::render_json;

pub const DEFAULT_RELEASE_SIGNING_KEY_ENV: &str = "SWATCH_RELEASE_SIGNING_KEY_HEX";
const MANIFEST_OUTPUT_NAME: &str = "latest-manifest.json";
const SHA256SUMS_NAME: &str = "SHA256SUMS";
const SHA256SUMS_SIG_NAME: &str = "SHA256SUMS.sig";

#[derive(Debug, Clone, Serialize)]
pub struct ReleaseSignOutcome {
    pub version: String,
    pub public_key_hex: String,
    pub sha256sums_path: String,
    pub sha256sums_sig_path: String,
    pub manifest_path: String,
    pub assets_count: usize,
}

#[derive(Debug, Default)]
struct ReleaseSignArgs {
    key_env: Option<String>,
    key_file: Option<PathBuf>,
    print_pubkey: bool,
    version: Option<String>,
    base_url: Option<String>,
    min_schema: Option<u32>,
    has_db_migration: bool,
    changelog_vi: String,
    changelog_en: String,
    binaries_dir: Option<PathBuf>,
    bin_x86_64: Option<PathBuf>,
    bin_aarch64: Option<PathBuf>,
    bin_armv7: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    published_at_ms: Option<i64>,
    positionals: Vec<String>,
}

fn next_arg(args: &[String], index: &mut usize, flag: &str) -> Result<String, CliError> {
    let val = args
        .get(*index)
        .ok_or_else(|| CliError::usage(format!("Thiếu giá trị cho {flag}")))?;
    *index += 1;
    Ok(val.clone())
}

fn parse_release_sign_args(args: &[String]) -> Result<ReleaseSignArgs, CliError> {
    let mut out = ReleaseSignArgs::default();
    let mut i = 0usize;
    while i < args.len() {
        let token = &args[i];
        i += 1;
        let (flag, inline) = match token.split_once('=') {
            Some((k, v)) if token.starts_with("--") => (k, Some(v.to_string())),
            _ => (token.as_str(), None),
        };
        let mut take = |name: &str| -> Result<String, CliError> {
            match inline.clone() {
                Some(v) => Ok(v),
                None => next_arg(args, &mut i, name),
            }
        };
        match flag {
            "--print-pubkey" => out.print_pubkey = true,
            "--has-db-migration" => out.has_db_migration = true,
            "--key-env" => out.key_env = Some(take("--key-env")?),
            "--key-file" => out.key_file = Some(PathBuf::from(take("--key-file")?)),
            "--version" | "--release-version" => out.version = Some(take("--version")?),
            "--base-url" => out.base_url = Some(take("--base-url")?),
            "--min-schema" => {
                let raw = take("--min-schema")?;
                let parsed =
                    raw.parse::<u32>().ok().filter(|v| *v > 0).ok_or_else(|| {
                        CliError::usage(format!("--min-schema không hợp lệ: {raw}"))
                    })?;
                out.min_schema = Some(parsed);
            }
            "--changelog-vi" => out.changelog_vi = take("--changelog-vi")?,
            "--changelog-en" => out.changelog_en = take("--changelog-en")?,
            "--binaries-dir" | "--input-dir" => {
                out.binaries_dir = Some(PathBuf::from(take(flag)?));
            }
            "--x86-64" | "--linux-x86_64" => out.bin_x86_64 = Some(PathBuf::from(take(flag)?)),
            "--aarch64" | "--linux-aarch64" => out.bin_aarch64 = Some(PathBuf::from(take(flag)?)),
            "--armv7" | "--linux-armv7" => out.bin_armv7 = Some(PathBuf::from(take(flag)?)),
            "--output-dir" | "-o" | "--output" => {
                out.output_dir = Some(PathBuf::from(take(flag)?));
            }
            "--published-at-ms" => {
                let raw = take("--published-at-ms")?;
                let parsed = raw.parse::<i64>().ok().filter(|v| *v > 0).ok_or_else(|| {
                    CliError::usage(format!("--published-at-ms không hợp lệ: {raw}"))
                })?;
                out.published_at_ms = Some(parsed);
            }
            "--json" => {}
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!(
                    "Tùy chọn release-sign không hợp lệ: {other}"
                )));
            }
            pos => out.positionals.push(pos.to_string()),
        }
    }
    Ok(out)
}

fn load_signing_seed(parsed: &ReleaseSignArgs) -> Result<String, CliError> {
    if let Some(ref path) = parsed.key_file {
        let raw = fs::read_to_string(path).map_err(|e| {
            CliError::general(format!("Không đọc được tệp khóa {}: {e}", path.display()))
        })?;
        let trimmed = raw.trim().to_string();
        if trimmed.is_empty() {
            return Err(CliError::general("Tệp khóa ký rỗng"));
        }
        return Ok(trimmed);
    }
    let env_name = parsed
        .key_env
        .as_deref()
        .unwrap_or(DEFAULT_RELEASE_SIGNING_KEY_ENV);
    let raw = std::env::var(env_name).map_err(|_| {
        CliError::general(format!(
            "Thiếu biến môi trường khóa ký {env_name} (hoặc truyền --key-file)"
        ))
    })?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        return Err(CliError::general(format!(
            "Biến môi trường {env_name} rỗng"
        )));
    }
    Ok(trimmed)
}

fn resolve_arch_binaries(
    parsed: &ReleaseSignArgs,
) -> Result<BTreeMap<&'static str, PathBuf>, CliError> {
    let mut map: BTreeMap<&'static str, PathBuf> = BTreeMap::new();
    let dir_candidate = parsed.binaries_dir.clone().or_else(|| {
        (parsed.positionals.len() == 1)
            .then(|| PathBuf::from(&parsed.positionals[0]))
            .filter(|p| p.is_dir())
    });

    if let Some(dir) = dir_candidate {
        for arch in REQUIRED_ARCH_KEYS {
            map.insert(arch, dir.join(release_binary_filename(arch)));
        }
    } else if parsed.positionals.len() == REQUIRED_ARCH_KEYS.len() {
        for (arch, raw) in REQUIRED_ARCH_KEYS.iter().zip(parsed.positionals.iter()) {
            map.insert(*arch, PathBuf::from(raw));
        }
    }

    if let Some(ref p) = parsed.bin_x86_64 {
        map.insert("linux-x86_64", p.clone());
    }
    if let Some(ref p) = parsed.bin_aarch64 {
        map.insert("linux-aarch64", p.clone());
    }
    if let Some(ref p) = parsed.bin_armv7 {
        map.insert("linux-armv7", p.clone());
    }

    if map.len() != REQUIRED_ARCH_KEYS.len() {
        return Err(CliError::usage(
            "Cần cung cấp đủ 3 tệp thực thi (qua --binaries-dir <DIR>, 3 đường dẫn vị trí hoặc --x86-64/--aarch64/--armv7)",
        ));
    }
    Ok(map)
}

fn build_asset_url(base_url: &str, filename: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    format!("{trimmed}/{filename}")
}

fn write_file_checked(path: &Path, data: &[u8]) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, data)?;
    Ok(())
}

pub fn run_release_sign_command(args: &[String], json_output: bool) -> Result<String, CliError> {
    let parsed = parse_release_sign_args(args)?;
    let seed = load_signing_seed(&parsed)?;
    let pubkey_hex = derive_public_key_hex(&seed)?;

    if parsed.print_pubkey {
        if json_output {
            return Ok(render_json(&json!({ "public_key_hex": pubkey_hex }))?);
        }
        return Ok(format!("{pubkey_hex}\n"));
    }

    let version = parsed
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliError::usage("Thiếu --version <X.Y.Z>"))?;
    if parse_semver3(version).is_none() {
        return Err(CliError::usage(format!(
            "Phiên bản không đúng chuẩn SemVer X.Y.Z: {version}"
        )));
    }
    let version = version.trim_start_matches(['v', 'V']);

    let base_url = parsed
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CliError::usage("Thiếu --base-url <URL>"))?;
    let allow_local_http = is_local_http_allowed();
    validate_release_url(base_url, allow_local_http)?;

    let binaries = resolve_arch_binaries(&parsed)?;
    let output_dir = parsed.output_dir.unwrap_or_else(|| PathBuf::from("."));
    fs::create_dir_all(&output_dir)?;

    let published_at_ms = parsed.published_at_ms.unwrap_or_else(unix_now_ms);
    let min_schema = parsed.min_schema.unwrap_or(LATEST_SCHEMA_VERSION as u32);
    let pubkey_bytes = hex::decode(&pubkey_hex)
        .map_err(|_| CliError::general("Không giải mã được khóa công khai"))?;

    let mut assets: BTreeMap<String, SignedAsset> = BTreeMap::new();
    let mut sum_lines: Vec<String> = Vec::with_capacity(REQUIRED_ARCH_KEYS.len());
    let mut canonical_rows: Vec<(String, String, u64, String)> =
        Vec::with_capacity(REQUIRED_ARCH_KEYS.len());

    for arch in REQUIRED_ARCH_KEYS {
        let bin_path = &binaries[arch];
        if !bin_path.is_file() {
            return Err(CliError::general(format!(
                "Không tìm thấy tệp thực thi cho {arch}: {}",
                bin_path.display()
            )));
        }
        let size_bytes = fs::metadata(bin_path)?.len();
        if !(MIN_DOWNLOAD_BYTES..=MAX_DOWNLOAD_BYTES).contains(&size_bytes) {
            return Err(CliError::general(format!(
                "Kích thước {} ({size_bytes} B) nằm ngoài giới hạn 1 MiB..=128 MiB",
                bin_path.display()
            )));
        }
        let sha256 = sha256_file_hex(bin_path)?.to_ascii_lowercase();
        let filename = release_binary_filename(arch);
        let asset_url = build_asset_url(base_url, &filename);
        validate_release_url(&asset_url, allow_local_http)?;

        let release_msg = canonical_release_payload(version, arch, &sha256);
        let sig_ed25519 = sign_ed25519_hex(&seed, release_msg.as_bytes())?;
        if !verify_ed25519_with_key(&pubkey_bytes, release_msg.as_bytes(), &sig_ed25519) {
            return Err(CliError::general(format!(
                "Tự kiểm tra chữ ký ed25519 cho {arch} thất bại"
            )));
        }

        sum_lines.push(format!("{sha256}  {filename}"));
        canonical_rows.push((
            arch.to_string(),
            asset_url.clone(),
            size_bytes,
            sha256.clone(),
        ));
        assets.insert(
            arch.to_string(),
            SignedAsset {
                url: asset_url,
                size_bytes,
                sha256,
                sig_ed25519,
            },
        );
    }

    sum_lines.sort();
    let sums_text = format!("{}\n", sum_lines.join("\n"));
    let sums_sig_hex = sign_ed25519_hex(&seed, sums_text.as_bytes())?;
    if !verify_ed25519_with_key(&pubkey_bytes, sums_text.as_bytes(), &sums_sig_hex) {
        return Err(CliError::general(
            "Tự kiểm tra chữ ký SHA256SUMS.sig thất bại",
        ));
    }

    let borrowed: Vec<(&str, &str, u64, &str)> = canonical_rows
        .iter()
        .map(|(a, u, s, h)| (a.as_str(), u.as_str(), *s, h.as_str()))
        .collect();
    let manifest_payload = canonical_manifest_payload(&CanonicalManifestFields {
        version,
        published_at_ms,
        min_compatible_schema_version: min_schema,
        assets: &borrowed,
    });
    let manifest_sig_ed25519 = sign_ed25519_hex(&seed, manifest_payload.as_bytes())?;
    if !verify_ed25519_with_key(
        &pubkey_bytes,
        manifest_payload.as_bytes(),
        &manifest_sig_ed25519,
    ) {
        return Err(CliError::general(
            "Tự kiểm tra chữ ký manifest ed25519 thất bại",
        ));
    }

    let manifest = UpdateManifestV2 {
        manifest_schema: MANIFEST_SCHEMA_V2,
        version: version.to_string(),
        channel: RELEASE_CHANNEL_STABLE.to_string(),
        published_at_ms,
        published_at: Some(format_iso8601_utc(published_at_ms / 1_000)),
        min_compatible_schema_version: min_schema,
        has_db_migration: parsed.has_db_migration,
        changelog_vi: parsed.changelog_vi,
        changelog_en: parsed.changelog_en,
        assets,
        manifest_sig_ed25519,
    };

    let sums_path = output_dir.join(SHA256SUMS_NAME);
    let sums_sig_path = output_dir.join(SHA256SUMS_SIG_NAME);
    let manifest_path = output_dir.join(MANIFEST_OUTPUT_NAME);

    write_file_checked(&sums_path, sums_text.as_bytes())?;
    write_file_checked(&sums_sig_path, format!("{sums_sig_hex}\n").as_bytes())?;
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| CliError::general(format!("Không tuần tự hóa được manifest: {e}")))?;
    write_file_checked(&manifest_path, &manifest_bytes)?;

    let outcome = ReleaseSignOutcome {
        version: version.to_string(),
        public_key_hex: pubkey_hex,
        sha256sums_path: sums_path.display().to_string(),
        sha256sums_sig_path: sums_sig_path.display().to_string(),
        manifest_path: manifest_path.display().to_string(),
        assets_count: REQUIRED_ARCH_KEYS.len(),
    };
    if json_output {
        return Ok(render_json(&outcome)?);
    }
    Ok(format!(
        "Đã ký số bản phát hành v{} (pubkey: {})\n- {}\n- {}\n- {}\n",
        outcome.version,
        outcome.public_key_hex,
        outcome.sha256sums_path,
        outcome.sha256sums_sig_path,
        outcome.manifest_path
    ))
}
