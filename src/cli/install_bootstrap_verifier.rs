use std::fs;
use std::path::Path;

use crate::utils::crypto_helper::sha256_file_hex;
use crate::utils::ed25519_verifier::verify_ed25519_any_trusted;

use super::cli_exit_codes::CliError;

const RAW_SIGNATURE_LEN: usize = 64;

fn signature_as_hex(raw: &[u8]) -> String {
    if raw.len() == RAW_SIGNATURE_LEN {
        hex::encode(raw)
    } else {
        String::from_utf8_lossy(raw).trim().to_string()
    }
}

pub fn verify_bootstrap(sums_path: &Path, sig_path: &Path, binary: &Path) -> Result<(), CliError> {
    let sums = fs::read(sums_path)?;
    let signature = signature_as_hex(&fs::read(sig_path)?);
    if !verify_ed25519_any_trusted(&sums, &signature) {
        return Err(CliError::general(
            "Chữ ký ed25519 của SHA256SUMS không hợp lệ: dừng cài đặt, chưa ghi bất kỳ tệp hệ thống nào.",
        ));
    }
    let digest = sha256_file_hex(binary)?;
    let listed = String::from_utf8_lossy(&sums).lines().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|hash| hash.eq_ignore_ascii_case(&digest))
    });
    if listed {
        Ok(())
    } else {
        Err(CliError::general(format!(
            "Mã băm SHA-256 của tệp thực thi ({digest}) không có trong SHA256SUMS đã ký: dừng cài đặt."
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::ed25519_verifier::{derive_public_key_hex, sign_ed25519_hex};

    const SEED: &str = "0101010101010101010101010101010101010101010101010101010101010101";

    fn with_test_key<T>(f: impl FnOnce() -> T) -> T {
        let pubkey = derive_public_key_hex(SEED).unwrap();
        unsafe {
            std::env::set_var(
                crate::utils::ed25519_verifier::TEST_TRUSTED_PUBKEYS_ENV,
                pubkey,
            );
        }
        f()
    }

    #[test]
    fn accepts_signed_sums_listing_binary_and_rejects_tampering() {
        with_test_key(|| {
            let dir = tempfile::tempdir().unwrap();
            let binary = dir.path().join("swatch");
            fs::write(&binary, b"binary-bytes").unwrap();
            let digest = sha256_file_hex(&binary).unwrap();
            let sums = format!("{digest}  swatch-linux-x86_64\n");
            let sums_path = dir.path().join("SHA256SUMS");
            let sig_path = dir.path().join("SHA256SUMS.sig");
            fs::write(&sums_path, &sums).unwrap();
            fs::write(&sig_path, sign_ed25519_hex(SEED, sums.as_bytes()).unwrap()).unwrap();
            verify_bootstrap(&sums_path, &sig_path, &binary).unwrap();

            fs::write(&binary, b"tampered").unwrap();
            assert!(verify_bootstrap(&sums_path, &sig_path, &binary).is_err());

            fs::write(&sums_path, format!("{digest}  other\n")).unwrap();
            assert!(verify_bootstrap(&sums_path, &sig_path, &binary).is_err());
        });
    }
}
