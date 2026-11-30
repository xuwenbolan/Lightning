use argon2::{
    password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier},
    Argon2,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use subtle::ConstantTimeEq;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("password hashing failed: {0}")]
    PasswordHash(String),
}

/// Hash a share access password using Argon2id (default parameters, a random 16-byte salt from
/// the operating system).
pub fn hash_password(password: &str) -> Result<String, AuthError> {
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| AuthError::PasswordHash(e.to_string()))?;
    Ok(hash.to_string())
}

/// Verify a plaintext password against an Argon2id PHC hash string.
pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Generate a 256-bit cryptographically random pairing token (URL-safe base64).
pub fn generate_pairing_token() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Hash a high-entropy bearer token with BLAKE3 for storage.
pub fn hash_token(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

/// Verify a bearer token against its stored BLAKE3 hex hash in constant time.
pub fn verify_token(token: &str, expected_hash_hex: &str) -> bool {
    let actual = hash_token(token);
    if actual.len() != expected_hash_hex.len() {
        return false;
    }
    bool::from(actual.as_bytes().ct_eq(expected_hash_hex.as_bytes()))
}

/// Derive a 32-byte MAC/AEAD key from a paired device secret token using BLAKE3 key derivation.
pub fn derive_device_key(shared_secret: &str) -> [u8; 32] {
    blake3::derive_key(
        "lightning-v2-lan-bridge-device-key",
        shared_secret.as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_and_verify() {
        let hashed = hash_password("s3cr3t-pass").expect("hash");
        assert!(verify_password("s3cr3t-pass", &hashed));
        assert!(!verify_password("wrong-pass", &hashed));
    }

    #[test]
    fn hashes_from_earlier_versions_still_verify() {
        // Made by argon2 0.5 (Lightning 0.1.0), which share passwords in existing databases
        // were hashed with.
        let stored = "$argon2id$v=19$m=19456,t=2,p=1$BwcHBwcHBwcHBwcHBwcHBw$cTLmpgKLeruU6za+t2cUZ3fNfHVCYhGoJ8inpcUNcwc";
        assert!(verify_password("correct horse", stored));
        assert!(!verify_password("correct horsE", stored));
        assert!(hash_password("x")
            .unwrap()
            .starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
    }

    #[test]
    fn pairing_token_verify() {
        let token = generate_pairing_token();
        let digest = hash_token(&token);
        assert!(verify_token(&token, &digest));
        assert!(!verify_token("invalid-token", &digest));
    }
}
