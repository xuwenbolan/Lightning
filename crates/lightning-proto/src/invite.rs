//! Invites: how two devices become each other's trusted devices, or two people each other's
//! contacts, with one code pasted (or scanned) in one direction.
//!
//! The inviter shows a code carrying its node id and a one-time secret that only it knows and
//! only for a few minutes. The joiner dials that node id over the control channel and sends a
//! `PairRequest` with the secret; the inviter checks it and stores the joiner, the joiner
//! stores the inviter when the answer is yes. Both users acted: one created the invite, the
//! other confirmed it.

use crate::contact::Contact;
use crate::device::{DevicePlatform, TrustedDevice};
use crate::share::TicketError;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Prefix of an invite code. Distinct from share links (`lightning://v2/`) and from the device
/// codes of 0.1.0 (`lightning://device/v1/`).
pub const INVITE_PREFIX: &str = "lightning://invite/v1/";

/// What a successful pairing makes of the other side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairKind {
    /// One of the user's own devices: files without asking, clipboard sync.
    Device,
    /// Another person: they may send requests, the user decides what to accept.
    Person,
}

/// The payload of an invite code. Everything in it but `secret` is display text and a node
/// id to dial; the secret is what the inviter checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteCode {
    pub node_id: String,
    /// Which of the inviter's invites this is; sent back with the secret.
    pub invite_id: Uuid,
    /// The inviter's name. Absent when the inviter does not share its identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub platform: DevicePlatform,
    pub kind: PairKind,
    /// 128 random bits, hex. Single use, and only the inviter's memory holds it.
    pub secret: String,
    pub expires_at: DateTime<Utc>,
}

impl InviteCode {
    pub fn encode_uri(&self) -> Result<String, TicketError> {
        let json = serde_json::to_vec(self)?;
        Ok(format!("{INVITE_PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
    }

    pub fn decode_uri(uri: &str) -> Result<Self, TicketError> {
        let payload = uri
            .trim()
            .strip_prefix(INVITE_PREFIX)
            .ok_or(TicketError::InvalidPrefix)?;
        let bytes = URL_SAFE_NO_PAD.decode(payload)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// The first invite in `text` that decodes: one pasted with the message it came in, in
    /// angle brackets, or broken over lines by a chat app (as
    /// [`LightningTicket::find_in_text`](crate::LightningTicket::find_in_text) does for share
    /// links, with the same bounds).
    pub fn find_in_text(text: &str) -> Result<Self, TicketError> {
        crate::share_link::find_link(
            text,
            &[(INVITE_PREFIX, crate::share_link::is_base64url_char)],
            Self::decode_uri,
        )
    }
}

/// Who an invite paired this device with, as it is now stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairedPeer {
    Device(TrustedDevice),
    Person(Contact),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invite_is_neither_a_share_link_nor_a_device_code() {
        let invite = InviteCode {
            node_id: "abc123".into(),
            invite_id: Uuid::nil(),
            name: Some("Anna's Mac".into()),
            platform: DevicePlatform::MacOs,
            kind: PairKind::Person,
            secret: "AAAAAAAAAAAAAAAAAAAAAA".into(),
            expires_at: Utc::now(),
        };
        let uri = invite.encode_uri().unwrap();
        assert!(uri.starts_with(INVITE_PREFIX));
        assert_eq!(InviteCode::decode_uri(&uri).unwrap(), invite);
        assert!(crate::LightningTicket::decode_uri(&uri).is_err());
        assert!(crate::DeviceCode::decode_uri(&uri).is_err());
        assert!(InviteCode::decode_uri("lightning://device/v1/e30").is_err());

        // Found where people paste it: in a message, broken by a chat app, in any case.
        let (head, tail) = uri.split_at(INVITE_PREFIX.len() + 20);
        for text in [
            format!("Add me: {uri} (expires in 10 min)"),
            format!("<{uri}>"),
            format!("{head}\n{tail}\nthanks"),
            format!(
                "{}{}",
                INVITE_PREFIX.to_uppercase(),
                &uri[INVITE_PREFIX.len()..]
            ),
        ] {
            assert_eq!(InviteCode::find_in_text(&text).unwrap(), invite, "{text}");
        }
        assert!(InviteCode::find_in_text("no invite here").is_err());
        assert!(crate::LightningTicket::find_in_text(&uri).is_err());

        let anonymous = InviteCode {
            name: None,
            ..invite
        };
        let json = serde_json::to_value(&anonymous).unwrap();
        assert!(json.get("name").is_none());
        assert_eq!(json["kind"], "person");
    }
}
