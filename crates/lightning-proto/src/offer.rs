//! Direct sends: files offered to one of the user's devices or to a person, who accepts or
//! ignores them.
//!
//! The sender keeps an [`OutgoingOffer`] per send and the receiver an [`IncomingOffer`] per
//! request. Both are stored as JSON rows, so every field added later needs
//! `#[serde(default)]`. What an offer says about its files ([`OfferSummary`]) is the sender's
//! claim: display text, sanitised on receipt, and checked against the content itself before
//! anything is written.

use crate::invite::PairKind;
use crate::peer::sanitize_display_text;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

/// Names listed in a summary at most.
pub const MAX_OFFER_TOP_NAMES: usize = 8;
/// Longest file name kept in a summary, in characters.
pub const MAX_OFFER_NAME_CHARS: usize = 255;

/// What an offer says it contains, shown before the receiver decides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferSummary {
    /// The share's name: the one file, the one folder, or "N items".
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub file_count: u32,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub is_dir: bool,
    /// The first few top-level names, for the request's details.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_names: Vec<String>,
}

impl OfferSummary {
    /// The same, fit to store and show: names without control or formatting characters and
    /// cut to length, at most [`MAX_OFFER_TOP_NAMES`] of them.
    pub fn sanitized(self) -> Self {
        let clean = |name: &str| sanitize_display_text(name, MAX_OFFER_NAME_CHARS);
        Self {
            name: clean(&self.name).unwrap_or_default(),
            file_count: self.file_count,
            total_bytes: self.total_bytes,
            is_dir: self.is_dir,
            top_names: self
                .top_names
                .iter()
                .filter_map(|name| clean(name))
                .take(MAX_OFFER_TOP_NAMES)
                .collect(),
        }
    }
}

/// Where a share came from. A link is for whoever holds it (within its policy); a direct send
/// is for one peer only and is not shown or handed out as a link.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShareOrigin {
    #[default]
    Link,
    /// Sent to one device or person; `ShareRecord.audience_node_id` is the only node that may
    /// fetch it.
    DirectSend { peer_kind: PairKind, peer_id: Uuid },
    /// Written by a newer version. Not listed as a link: it may not be one.
    #[serde(other)]
    Unknown,
}

impl ShareOrigin {
    pub fn is_link(&self) -> bool {
        matches!(self, Self::Link)
    }
}

/// The other side of a transfer, as this device knows them. Local only: it names the user's
/// own record of the peer and never goes to a peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferPeer {
    pub kind: PairKind,
    /// The `TrustedDevice` or `Contact` id.
    pub id: Uuid,
    /// The name this user knows them by.
    pub name: String,
}

/// Where a send stands, as the sender sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutgoingState {
    /// The receiver could not be reached (or was busy); tried again later.
    Queued,
    /// The receiver is asking its user.
    Waiting,
    /// The receiver is fetching it.
    Accepted,
    /// The receiver said its download failed. It may try again while the offer lasts.
    Failed,
    /// The receiver has everything (seen by this side, not taken from the receiver's word).
    Delivered,
    /// The receiver does not take offers from this device.
    Refused,
    Cancelled,
    /// Nobody fetched it in time.
    Expired,
}

impl OutgoingState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Waiting => "waiting",
            Self::Accepted => "accepted",
            Self::Failed => "failed",
            Self::Delivered => "delivered",
            Self::Refused => "refused",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }

    /// Nothing more happens to an offer in this state; its share is over.
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Self::Delivered | Self::Refused | Self::Cancelled | Self::Expired
        )
    }
}

/// One send to a device or person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingOffer {
    /// Also the `offer_id` the receiver sees.
    pub id: Uuid,
    /// The audience-bound share that carries the files.
    pub share_id: Uuid,
    pub peer_kind: PairKind,
    /// The `TrustedDevice` or `Contact` id.
    pub peer_id: Uuid,
    pub node_id: String,
    /// The name this user knows the receiver by, as of the last change.
    pub peer_name: String,
    /// What is being sent (the share's name, size and count).
    pub name: String,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub file_count: u32,
    /// The one file or folder being sent, for its thumbnail. Never leaves this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<PathBuf>,
    pub state: OutgoingState,
    /// Offers that found nobody (or a busy receiver).
    #[serde(default)]
    pub attempts: u32,
    /// When a queued offer is tried next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<DateTime<Utc>>,
    /// Why it was refused or failed, as an `ErrorCode` string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The share's expiry: the offer ends with it.
    pub expires_at: DateTime<Utc>,
}

