use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::{Aead, KeyInit};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation};
use rand::distributions::Alphanumeric;
use rand::{Rng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use super::api_response::AppError;
use super::time_formatter::unix_now_secs;

const ARGON2_MEMORY_KIB: u32 = 19_456;
const ARGON2_TIME_COST: u32 = 2;
const ARGON2_PARALLELISM: u32 = 1;
const ARGON2_MAX_CONCURRENT: usize = 2;

static ARGON2_SEMAPHORE: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(ARGON2_MAX_CONCURRENT));

fn argon2() -> Argon2<'static> {
    let params = Params::new(
        ARGON2_MEMORY_KIB,
        ARGON2_TIME_COST,
        ARGON2_PARALLELISM,
        None,
    )
    .expect("valid argon2 params");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

fn internal<E: std::fmt::Display>(err: E) -> AppError {
    AppError::Internal(err.to_string())
}

pub async fn hash_password(password: &str) -> Result<String, AppError> {
    let _permit = ARGON2_SEMAPHORE.acquire().await.map_err(internal)?;
    let password = password.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut salt_bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut salt_bytes);
        let salt = SaltString::encode_b64(&salt_bytes).map_err(internal)?;
        argon2()
            .hash_password(password.as_bytes(), &salt)
            .map(|hash| hash.to_string())
            .map_err(internal)
    })
    .await
    .map_err(internal)?
}

