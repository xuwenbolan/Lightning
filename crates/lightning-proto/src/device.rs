use crate::control::ChannelKind;
use crate::share::TicketError;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Prefix of a device code. Deliberately distinct from share tickets (`lightning://v2/`), so a
/// pasted device code can never be mistaken for something to download.
pub const DEVICE_CODE_PREFIX: &str = "lightning://device/v1/";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevicePlatform {
    Windows,
    MacOs,
    Ios,
    Android,
    Linux,
    /// Also what a platform name written by a newer version decodes to.
    #[default]
    #[serde(other)]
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

/// Stored as JSON in the `trusted_devices` table, so every field added after 0.1.0 needs
/// `#[serde(default)]`. The defaults are the cautious ones: a row that lost a toggle neither
/// accepts files on its own nor receives the clipboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub platform: DevicePlatform,
    /// Ed25519 NodeID string for iroh P2P authentication (desktop peers).
    pub iroh_node_id: Option<String>,
    /// BLAKE3 hash of Bearer token (allowed only over TLS HTTPS or explicit insecure opt-in).
    #[serde(skip_serializing)]
    pub bridge_token_hash: Option<String>,
    /// Derived 32-byte device MAC/AEAD key (hex) for zero-trust signed requests & E2EE bridge payloads.
    #[serde(skip_serializing)]
    pub bridge_key_hex: Option<String>,
    #[serde(default)]
    pub auto_accept_files: bool,
    #[serde(default)]
    pub sync_clipboard: bool,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// The device code of 0.1.0: what one desktop showed so another could add it as a trusted
/// device. Pasting one trusted the desktop behind it with no sign that the other side agreed,
/// so this version never pairs from it; it is only decoded to tell the user to create an invite
/// instead (`crate::InviteCode`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCode {
    pub node_id: String,
    pub name: String,
    #[serde(default)]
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

    /// The first device code in `text`, found as
    /// [`LightningTicket::find_in_text`](crate::LightningTicket::find_in_text) finds share
    /// links. Only to recognise one and say what to do instead.
    pub fn find_in_text(text: &str) -> Result<Self, TicketError> {
        crate::share_link::find_link(
            text,
            &[(DEVICE_CODE_PREFIX, crate::share_link::is_base64url_char)],
            Self::decode_uri,
        )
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
    /// The device answered, and said it no longer has this one as a device: it was removed on
    /// the other side. `online` is false then, since nothing can be sent to it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub not_trusted_back: bool,
    /// The last ping ran over a direct path to a local-network address. Clipboard sync
    /// between desktops happens only then (never over a relay, a proxy or the internet), so
    /// `online && !on_lan` is a desktop that gets no clipboard. Always `false` for phones,
    /// which reach the LAN bridge page instead.
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_lan: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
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
        let broken = format!("my code:\n{}\n{}", &uri[..30], &uri[30..]);
        assert_eq!(DeviceCode::find_in_text(&broken).unwrap(), code);
        assert!(crate::LightningTicket::find_in_text(&broken).is_err());
    }
}
