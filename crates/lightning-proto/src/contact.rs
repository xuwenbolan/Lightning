//! People: other humans this device has exchanged files with, or added on purpose.
//!
//! Contacts are a circle of their own, apart from the user's trusted devices
//! (`TrustedDevice`): a contact never gets the clipboard, never receives files without being
//! asked (unless the user turns that on for them) and is never trusted at the data layer. A node
//! id is a device or a contact, never both.

use crate::control::ChannelKind;
use crate::device::DevicePlatform;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Stored as JSON in the `contacts` table, so every field added later needs `#[serde(default)]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    pub id: Uuid,
    /// Who they are: the iroh node id of their device. Unique among contacts and devices.
    pub node_id: String,
    /// What this user calls them. Starts as the name they gave; a rename by the user sticks.
    pub name: String,
    /// The name they last gave themselves (sanitised). When it differs from `name`, the UI
    /// can show that they now call themselves something else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asserted_name: Option<String>,
    #[serde(default)]
    pub platform: DevicePlatform,
    #[serde(default)]
    pub state: ContactState,
    #[serde(default)]
    pub origin: ContactOrigin,
    /// Files from them are taken without asking (within limits). Off unless the user turns
    /// it on for this person.
    #[serde(default)]
    pub auto_accept: bool,
    pub created_at: DateTime<Utc>,
    /// The last finished transfer with them, either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_transfer_at: Option<DateTime<Utc>>,
    /// The last time their device answered this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<DateTime<Utc>>,
}

/// Whether one of the user's People is online, as this device last measured it: a ping,
/// which their device answers only for people it has accepted too (and only while it
/// shares its presence). Only accepted contacts have one. Not stored: it lives as long as
/// the app runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactPresence {
    pub contact_id: Uuid,
    /// Answered the last ping. `false` also when they hide their presence, have not added
    /// this user, or blocked them: the answer looks the same, on purpose.
    pub online: bool,
    /// The way the last answer came: `lan_direct`, `p2p_direct` or `relay`; `unknown` when
    /// offline.
    #[serde(default)]
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactState {
    /// Remembered from a transfer; the user has not added them. Pruned when idle.
    #[default]
    Suggested,
    /// In the user's People.
    Accepted,
    /// Everything from them is refused, silently.
    Blocked,
}

impl ContactState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Suggested => "suggested",
            Self::Accepted => "accepted",
            Self::Blocked => "blocked",
        }
    }
}

/// How this device first came to know them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactOrigin {
    /// This user downloaded a link they shared.
    #[default]
    ReceivedFrom,
    /// They downloaded a link this user shared.
    SentTo,
    /// One side used the other's invite.
    Invite,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_contact_row_reads_with_only_its_identity() {
        let minimal = json!({
            "id": Uuid::nil(),
            "node_id": "abc",
            "name": "Anna",
            "created_at": "2026-01-01T00:00:00Z"
        });
        let contact: Contact = serde_json::from_value(minimal).unwrap();
        assert_eq!(contact.state, ContactState::Suggested);
        assert!(!contact.auto_accept);
        assert_eq!(contact.asserted_name, None);

        let json = serde_json::to_value(Contact {
            state: ContactState::Accepted,
            origin: ContactOrigin::Invite,
            ..contact
        })
        .unwrap();
        assert_eq!(json["state"], "accepted");
        assert_eq!(json["origin"], "invite");
        assert_eq!(json["platform"], "unknown");
        assert!(json.get("last_seen_at").is_none());
    }
}