pub async fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(_permit) = ARGON2_SEMAPHORE.acquire().await else {
        return false;
    };
    let (password, hash) = (password.to_owned(), hash.to_owned());
    tokio::task::spawn_blocking(move || {
        PasswordHash::new(&hash)
            .map(|parsed| {
                argon2()
                    .verify_password(password.as_bytes(), &parsed)
                    .is_ok()
            })
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

fn cipher_from_hex(key_hex: &str) -> Result<Aes256Gcm, AppError> {
    let key = hex::decode(key_hex).map_err(internal)?;
    Aes256Gcm::new_from_slice(&key).map_err(internal)
}

pub fn encrypt_secret(key_hex: &str, plaintext: &str) -> Result<String, AppError> {
    let cipher = cipher_from_hex(key_hex)?;
    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let ciphertext = cipher
        .encrypt(GenericArray::from_slice(&nonce_bytes), plaintext.as_bytes())
        .map_err(|_| AppError::Internal("Mã hóa bí mật thất bại".into()))?;
    let mut blob = nonce_bytes.to_vec();
    blob.extend_from_slice(&ciphertext);
    Ok(B64.encode(blob))
}

pub fn decrypt_secret(key_hex: &str, encoded: &str) -> Result<String, AppError> {
    if encoded.is_empty() {
        return Ok(String::new());
    }
    let cipher = cipher_from_hex(key_hex)?;
    let blob = B64.decode(encoded).map_err(internal)?;
    if blob.len() < 13 {
        return Err(AppError::Internal("Dữ liệu mã hóa không hợp lệ".into()));
    }
    let (nonce_bytes, ciphertext) = blob.split_at(12);
    let plaintext = cipher
        .decrypt(GenericArray::from_slice(nonce_bytes), ciphertext)
        .map_err(|_| AppError::Internal("Giải mã bí mật thất bại".into()))?;
    String::from_utf8(plaintext).map_err(internal)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct JwtClaims {
    pub sub: i64,
    pub username: String,
    pub role: String,
    pub exp: usize,
    #[serde(default)]
    pub local_cli: bool,
}

fn encode_jwt(
    secret: &str,
    user_id: i64,
    username: &str,
    role: &str,
    ttl_secs: i64,
    local_cli: bool,
) -> Result<String, AppError> {
    let claims = JwtClaims {
        sub: user_id,
        username: username.to_string(),
        role: role.to_string(),
        exp: (unix_now_secs() + ttl_secs) as usize,
        local_cli,
    };
    jsonwebtoken::encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(internal)
}

pub fn create_jwt(
    secret: &str,
    user_id: i64,
    username: &str,
    role: &str,
    ttl_secs: i64,
) -> Result<String, AppError> {
    encode_jwt(secret, user_id, username, role, ttl_secs, false)
}

pub fn create_local_cli_jwt(
    secret: &str,
    user_id: i64,
    username: &str,
    role: &str,
    ttl_secs: i64,
) -> Result<String, AppError> {
    encode_jwt(secret, user_id, username, role, ttl_secs, true)
}

pub fn verify_jwt(secret: &str, token: &str) -> Result<JwtClaims, AppError> {
    let data = jsonwebtoken::decode::<JwtClaims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &Validation::default(),
    )
    .map_err(|_| AppError::Unauthorized("Phiên đăng nhập không hợp lệ hoặc đã hết hạn".into()))?;
    Ok(data.claims)
}

pub fn random_hex(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

pub fn random_alphanumeric(len: usize) -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(len)
        .map(char::from)
        .collect()
}

pub fn generate_api_key() -> (String, String, String) {
    let prefix_id = random_alphanumeric(8);
    let key_prefix = format!("swk_{prefix_id}");
    let secret = random_alphanumeric(32);
    let full_key = format!("{key_prefix}_{secret}");
    let key_hash = sha256_hex(full_key.as_bytes());
    (full_key, key_prefix, key_hash)
}

pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn sha256_hex(input: &[u8]) -> String {
    hex::encode(sha256_bytes(input))
}

pub fn sha256_file_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub const SECRET_MASK: &str = "••••••••";

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut normalized_key = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let mut h = Sha256::new();
        h.update(key);
        let digest = h.finalize();
        normalized_key[..32].copy_from_slice(&digest);
    } else {
        normalized_key[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= normalized_key[i];
        opad[i] ^= normalized_key[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();

    let mut res = [0u8; 32];
    res.copy_from_slice(&out);
    res
}

pub fn hmac_sha256_hex(key: &[u8], data: &[u8]) -> String {
    hex::encode(hmac_sha256(key, data))
}

pub fn is_secret_field_name(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "api_key"
            | "bot_token"
            | "access_token"
            | "refresh_token"
            | "secret"
            | "secret_key"
            | "secret_access_key"
            | "auth_token"
            | "bridge_token"
            | "password"
            | "token"
    )
}

fn is_masked_or_empty(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => {
            let t = s.trim();
            t.is_empty() || t == SECRET_MASK || t == "********"
        }
        _ => false,
    }
}

pub fn mask_secret_fields(val: &serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if is_secret_field_name(k) {
                    match v {
                        serde_json::Value::String(s) if !s.trim().is_empty() => {
                            out.insert(
                                k.clone(),
                                serde_json::Value::String(SECRET_MASK.to_string()),
                            );
                        }
                        _ => {
                            out.insert(k.clone(), v.clone());
                        }
                    }
                } else {
                    out.insert(k.clone(), mask_secret_fields(v));
                }
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(mask_secret_fields).collect())
        }
        _ => val.clone(),
    }
}

pub fn merge_preserved_secrets(new_cfg: &mut serde_json::Value, existing_cfg: &serde_json::Value) {
    let (Some(new_map), Some(old_map)) = (new_cfg.as_object_mut(), existing_cfg.as_object()) else {
        return;
    };
    for (k, old_val) in old_map {
        if is_secret_field_name(k) {
            let should_keep = new_map.get(k).is_none_or(is_masked_or_empty);
            if should_keep {
                new_map.insert(k.clone(), old_val.clone());
            }
        } else if let Some(new_child) = new_map.get_mut(k)
            && new_child.is_object()
            && old_val.is_object()
        {
            merge_preserved_secrets(new_child, old_val);
        }
    }
}

pub fn redact_url_credentials(input: &str) -> String {
    let mut text = redact_url_userinfo(input);
    text = redact_telegram_bot_token(&text);
    redact_sensitive_query_params(&text)
}

fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = scheme_pos + 3;
        out.push_str(&rest[..after_scheme]);
        let tail = &rest[after_scheme..];
        let auth_end = tail
            .find([
                '/', '?', '#', ' ', '\t', '\r', '\n', '"', '\'', ')', ']', '>',
            ])
            .unwrap_or(tail.len());
        let authority = &tail[..auth_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("***@");
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
        rest = &tail[auth_end..];
    }
    out.push_str(rest);
    out
}