/// Where a request stands, as the receiver sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncomingState {
    /// Waiting for the user.
    Pending,
    /// Being downloaded: the user accepted, or it was taken without asking.
    Accepted,
    /// The user ignored it. It can still be accepted until it expires.
    Ignored,
    /// The sender withdrew it.
    Cancelled,
    Expired,
    Completed,
    /// The download failed. It can be accepted again until it expires.
    Failed,
}

impl IncomingState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Ignored => "ignored",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    /// Whether the user can still say yes to it.
    pub fn can_accept(self) -> bool {
        matches!(self, Self::Pending | Self::Ignored | Self::Failed)
    }

    pub fn is_final(self) -> bool {
        matches!(self, Self::Cancelled | Self::Expired | Self::Completed)
    }
}

/// One offer someone made to this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingOffer {
    /// This device's id for it (the sender's is `remote_offer_id`).
    pub id: Uuid,
    /// The sender's `offer_id`; absent from senders that predate offers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_offer_id: Option<Uuid>,
    /// Who sent it: the authenticated node id of the connection.
    pub node_id: String,
    pub peer_kind: PairKind,
    /// The `TrustedDevice` or `Contact` id.
    pub peer_id: Uuid,
    /// The name from this user's own record of the sender, never the name in the offer.
    pub shown_name: String,
    /// The sender is a suggestion, not one of the user's People: say so, with the key
    /// fingerprint, next to the name.
    #[serde(default)]
    pub not_in_people: bool,
    /// Another contact or device of the user's goes by the same name: a newcomer may be
    /// borrowing it.
    #[serde(default)]
    pub name_conflict: bool,
    pub share_id: Uuid,
    /// What to fetch. Local: the sender's link for this device only.
    pub ticket_uri: String,
    pub summary: OfferSummary,
    /// Taken without asking (a device with auto-accept, a person set to "always accept").
    #[serde(default)]
    pub auto_accepted: bool,
    pub state: IncomingState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored_at: Option<DateTime<Utc>>,
    /// Why the download failed, as an `ErrorCode` string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// The saved file or top-level folder, once completed. Never leaves this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<PathBuf>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_summary_is_cleaned_and_capped() {
        let summary = OfferSummary {
            name: "Report\u{202E}fdp.exe\n".into(),
            file_count: 12,
            total_bytes: 9,
            is_dir: true,
            top_names: (0..20)
                .map(|i| format!("file {i}"))
                .chain(["\u{200B}".into()])
                .collect(),
        }
        .sanitized();
        assert_eq!(summary.name, "Reportfdp.exe");
        assert_eq!(summary.top_names.len(), MAX_OFFER_TOP_NAMES);
        let long = OfferSummary {
            name: "x".repeat(1000),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(long.name.chars().count(), MAX_OFFER_NAME_CHARS);
    }

    #[test]
    fn share_origins_read_old_and_newer_rows() {
        assert_eq!(
            serde_json::from_value::<ShareOrigin>(json!({ "kind": "link" })).unwrap(),
            ShareOrigin::Link
        );
        let sent = ShareOrigin::DirectSend {
            peer_kind: PairKind::Person,
            peer_id: Uuid::nil(),
        };
        let json = serde_json::to_value(&sent).unwrap();
        assert_eq!(
            json,
            json!({ "kind": "direct_send", "peer_kind": "person", "peer_id": Uuid::nil() })
        );
        assert_eq!(serde_json::from_value::<ShareOrigin>(json).unwrap(), sent);
        let newer = serde_json::from_value::<ShareOrigin>(json!({ "kind": "group_send" })).unwrap();
        assert_eq!(newer, ShareOrigin::Unknown);
        assert!(!newer.is_link());
    }
}
