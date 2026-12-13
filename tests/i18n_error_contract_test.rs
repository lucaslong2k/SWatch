use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use http_body_util::BodyExt;
use serde_json::{Value, json};

use swatch::modules::hardware::smart_disk_monitor::parse_smartctl_json;
use swatch::modules::storage::storage_grant::browse_storage_locations;
use swatch::utils::api_response::{
    ALL_API_ERROR_CODES, AppError, ERR_AUTH_ACCOUNT_DISABLED, ERR_AUTH_ACCOUNT_LOCKED,
    ERR_AUTH_INVALID_CREDENTIALS, ERR_CAMERA_AUTH_FAILED, ERR_PATH_TRAVERSAL, ERR_RATE_LIMITED,
    ERR_SHARE_EXPIRED, ERR_SSRF_DNS_UNRESOLVED, ERR_SSRF_INVALID_RANGE, ERR_SSRF_PUBLIC_IP_BLOCKED,
    ERR_SSRF_RANGE_TOO_LARGE, ERR_STORAGE_IN_USE, ERR_USER_EXISTS, MUST_CHANGE_PASSWORD_CODE,
    STORAGE_PERMISSION_REQUIRED_CODE,
};
use swatch::utils::path_validator::validate_no_traversal;
use swatch::utils::ssrf_guard::{parse_scan_target_specs, validate_probe_host};

fn parse_locale_catalog(rel_path: &str) -> BTreeMap<String, String> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let content = fs::read_to_string(manifest_dir.join(rel_path))
        .unwrap_or_else(|e| panic!("Failed to read {rel_path}: {e}"));
    let mut map = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("export ")
            || trimmed == "};"
            || trimmed == "}"
        {
            continue;
        }
        let Some((lhs, rhs)) = trimmed.split_once(':') else {
            continue;
        };
        let key = lhs.trim().trim_matches('\'').trim_matches('"');
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let val_part = rhs.trim().trim_end_matches(',').trim();
        if (val_part.starts_with('\'') && val_part.ends_with('\''))
            || (val_part.starts_with('"') && val_part.ends_with('"'))
        {
            let inner = &val_part[1..val_part.len() - 1];
            map.insert(key.to_string(), inner.to_string());
        }
    }
    assert!(
        map.len() > 500,
        "Expected > 500 parsed keys in {rel_path}, got {}",
        map.len()
    );
    map
}

fn extract_placeholders(template: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end > start && end < bytes.len() && bytes[end] == b'}' {
                set.insert(template[start..end].to_string());
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    set
}

fn code_to_locale_key(code: &str) -> String {
    let stripped = code.strip_prefix("ERR_").unwrap_or(code);
    let mut out = String::from("err");
    for part in stripped.split('_').filter(|s| !s.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            for ch in chars {
                out.push(ch.to_ascii_lowercase());
            }
        }
    }
    out
}

async fn response_json(err: AppError) -> (StatusCode, Value) {
    let resp = err.into_response();
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect response body")
        .to_bytes();
    let val: Value = serde_json::from_slice(&bytes).expect("valid error JSON");
    (status, val)
}

