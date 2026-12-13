use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

use super::api_response::AppError;

pub const PRIMARY_RELEASE_PUBKEY_HEX: &str =
    "5415f604ecc3c826ed487ce9198b6825ba5611b5c47273bc21457df3d315b996";
pub const BACKUP_OFFLINE_PUBKEY_HEX: &str =
    "a20d7a89e467c10849f0dcf878bde78664aa9730e5cd6d75a1e77b9d43c85a59";
pub const TEST_TRUSTED_PUBKEYS_ENV: &str = "SWATCH_TEST_TRUSTED_PUBKEYS_HEX";
pub const ALLOW_TEST_KEYS_ENV: &str = "SWATCH_ALLOW_TEST_KEYS";
const ED25519_SIGNATURE_HEX_LEN: usize = 128;
const ED25519_PUBKEY_LEN: usize = 32;

fn test_keys_permitted() -> bool {
    cfg!(test)
        || std::env::var(ALLOW_TEST_KEYS_ENV).is_ok_and(|v| v == "1")
        || super::super::cli::install_manifest::resolve_lifecycle_root().is_some()
}

fn decode_pubkey(hex_key: &str) -> Option<Vec<u8>> {
    hex::decode(hex_key.trim())
        .ok()
        .filter(|bytes| bytes.len() == ED25519_PUBKEY_LEN)
}

pub fn trusted_pubkeys() -> Vec<Vec<u8>> {
    let mut keys: Vec<Vec<u8>> = [PRIMARY_RELEASE_PUBKEY_HEX, BACKUP_OFFLINE_PUBKEY_HEX]
        .iter()
        .filter_map(|k| decode_pubkey(k))
        .collect();
    if test_keys_permitted()
        && let Ok(extra) = std::env::var(TEST_TRUSTED_PUBKEYS_ENV)
    {
        keys.extend(extra.split(',').filter_map(decode_pubkey));
    }
    keys
}

pub fn verify_ed25519_with_key(pubkey: &[u8], message: &[u8], signature_hex: &str) -> bool {
    let signature_hex = signature_hex.trim();
    if signature_hex.len() != ED25519_SIGNATURE_HEX_LEN {
        return false;
    }
    let Ok(signature) = hex::decode(signature_hex) else {
        return false;
    };
    UnparsedPublicKey::new(&ED25519, pubkey)
        .verify(message, &signature)
        .is_ok()
}

pub fn verify_ed25519_any_trusted(message: &[u8], signature_hex: &str) -> bool {
    trusted_pubkeys()
        .iter()
        .any(|key| verify_ed25519_with_key(key, message, signature_hex))
}

fn keypair_from_seed_hex(seed_hex: &str) -> Result<Ed25519KeyPair, AppError> {
    let seed = hex::decode(seed_hex.trim())
        .map_err(|_| AppError::BadRequest("Khóa ký phải là chuỗi hex 64 ký tự".into()))?;
    Ed25519KeyPair::from_seed_unchecked(&seed)
        .map_err(|_| AppError::BadRequest("Khóa ký ed25519 không hợp lệ (cần seed 32 byte)".into()))
}

pub fn sign_ed25519_hex(seed_hex: &str, message: &[u8]) -> Result<String, AppError> {
    let keypair = keypair_from_seed_hex(seed_hex)?;
    Ok(hex::encode(keypair.sign(message).as_ref()))
}

pub fn derive_public_key_hex(seed_hex: &str) -> Result<String, AppError> {
    let keypair = keypair_from_seed_hex(seed_hex)?;
    Ok(hex::encode(keypair.public_key().as_ref()))
}

pub fn canonical_release_payload(version: &str, arch: &str, sha256_hex: &str) -> String {
    format!("SWATCH-RELEASE-V1:{version}:{arch}:{sha256_hex}")
}

pub struct CanonicalManifestFields<'a> {
    pub version: &'a str,
    pub published_at_ms: i64,
    pub min_compatible_schema_version: u32,
    pub assets: &'a [(&'a str, &'a str, u64, &'a str)],
}

pub fn canonical_manifest_payload(fields: &CanonicalManifestFields<'_>) -> String {
    let mut ordered: Vec<_> = fields.assets.to_vec();
    ordered.sort_by(|a, b| a.0.cmp(b.0));
    let assets = ordered
        .iter()
        .map(|(arch, url, size, sha)| format!("{arch}|{url}|{size}|{sha}"))
        .collect::<Vec<_>>()
        .join(";");
    format!(
        "SWATCH-MANIFEST-V1\nversion={}\npublished_at_ms={}\nmin_schema={}\nassets={}",
        fields.version, fields.published_at_ms, fields.min_compatible_schema_version, assets
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SEED: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    #[test]
    fn sign_then_verify_with_derived_key() {
        let pubkey = hex::decode(derive_public_key_hex(TEST_SEED).unwrap()).unwrap();
        let sig = sign_ed25519_hex(TEST_SEED, b"payload").unwrap();
        assert_eq!(sig.len(), ED25519_SIGNATURE_HEX_LEN);
        assert!(verify_ed25519_with_key(&pubkey, b"payload", &sig));
        assert!(!verify_ed25519_with_key(&pubkey, b"tampered", &sig));
    }

    #[test]
    fn rejects_malformed_signature_lengths() {
        let pubkey = hex::decode(derive_public_key_hex(TEST_SEED).unwrap()).unwrap();
        assert!(!verify_ed25519_with_key(&pubkey, b"x", "abcd"));
        assert!(!verify_ed25519_with_key(&pubkey, b"x", &"zz".repeat(64)));
    }

    #[test]
    fn embedded_keys_are_valid_32_byte_keys() {
        assert!(decode_pubkey(PRIMARY_RELEASE_PUBKEY_HEX).is_some());
        assert!(decode_pubkey(BACKUP_OFFLINE_PUBKEY_HEX).is_some());
        assert_ne!(PRIMARY_RELEASE_PUBKEY_HEX, BACKUP_OFFLINE_PUBKEY_HEX);
    }

    #[test]
    fn canonical_manifest_payload_is_order_independent() {
        let a = [
            ("linux-x86_64", "u1", 10, "s1"),
            ("linux-armv7", "u2", 20, "s2"),
        ];
        let b = [
            ("linux-armv7", "u2", 20, "s2"),
            ("linux-x86_64", "u1", 10, "s1"),
        ];
        let make = |assets: &[(&str, &str, u64, &str)]| {
            canonical_manifest_payload(&CanonicalManifestFields {
                version: "1.0.1",
                published_at_ms: 1,
                min_compatible_schema_version: 3,
                assets,
            })
        };
        assert_eq!(make(&a), make(&b));
    }
}
