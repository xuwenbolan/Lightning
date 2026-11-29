use crate::control::ChannelKind;
use crate::share::TicketError;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Prefix of a device code. Deliberately distinct from share tickets (`lightning://v2/`), so a
/// pasted device code can never be mistaken for something to download.
pub const DEVICE_CODE_PREFIX: &str = "lightning://device/v1/";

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
    Android,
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
        } else if cfg!(target_os = "android") {
            Self::Android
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

/// What one desktop shows so another can add it as a trusted device. Pairing is mutual: each side
/// pastes the other's code, so neither can make itself trusted unilaterally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCode {
    pub node_id: String,
    pub name: String,
    pub platform: DevicePlatform,
}

impl DeviceCode {
    pub fn encode_uri(&self) -> Result<String, TicketError> {
        let json = serde_json::to_vec(self)?;
        Ok(format!(
            "{DEVICE_CODE_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(json)
        ))
    }

    pub fn decode_uri(uri: &str) -> Result<Self, TicketError> {
        let payload = uri
            .trim()
            .strip_prefix(DEVICE_CODE_PREFIX)
            .ok_or(TicketError::InvalidPrefix)?;
        let bytes = URL_SAFE_NO_PAD.decode(payload)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

/// Live reachability of a trusted device, as last measured by this node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePresence {
    pub device_id: Uuid,
    pub online: bool,
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
    pub checked_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_code_roundtrip_and_is_not_a_share_ticket() {
        let code = DeviceCode {
            node_id: "abc123".into(),
            name: "MacBook Pro".into(),
            platform: DevicePlatform::MacOs,
        };
        let uri = code.encode_uri().unwrap();
        assert!(uri.starts_with(DEVICE_CODE_PREFIX));
        assert_eq!(DeviceCode::decode_uri(&uri).unwrap(), code);
        assert!(crate::LightningTicket::decode_uri(&uri).is_err());
        assert!(DeviceCode::decode_uri("lightning://v2/abc").is_err());
    }
}