#[tokio::test]
async fn every_app_error_variant_emits_structured_code_without_secrets() {
    let cases: Vec<(AppError, StatusCode, &str)> = vec![
        (
            AppError::BadRequest("Tên đăng nhập đã tồn tại".into()),
            StatusCode::BAD_REQUEST,
            ERR_USER_EXISTS,
        ),
        (
            AppError::Unauthorized("Tên đăng nhập hoặc mật khẩu không đúng".into()),
            StatusCode::UNAUTHORIZED,
            ERR_AUTH_INVALID_CREDENTIALS,
        ),
        (
            AppError::Forbidden("Tài khoản đã bị khóa".into()),
            StatusCode::FORBIDDEN,
            ERR_AUTH_ACCOUNT_DISABLED,
        ),
        (
            AppError::Forbidden(
                "Tài khoản chưa có mật khẩu đăng nhập. Chạy: sudo swatch passwd admin".into(),
            ),
            StatusCode::FORBIDDEN,
            ERR_AUTH_ACCOUNT_LOCKED,
        ),
        (
            AppError::MustChangePassword("Bắt buộc đổi mật khẩu".into()),
            StatusCode::FORBIDDEN,
            MUST_CHANGE_PASSWORD_CODE,
        ),
        (
            AppError::StoragePermissionRequired {
                message: "Thư mục '/mnt/hdd' chưa cấp quyền ghi".into(),
                grant_command: "sudo swatch storage grant \"/mnt/hdd\"".into(),
                path: "/mnt/hdd".into(),
            },
            StatusCode::FORBIDDEN,
            STORAGE_PERMISSION_REQUIRED_CODE,
        ),
        (
            AppError::BadRequest("Không thể xóa vùng lưu trữ đang gắn với camera".into()),
            StatusCode::BAD_REQUEST,
            ERR_STORAGE_IN_USE,
        ),
        (
            AppError::NotFound("Liên kết chia sẻ đã hết hạn".into()),
            StatusCode::NOT_FOUND,
            ERR_SHARE_EXPIRED,
        ),
        (
            AppError::Unprocessable("Không thể phân giải DNS cho 'bad-cam.local': nxdomain".into()),
            StatusCode::UNPROCESSABLE_ENTITY,
            ERR_SSRF_DNS_UNRESOLVED,
        ),
        (
            AppError::Conflict("Xung đột".into()),
            StatusCode::CONFLICT,
            "ERR_CONFLICT",
        ),
        (
            AppError::TooManyRequests("Quá nhiều yêu cầu".into()),
            StatusCode::TOO_MANY_REQUESTS,
            ERR_RATE_LIMITED,
        ),
        (
            AppError::BadGateway("ONVIF 401 Unauthorized: sai tài khoản".into()),
            StatusCode::BAD_GATEWAY,
            ERR_CAMERA_AUTH_FAILED,
        ),
        (
            AppError::ServiceUnavailable("Dịch vụ tạm nghỉ".into()),
            StatusCode::SERVICE_UNAVAILABLE,
            "ERR_SERVICE_UNAVAILABLE",
        ),
        (
            AppError::LockBusy("Đang bận cập nhật".into()),
            StatusCode::LOCKED,
            "ERR_UPDATE_LOCK_BUSY",
        ),
        (
            AppError::Internal("secret_password=hunter2 db error".into()),
            StatusCode::INTERNAL_SERVER_ERROR,
            "ERR_INTERNAL",
        ),
        (
            AppError::coded_params(
                StatusCode::BAD_REQUEST,
                ERR_SSRF_RANGE_TOO_LARGE,
                json!({ "max": 1024 }),
                "Dải IP vượt quá giới hạn 1024",
            ),
            StatusCode::BAD_REQUEST,
            ERR_SSRF_RANGE_TOO_LARGE,
        ),
    ];

    for (err, expected_status, expected_code) in cases {
        let (status, body) = response_json(err).await;
        assert_eq!(status, expected_status);
        assert_eq!(body["success"], Value::Bool(false));
        let code = body["code"]
            .as_str()
            .expect("code must be present on error");
        assert_eq!(code, expected_code);
        assert!(
            code.len() >= 3
                && code.len() <= 64
                && code
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
            "Invalid code format: {code}"
        );
        let serialized = body.to_string();
        assert!(
            !serialized.contains("hunter2"),
            "Internal secrets must never leak into API response"
        );
    }

    // Verify StoragePermissionRequired includes safe params.path
    let (_, perm_body) = response_json(AppError::StoragePermissionRequired {
        message: "Thư mục '/mnt/hdd' chưa cấp quyền ghi".into(),
        grant_command: "sudo swatch storage grant \"/mnt/hdd\"".into(),
        path: "/mnt/hdd".into(),
    })
    .await;
    assert_eq!(
        perm_body["params"]["path"],
        Value::String("/mnt/hdd".into())
    );

    // Verify SSRF & path validator integration emits exact domain codes
    let pub_err = validate_probe_host("8.8.8.8").unwrap_err();
    let (pub_st, pub_body) = response_json(pub_err).await;
    assert_eq!(pub_st, StatusCode::FORBIDDEN);
    assert_eq!(
        pub_body["code"],
        Value::String(ERR_SSRF_PUBLIC_IP_BLOCKED.into())
    );

    let range_err = parse_scan_target_specs("192.168.1.50-10").unwrap_err();
    let (range_st, range_body) = response_json(range_err).await;
    assert_eq!(range_st, StatusCode::BAD_REQUEST);
    assert_eq!(
        range_body["code"],
        Value::String(ERR_SSRF_INVALID_RANGE.into())
    );

    let trav_err = validate_no_traversal("/mnt/hdd/../../etc/passwd").unwrap_err();
    let (_, trav_body) = response_json(trav_err).await;
    assert_eq!(trav_body["code"], Value::String(ERR_PATH_TRAVERSAL.into()));
}

