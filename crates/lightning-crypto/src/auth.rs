use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use subtle::ConstantTimeEq;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("password hashing failed: {0}")]
    PasswordHash(String),
}

/// Hash a share access password using Argon2id.
pub fn hash_password(password: &str) -> Result<String, AuthError> {
    let mut salt_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt_bytes);
    let salt =
        SaltString::encode_b64(&salt_bytes).map_err(|e| AuthError::PasswordHash(e.to_string()))?;
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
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
    rand::thread_rng().fill_bytes(&mut bytes);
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

/// Compute a keyed BLAKE3 MAC over HTTP request metadata + body hash for zero-trust LAN requests.
pub fn sign_bridge_request(
    key: &[u8; 32],
    method: &str,
    path: &str,
    timestamp: i64,
    nonce: &str,
    body: &[u8],
) -> String {
    let body_hash = blake3::hash(body).to_hex();
    let canonical = format!("{method}\n{path}\n{timestamp}\n{nonce}\n{body_hash}");
    blake3::keyed_hash(key, canonical.as_bytes())
        .to_hex()
        .to_string()
}

/// Verify a keyed BLAKE3 request signature in constant time.
pub fn verify_bridge_request(
    key: &[u8; 32],
    method: &str,
    path: &str,
    timestamp: i64,
    nonce: &str,
    body: &[u8],
    provided_sig_hex: &str,
) -> bool {
    let expected = sign_bridge_request(key, method, path, timestamp, nonce, body);
    if expected.len() != provided_sig_hex.len() {
        return false;
    }
    bool::from(expected.as_bytes().ct_eq(provided_sig_hex.as_bytes()))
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
    fn pairing_token_verify() {
        let token = generate_pairing_token();
        let digest = hash_token(&token);
        assert!(verify_token(&token, &digest));
        assert!(!verify_token("invalid-token", &digest));
    }

    #[test]
    fn bridge_request_signature_roundtrip() {
        let secret = generate_pairing_token();
        let key = derive_device_key(&secret);
        let sig = sign_bridge_request(&key, "POST", "/api/v1/clipboard", 1700000000, "n1", b"hi");
        assert!(verify_bridge_request(
            &key,
            "POST",
            "/api/v1/clipboard",
            1700000000,
            "n1",
            b"hi",
            &sig
        ));
        assert!(!verify_bridge_request(
            &key,
            "POST",
            "/api/v1/clipboard",
            1700000000,
            "n1",
            b"tampered",
            &sig
        ));
    }
}