fn redact_telegram_bot_token(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("/bot") {
        let after_bot = pos + 4;
        let tail = &rest[after_bot..];
        let seg_end = tail
            .find(['/', '?', ' ', '"', '\'', '\r', '\n'])
            .unwrap_or(tail.len());
        let segment = &tail[..seg_end];
        if segment.contains(':')
            && segment
                .chars()
                .take_while(|c| *c != ':')
                .all(|c| c.is_ascii_digit())
        {
            out.push_str(&rest[..after_bot]);
            out.push_str("***");
            rest = &tail[seg_end..];
        } else {
            out.push_str(&rest[..after_bot]);
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

fn redact_sensitive_query_params(input: &str) -> String {
    const KEYS: [&str; 6] = [
        "token=",
        "api_key=",
        "ticket=",
        "password=",
        "secret=",
        "access_token=",
    ];
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;
    let bytes = input.as_bytes();
    while idx < bytes.len() {
        let slice = &input[idx..];
        let prev_is_delim = idx == 0 || matches!(bytes[idx - 1], b'?' | b'&');
        let matched = if prev_is_delim {
            KEYS.iter().find(|k| {
                slice
                    .as_bytes()
                    .get(..k.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(k.as_bytes()))
            })
        } else {
            None
        };
        if let Some(key) = matched {
            let key_len = key.len();
            out.push_str(&slice[..key_len]);
            out.push_str("***");
            let val_tail = &slice[key_len..];
            let val_end = val_tail
                .find(['&', '#', ' ', '\t', '\r', '\n', '"', '\'', ')', ']', '>'])
                .unwrap_or(val_tail.len());
            idx += key_len + val_end;
        } else if let Some(ch) = slice.chars().next() {
            out.push(ch);
            idx += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verifies_rfc2104_hmac_sha256_and_secret_masking() {
        let hex = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(hex::encode(sha256_bytes(b"swatch")), sha256_hex(b"swatch"));

        let raw = json!({
            "endpoint": "https://r2.example.com",
            "access_key_id": "AKIA_VISIBLE",
            "secret_access_key": "super_secret_value",
            "bot_token": "12345:AAABBB"
        });
        let masked = mask_secret_fields(&raw);
        assert_eq!(masked["access_key_id"], "AKIA_VISIBLE");
        assert_eq!(masked["secret_access_key"], SECRET_MASK);
        assert_eq!(masked["bot_token"], SECRET_MASK);

        let mut incoming = json!({
            "endpoint": "https://r2.example.com",
            "secret_access_key": SECRET_MASK,
            "bot_token": ""
        });
        merge_preserved_secrets(&mut incoming, &raw);
        assert_eq!(incoming["secret_access_key"], "super_secret_value");
        assert_eq!(incoming["bot_token"], "12345:AAABBB");

        let redacted_rtsp = redact_url_credentials(
            "RTSP failed for rtsp://admin:SuperSecret!@192.168.1.50:554/stream1?token=jwt123&stream=main",
        );
        assert!(!redacted_rtsp.contains("SuperSecret!"));
        assert!(!redacted_rtsp.contains("jwt123"));
        assert!(
            redacted_rtsp.contains("rtsp://***@192.168.1.50:554/stream1?token=***&stream=main")
        );

        let redacted_tg = redact_url_credentials(
            "POST https://api.telegram.org/bot123456:SECRET_BOT_TOKEN/sendPhoto?api_key=swk_abc",
        );
        assert!(!redacted_tg.contains("SECRET_BOT_TOKEN"));
        assert!(!redacted_tg.contains("swk_abc"));
        assert!(redacted_tg.contains("/bot***/sendPhoto?api_key=***"));
        assert_eq!(
            redact_url_credentials("Lỗi kết nối rtsp://admin:pass123@10.0.0.5/stream?token=abc"),
            "Lỗi kết nối rtsp://***@10.0.0.5/stream?token=***"
        );
    }
}