#[test]
fn storage_suggestions_and_smart_reports_emit_structured_localization_keys() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let browse = browse_storage_locations(tmp.path(), None).expect("browse storage");
    let default_entry = browse
        .suggested_roots
        .iter()
        .find(|e| e.kind == "default" && e.name == "Default Recordings")
        .expect("default recordings suggested entry");
    assert_eq!(default_entry.label_key, Some("storageSuggestedDefault"));

    // S.M.A.R.T invalid JSON
    let invalid = parse_smartctl_json(
        "/dev/sda",
        vec!["/mnt/hdd".into()],
        Some(1),
        "not json",
        "",
        0,
    );
    assert_eq!(invalid.message_key, Some("smartInvalidJson"));

    // S.M.A.R.T multi-warning (threshold + bad sectors + high temp)
    let warn_json = r#"{
        "model_name": "TestDrive",
        "smart_status": {"passed": true},
        "temperature": {"current": 61},
        "ata_smart_attributes": {"table": [{"id": 5, "raw": {"value": 4}}]}
    }"#;
    let warn = parse_smartctl_json("/dev/sda", vec![], Some(0x08), warn_json, "", 0);
    assert_eq!(warn.status, "warning");
    assert_eq!(warn.message_items.len(), 3);
    assert_eq!(warn.message_items[0].key, "smartThresholdExceeded");
    assert_eq!(warn.message_items[1].key, "smartBadSectors");
    assert_eq!(
        warn.message_items[1]
            .params
            .as_ref()
            .and_then(|m| m.get("count")),
        Some(&json!(4))
    );
    assert_eq!(warn.message_items[2].key, "smartHighTemp");
    assert_eq!(
        warn.message_items[2]
            .params
            .as_ref()
            .and_then(|m| m.get("temp")),
        Some(&json!(61))
    );
}

#[test]
fn all_backend_i18n_keys_exist_in_both_vi_and_en_catalogs_and_build_gate_wired() {
    let vi = parse_locale_catalog("web/src/locales/vi.js");
    let en = parse_locale_catalog("web/src/locales/en.js");

    // 1. Check 100% parity between vi.js and en.js
    for key in vi.keys() {
        assert!(en.contains_key(key), "Missing key in en.js: {key}");
        assert_eq!(
            extract_placeholders(&vi[key]),
            extract_placeholders(&en[key]),
            "Placeholder mismatch between vi.js and en.js for key: {key}"
        );
    }
    for key in en.keys() {
        assert!(vi.contains_key(key), "Missing key in vi.js: {key}");
    }

    // 2. Check EVERY backend error code maps to an existing VI/EN locale key
    for code in ALL_API_ERROR_CODES {
        let locale_key = code_to_locale_key(code);
        assert!(
            vi.contains_key(&locale_key),
            "Backend error code {code} -> missing VI key {locale_key}"
        );
        assert!(
            en.contains_key(&locale_key),
            "Backend error code {code} -> missing EN key {locale_key}"
        );
    }

    // 3. Check storage suggestion, S.M.A.R.T, and notification test keys exist in VI/EN
    let required_backend_keys = [
        "storageSuggestedDefault",
        "storageSuggestedSystem",
        "storageSuggestedHome",
        "smartStatusOk",
        "smartInvalidJson",
        "smartDiskFailing",
        "smartThresholdExceeded",
        "smartBadSectors",
        "smartHighTemp",
        "smartUnavailable",
        "notifTestChannelSent",
    ];
    for key in required_backend_keys {
        assert!(vi.contains_key(key), "Missing backend key in vi.js: {key}");
        assert!(en.contains_key(key), "Missing backend key in en.js: {key}");
    }

    // 4. Verify hard-blocking frontend i18n guard is present and wired into web/package.json build
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(
        manifest_dir.join("web/scripts/checkI18n.mjs").is_file(),
        "web/scripts/checkI18n.mjs must exist"
    );
    let pkg_raw =
        fs::read_to_string(manifest_dir.join("web/package.json")).expect("read web/package.json");
    let pkg: Value = serde_json::from_str(&pkg_raw).expect("parse web/package.json");
    assert_eq!(
        pkg["scripts"]["check:i18n"].as_str(),
        Some("node scripts/checkI18n.mjs")
    );
    let build_script = pkg["scripts"]["build"].as_str().unwrap_or("");
    assert!(
        build_script.contains("check:i18n"),
        "web/package.json build script must enforce check:i18n gate"
    );
}
