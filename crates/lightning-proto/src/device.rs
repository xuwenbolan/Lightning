use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustLevel {
    Trusted,
    Guest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevicePlatform {
    Windows,
    MacOs,
    Ios,
    Linux,
    Unknown,
}

impl DevicePlatform {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "ios") {
            Self::Ios
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Unknown
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub id: Uuid,
    pub name: String,
    pub platform: DevicePlatform,
    /// Ed25519 NodeID string for iroh P2P authentication (desktop peers).
    pub iroh_node_id: Option<String>,
    /// BLAKE3 hash of Bearer token (allowed only over TLS HTTPS or explicit insecure opt-in).
    #[serde(skip_serializing)]
    pub bridge_token_hash: Option<String>,
    /// Derived 32-byte device MAC/AEAD key (hex) for zero-trust signed requests & E2EE bridge payloads.
    #[serde(skip_serializing)]
    pub bridge_key_hex: Option<String>,
    pub auto_accept_files: bool,
    pub sync_clipboard: bool,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}
