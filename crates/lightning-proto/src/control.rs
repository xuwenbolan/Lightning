use crate::clipboard::ClipboardItem;
use crate::invite::PairKind;
use crate::offer::{OfferSummary, TransferPeer};
use crate::peer::PeerInfo;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

pub const CONTROL_ALPN: &[u8] = b"lightning/ctrl/1";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    LanDirect,
    P2pDirect,
    Relay,
    /// Through the user's cloud storage. Sent as `open_list`, the name 0.1.0 knows.
    #[serde(rename = "open_list")]
    Cloud,
    LanBridge,
    /// Also what a channel name written by a newer version decodes to.
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Queued,
    Connecting,
    Transferring,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl TransferState {
    /// Nothing more will happen to a transfer in this state.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// What a running transfer is busy with, where that is not moving bytes between devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferPhase {
    /// Before a send: the files are read and hashed into the blob store. `bytes_done` counts
    /// what has been read.
    Preparing,
    /// After a receive: everything has arrived and the files are being written to their
    /// folder.
    Saving,
    /// Also what a phase written by a newer version decodes to.
    #[serde(other)]
    Unknown,
}

/// One transfer as shown in Activity. Stored as JSON in the `transfers` table and sent to the
/// frontend, so every field added after 0.1.0 needs `#[serde(default)]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferProgressEvent {
    pub task_id: Uuid,
    pub direction: TransferDirection,
    pub name: String,
    #[serde(default)]
    pub bytes_done: u64,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub speed_bps: u64,
    #[serde(default)]
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
    pub state: TransferState,
    /// Human-readable detail for logs and as a fallback text. English, not for matching on.
    pub error: Option<String>,
    /// Why the transfer failed, as a stable machine code (the snake_case names of
    /// `lightning_core::ErrorCode`). The frontend maps it to localized text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    pub updated_at: DateTime<Utc>,
    /// Where the content lives on this machine (the source file when sending, the saved file or
    /// top-level folder when receiving). Local-only: used for thumbnails and "show in Finder",
    /// never sent to peers. Missing on records written by older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<PathBuf>,
    /// Who is on the other side, when this device knows them (a device, a person). Local
    /// only, like `local_path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<TransferPeer>,
    /// Set while the transfer is in a phase of its own (see [`TransferPhase`]); absent while
    /// bytes move between the devices, and on rows written by older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<TransferPhase>,
    /// Whether the bytes went through a proxy: the relay connection, or the requests to
    /// OpenList. Absent where no proxy could apply (the LAN, direct P2P paths, phones) and
    /// on rows written by older versions. Local only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_proxy: Option<bool>,
    /// The direct send or request this transfer carries, by this device's own id for it: the
    /// incoming offer on a receive, the outgoing offer on a send. Absent for links, phones
    /// and rows written by older versions. Local only, like `local_path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer_id: Option<Uuid>,
}

impl TransferProgressEvent {
    /// A transfer that is just starting: nothing moved yet, channel not known.
    pub fn started(direction: TransferDirection, name: impl Into<String>) -> Self {
        Self {
            task_id: Uuid::new_v4(),
            direction,
            name: name.into(),
            bytes_done: 0,
            total_bytes: 0,
            speed_bps: 0,
            channel: ChannelKind::Unknown,
            rtt_ms: None,
            state: TransferState::Connecting,
            error: None,
            error_code: None,
            updated_at: Utc::now(),
            local_path: None,
            peer: None,
            phase: None,
            via_proxy: None,
            offer_id: None,
        }
    }

    /// `bytes_done` of `total_bytes` are through, at `speed_bps` lately. A total of zero
    /// means it is not known yet.
    pub fn transferring(mut self, bytes_done: u64, total_bytes: u64, speed_bps: u64) -> Self {
        self.state = TransferState::Transferring;
        self.bytes_done = bytes_done;
        self.total_bytes = total_bytes;
        self.speed_bps = speed_bps;
        self.updated_at = Utc::now();
        self
    }

    pub fn in_phase(mut self, phase: Option<TransferPhase>) -> Self {
        self.phase = phase;
        self
    }

    /// Stopped by the user. What was counted so far stays, so the row can say how far it got.
    pub fn cancelled(mut self) -> Self {
        self.state = TransferState::Cancelled;
        self.error = None;
        self.error_code = Some("cancelled".to_owned());
        self.speed_bps = 0;
        self.updated_at = Utc::now();
        self
    }

    pub fn with_peer(mut self, peer: Option<TransferPeer>) -> Self {
        self.peer = peer;
        self
    }

    pub fn with_offer(mut self, offer_id: Option<Uuid>) -> Self {
        self.offer_id = offer_id;
        self
    }

    pub fn on_channel(mut self, channel: ChannelKind, rtt_ms: Option<u32>) -> Self {
        self.channel = channel;
        self.rtt_ms = rtt_ms;
        self
    }

    pub fn with_local_path(mut self, path: Option<PathBuf>) -> Self {
        self.local_path = path;
        self
    }

    /// All `bytes` arrived.
    pub fn completed(mut self, bytes: u64) -> Self {
        self.bytes_done = bytes;
        self.total_bytes = bytes;
        self.state = TransferState::Completed;
        self.phase = None;
        self.error = None;
        self.error_code = None;
        self.updated_at = Utc::now();
        self
    }

    /// All `bytes` arrived, `elapsed` after the transfer started.
    pub fn completed_in(mut self, bytes: u64, elapsed: Duration) -> Self {
        let millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        self.speed_bps = bytes
            .saturating_mul(1000)
            .checked_div(millis)
            .unwrap_or(bytes);
        self.completed(bytes)
    }

    pub fn failed(mut self, code: &str, error: impl Into<String>) -> Self {
        self.state = TransferState::Failed;
        self.error = Some(error.into());
        self.error_code = Some(code.to_owned());
        self.updated_at = Utc::now();
        self
    }
}

/// The machine-readable `code` values of `AuthorizeResponse` and `OfferResponse`: why the
/// request was refused. They are the snake_case names of `lightning_core::ErrorCode`, which is
/// what lets a receiver show the refusal in its own language; `reason` stays for people and
/// for 0.1.0 peers, which only know the text.
pub mod refusal {
    pub const SHARE_NOT_FOUND: &str = "share_not_found";
    pub const SHARE_EXPIRED: &str = "share_expired";
    pub const SHARE_REVOKED: &str = "share_revoked";
    pub const DOWNLOAD_LIMIT_REACHED: &str = "download_limit_reached";
    pub const PASSWORD_REQUIRED: &str = "password_required";
    pub const WRONG_PASSWORD: &str = "wrong_password";
    /// Too many wrong passwords lately: this attempt was not even looked at.
    pub const TOO_MANY_ATTEMPTS: &str = "too_many_attempts";
    pub const DEVICE_NOT_TRUSTED: &str = "device_not_trusted";
    /// A plain no, with nothing more specific to say.
    pub const PEER_REFUSED: &str = "peer_refused";
    /// The message is of a type this version does not know.
    pub const UNSUPPORTED: &str = "unsupported";
    /// A `PairRequest` whose invite does not exist (any more): used, expired, cancelled,
    /// lost in a restart of the inviter, or killed by wrong secrets.
    pub const INVITE_EXPIRED: &str = "invite_expired";
    /// An `OfferShare` this device does not take from the sender: not one of the user's
    /// devices or People, blocked, muted, or over the limits for a suggestion. The same
    /// answer for all of them.
    pub const NOT_ALLOWED: &str = "not_allowed";
    /// An `OfferShare` from someone who may send, at a moment the receiver has too many
    /// requests or downloads open. Worth offering again later.
    pub const BUSY: &str = "busy";
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Messages exchanged over the `lightning/ctrl/1` ALPN control stream.
///
/// The ALPN does not change, so every addition has to be readable by a peer that predates it
/// and every old message has to keep decoding: new fields are optional and left out when
/// unset, and a message type from a newer version decodes to [`ControlMessage::Unknown`].
///
/// `Debug` prints passwords and clipboard text. Log [`kind`](Self::kind), never the message.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    AuthorizeShare {
        share_id: Uuid,
        password: Option<String>,
        /// Who is asking, as they put it. Display only; absent when they do not share it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requester: Option<PeerInfo>,
    },
    AuthorizeResponse {
        allowed: bool,
        /// English text for a refusal. 0.1.0 receivers match on it, so the wording of the
        /// existing reasons is frozen.
        reason: Option<String>,
        remaining_downloads: Option<u32>,
        /// Why not, as one of the [`refusal`] codes. Absent from 0.1.0 peers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        /// Size of what the receiver is about to fetch, sent with a yes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_count: Option<u32>,
        /// Who is sending, as they put it, with a yes. Display only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<PeerInfo>,
    },
    /// A copy made on a trusted desktop. The item's fields are the message's (0.1.0's
    /// `ClipboardPush(ClipboardItem)` on the wire).
    ClipboardPush {
        #[serde(flatten)]
        item: ClipboardItem,
        /// For the receiving system clipboard only, never for its history (a link to one of
        /// the sender's own shares). Sent only to a peer whose [`Pong`](Self::Pong) says it
        /// understands this: a 0.1.0 peer would ignore it and record the text.
        #[serde(default, skip_serializing_if = "is_false")]
        ephemeral: bool,
    },
    ClipboardAck {
        item_id: Uuid,
    },
    /// A device or person offers a share: "here is a ticket for you". The receiver fetches it
    /// now, asks its user first, or refuses, depending on who sends; the ticket has to point
    /// back at the sender, and the download still goes through `AuthorizeShare` + data-layer
    /// lease.
    OfferShare {
        ticket_uri: String,
        /// The sender's id for this send, used again by retries, `OfferCancel` and
        /// `OfferResult`. Absent from 0.1.0 senders, which cannot wait for an answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offer_id: Option<Uuid>,
        /// Who is sending, as they put it. Display only; the receiver shows its own name for them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<PeerInfo>,
        /// What the share contains, as the sender says. Checked against the content before
        /// anything is written.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<OfferSummary>,
    },
    OfferResponse {
        accepted: bool,
        reason: Option<String>,
        /// Why not, as one of the [`refusal`] codes. Absent from 0.1.0 peers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        /// Neither yes nor no yet: the receiver is asking its user. Comes with
        /// `accepted: false`, so a sender has to look at this first.
        #[serde(default, skip_serializing_if = "is_false")]
        pending: bool,
    },
    /// The sender withdraws an offer. Honoured only from the node that made it.
    OfferCancel {
        offer_id: Uuid,
    },
    /// The receiver's word on how its download of an offer ended. A hint: the sender sees for
    /// itself whether everything was delivered.
    OfferResult {
        offer_id: Uuid,
        ok: bool,
    },
    Ping {
        ts_ms: u64,
    },
    Pong {
        ts_ms: u64,
        /// The answering node has the asker as one of the user's own devices (not only as a
        /// contact). What lets the asker send it the clipboard: only to a device that trusts
        /// it back. Absent from 0.1.0, which reads as `false`.
        #[serde(default, skip_serializing_if = "is_false")]
        as_device: bool,
        /// The answering node takes [`ClipboardPush`](Self::ClipboardPush) with `ephemeral`
        /// (puts it on its clipboard, keeps it out of its history). Told only with
        /// `as_device`. Absent from 0.1.0, which reads as `false`.
        #[serde(default, skip_serializing_if = "is_false")]
        ephemeral_clipboard: bool,
    },
    /// The joiner of an invite to its inviter: "here is your secret; make us `kind`".
    PairRequest {
        /// Which invite. Not secret: it only lets a wrong secret count against the invite it
        /// was aimed at, so that someone without the code cannot wear down every invite.
        invite_id: Uuid,
        secret: String,
        kind: PairKind,
        /// Who is joining, as they put it. Display only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer: Option<PeerInfo>,
    },
    PairResponse {
        ok: bool,
        reason: Option<String>,
        /// Why not, as one of the [`refusal`] codes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        /// Who the inviter is, as it puts it, with a yes. Display only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer: Option<PeerInfo>,
    },
    /// "What is behind this link?", asked before the user decides whether to download a link
    /// that says nothing about itself (a v3 link carries no name). Answered without counting
    /// a download, granting a lease or checking a password.
    DescribeShare {
        share_id: Uuid,
    },
    /// The answer to [`DescribeShare`](Self::DescribeShare). The name and the sizes are told
    /// only for a share without a password: with one, a link alone reveals nothing about
    /// the files.
    ShareDescription {
        /// Why the share cannot be downloaded, as one of the [`refusal`] codes (not found,
        /// expired, revoked, used up). Absent when it can.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        /// Who is sending, as they put it. Display only; absent when they do not share it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<PeerInfo>,
        #[serde(default, skip_serializing_if = "is_false")]
        requires_password: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_count: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at: Option<DateTime<Utc>>,
    },
    /// A message type this version does not know. Never sent; answered with
    /// [`ControlMessage::unsupported`].
    #[serde(other)]
    Unknown,
}

impl ControlMessage {
    /// The message's type as it appears on the wire. Safe to log, unlike the message.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::AuthorizeShare { .. } => "authorize_share",
            Self::AuthorizeResponse { .. } => "authorize_response",
            Self::ClipboardPush { .. } => "clipboard_push",
            Self::ClipboardAck { .. } => "clipboard_ack",
            Self::OfferShare { .. } => "offer_share",
            Self::OfferResponse { .. } => "offer_response",
            Self::OfferCancel { .. } => "offer_cancel",
            Self::OfferResult { .. } => "offer_result",
            Self::Ping { .. } => "ping",
            Self::Pong { .. } => "pong",
            Self::PairRequest { .. } => "pair_request",
            Self::PairResponse { .. } => "pair_response",
            Self::DescribeShare { .. } => "describe_share",
            Self::ShareDescription { .. } => "share_description",
            Self::Unknown => "unknown",
        }
    }

    /// Yes to an `AuthorizeShare`.
    pub fn authorized(remaining_downloads: Option<u32>, total_bytes: u64, file_count: u32) -> Self {
        Self::AuthorizeResponse {
            allowed: true,
            reason: None,
            remaining_downloads,
            code: None,
            total_bytes: Some(total_bytes),
            file_count: Some(file_count),
            sender: None,
        }
    }

    /// No to an `AuthorizeShare`. Also the generic refusal: the one answer every version
    /// understands, used for any request that is turned away without a reply of its own.
    pub fn refused(code: &str, reason: &str) -> Self {
        Self::AuthorizeResponse {
            allowed: false,
            reason: Some(reason.to_owned()),
            remaining_downloads: None,
            code: Some(code.to_owned()),
            total_bytes: None,
            file_count: None,
            sender: None,
        }
    }

    /// The answer to a message type this version does not know.
    pub fn unsupported() -> Self {
        Self::refused(refusal::UNSUPPORTED, "unsupported message")
    }

    /// Yes to an `OfferShare`: the download starts now.
    pub fn offer_accepted() -> Self {
        Self::OfferResponse {
            accepted: true,
            reason: None,
            code: None,
            pending: false,
        }
    }

    /// No to an `OfferShare`.
    pub fn offer_refused(code: &str, reason: &str) -> Self {
        Self::OfferResponse {
            accepted: false,
            reason: Some(reason.to_owned()),
            code: Some(code.to_owned()),
            pending: false,
        }
    }

    /// No to an `OfferShare` from someone this device does not take offers from. Every such
    /// sender gets exactly this, whatever the reason.
    pub fn offer_not_allowed() -> Self {
        Self::offer_refused(refusal::NOT_ALLOWED, "not allowed")
    }

    /// Not yet to an `OfferShare`: the receiver is asking its user. Comes with
    /// `accepted: false`, which a 0.1.0 sender takes as a no.
    pub fn offer_pending() -> Self {
        Self::OfferResponse {
            accepted: false,
            reason: None,
            code: None,
            pending: true,
        }
    }

    /// The reply to `OfferCancel` and `OfferResult`, whatever became of them: the same for an
    /// offer that exists and one that does not, so neither tells the asker anything.
    pub fn offer_noted() -> Self {
        Self::OfferResponse {
            accepted: false,
            reason: None,
            code: None,
            pending: false,
        }
    }

    /// Yes to a `PairRequest`.
    pub fn pair_accepted(peer: Option<PeerInfo>) -> Self {
        Self::PairResponse {
            ok: true,
            reason: None,
            code: None,
            peer,
        }
    }

    /// No to a `PairRequest`.
    pub fn pair_refused(code: &str, reason: &str) -> Self {
        Self::PairResponse {
            ok: false,
            reason: Some(reason.to_owned()),
            code: Some(code.to_owned()),
            peer: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_ephemeral_clipboard_push_is_marked_and_an_old_one_is_not() {
        let old = json!({
            "type": "clipboard_push",
            "id": Uuid::nil(),
            "kind": "text",
            "content_hash": "h",
            "text": "hi",
            "image_b64": null,
            "file_name": null,
            "created_at": "2026-11-13T07:00:00Z",
        });
        let ControlMessage::ClipboardPush { item, ephemeral } =
            serde_json::from_value(old).unwrap()
        else {
            panic!("not a clipboard push");
        };
        assert!(!ephemeral, "a 0.1.0 push is an ordinary copy");
        assert_eq!(item.text.as_deref(), Some("hi"));

        let marked = ControlMessage::ClipboardPush {
            item: item.clone(),
            ephemeral: true,
        };
        let wire = serde_json::to_value(&marked).unwrap();
        assert_eq!(wire["ephemeral"], true);
        assert_eq!(
            wire["text"], "hi",
            "the item's fields stay at the top level"
        );
        assert!(matches!(
            serde_json::from_value(wire).unwrap(),
            ControlMessage::ClipboardPush {
                ephemeral: true,
                ..
            }
        ));
        // An ordinary push says nothing about it, as 0.1.0 wrote it.
        let plain = ControlMessage::ClipboardPush {
            item,
            ephemeral: false,
        };
        assert!(serde_json::to_value(&plain)
            .unwrap()
            .get("ephemeral")
            .is_none());

        // A pong from 0.1.0 does not claim the capability.
        let pong: ControlMessage =
            serde_json::from_value(json!({"type": "pong", "ts_ms": 1, "as_device": true})).unwrap();
        assert!(matches!(
            pong,
            ControlMessage::Pong {
                as_device: true,
                ephemeral_clipboard: false,
                ..
            }
        ));
    }

    #[test]
    fn a_message_type_from_a_newer_version_decodes_as_unknown() {
        let newer = json!({
            "type": "some_future_request",
            "share_id": Uuid::nil(),
        });
        let msg: ControlMessage = serde_json::from_value(newer).unwrap();
        assert!(matches!(msg, ControlMessage::Unknown));
        assert_eq!(msg.kind(), "unknown");

        // A message without a type at all is still malformed, not "unknown".
        assert!(serde_json::from_value::<ControlMessage>(json!({ "share_id": 1 })).is_err());
    }

    #[test]
    fn a_share_description_says_only_what_is_set() {
        let refused = ControlMessage::ShareDescription {
            code: Some(refusal::SHARE_EXPIRED.into()),
            sender: None,
            requires_password: false,
            name: None,
            total_bytes: None,
            file_count: None,
            expires_at: None,
        };
        assert_eq!(
            serde_json::to_value(&refused).unwrap(),
            json!({"type": "share_description", "code": "share_expired"})
        );
        let asked: ControlMessage =
            serde_json::from_value(json!({"type": "describe_share", "share_id": Uuid::nil()}))
                .unwrap();
        assert!(matches!(asked, ControlMessage::DescribeShare { share_id } if share_id.is_nil()));
        let read: ControlMessage =
            serde_json::from_value(json!({"type": "share_description", "requires_password": true}))
                .unwrap();
        assert!(matches!(
            read,
            ControlMessage::ShareDescription {
                requires_password: true,
                name: None,
                ..
            }
        ));
    }

    #[test]
    fn additions_are_left_out_when_unset_and_optional_when_read() {
        // Exactly what 0.1.0 sends and expects back.
        let old_yes = json!({
            "type": "authorize_response", "allowed": true, "reason": null, "remaining_downloads": 2
        });
        let msg: ControlMessage = serde_json::from_value(old_yes.clone()).unwrap();
        assert!(matches!(
            msg,
            ControlMessage::AuthorizeResponse {
                allowed: true,
                code: None,
                total_bytes: None,
                file_count: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(&msg).unwrap(), old_yes);

        let old_offer = json!({ "type": "offer_response", "accepted": true, "reason": null });
        let msg: ControlMessage = serde_json::from_value(old_offer.clone()).unwrap();
        assert!(matches!(
            msg,
            ControlMessage::OfferResponse {
                accepted: true,
                pending: false,
                code: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(&msg).unwrap(), old_offer);
    }

    #[test]
    fn identities_ride_along_only_when_given() {
        // What 0.1.0 sends: no requester, and it reads back the same.
        let old_request = json!({
            "type": "authorize_share", "share_id": Uuid::nil(), "password": null
        });
        let msg: ControlMessage = serde_json::from_value(old_request.clone()).unwrap();
        assert!(matches!(
            msg,
            ControlMessage::AuthorizeShare {
                requester: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(&msg).unwrap(), old_request);

        let anna = PeerInfo {
            name: "Anna".into(),
            platform: crate::DevicePlatform::Windows,
        };
        let request = ControlMessage::AuthorizeShare {
            share_id: Uuid::nil(),
            password: None,
            requester: Some(anna.clone()),
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap()["requester"],
            json!({ "name": "Anna", "platform": "windows" })
        );

        let pair = ControlMessage::PairRequest {
            invite_id: Uuid::nil(),
            secret: "c2VjcmV0".into(),
            kind: PairKind::Device,
            peer: None,
        };
        let json = serde_json::to_value(&pair).unwrap();
        assert_eq!(
            json,
            json!({
                "type": "pair_request", "invite_id": Uuid::nil(), "secret": "c2VjcmV0",
                "kind": "device"
            })
        );
        assert!(matches!(
            serde_json::from_value(json).unwrap(),
            ControlMessage::PairRequest {
                kind: PairKind::Device,
                ..
            }
        ));
        assert_eq!(
            serde_json::to_value(ControlMessage::pair_accepted(Some(anna))).unwrap(),
            json!({
                "type": "pair_response", "ok": true, "reason": null,
                "peer": { "name": "Anna", "platform": "windows" }
            })
        );
    }

    #[test]
    fn replies_carry_their_code_next_to_the_text_old_peers_read() {
        assert_eq!(
            serde_json::to_value(ControlMessage::refused(
                refusal::WRONG_PASSWORD,
                "invalid password"
            ))
            .unwrap(),
            json!({
                "type": "authorize_response", "allowed": false, "reason": "invalid password",
                "remaining_downloads": null, "code": "wrong_password"
            })
        );
        assert_eq!(
            serde_json::to_value(ControlMessage::authorized(Some(0), 2048, 3)).unwrap(),
            json!({
                "type": "authorize_response", "allowed": true, "reason": null,
                "remaining_downloads": 0, "total_bytes": 2048, "file_count": 3
            })
        );
        assert_eq!(
            serde_json::to_value(ControlMessage::offer_refused(
                refusal::DEVICE_NOT_TRUSTED,
                "not a trusted device"
            ))
            .unwrap(),
            json!({
                "type": "offer_response", "accepted": false, "reason": "not a trusted device",
                "code": "device_not_trusted"
            })
        );
        let pending = ControlMessage::OfferResponse {
            accepted: false,
            reason: None,
            code: None,
            pending: true,
        };
        assert_eq!(
            serde_json::to_value(&pending).unwrap(),
            json!({ "type": "offer_response", "accepted": false, "reason": null, "pending": true })
        );
        assert_eq!(
            serde_json::to_value(ControlMessage::unsupported()).unwrap()["code"],
            "unsupported"
        );
    }

    #[test]
    fn offers_stay_readable_both_ways() {
        // What 0.1.0 sends, and what this version sends to it when it knows nothing more.
        let old = json!({ "type": "offer_share", "ticket_uri": "lightning://v2/x" });
        let msg: ControlMessage = serde_json::from_value(old.clone()).unwrap();
        assert!(matches!(
            &msg,
            ControlMessage::OfferShare {
                offer_id: None,
                sender: None,
                summary: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(&msg).unwrap(), old);

        let offer = ControlMessage::OfferShare {
            ticket_uri: "lightning://v2/x".into(),
            offer_id: Some(Uuid::nil()),
            sender: None,
            summary: Some(OfferSummary {
                name: "a.pdf".into(),
                file_count: 1,
                total_bytes: 7,
                is_dir: false,
                top_names: vec![],
            }),
        };
        assert_eq!(
            serde_json::to_value(&offer).unwrap(),
            json!({
                "type": "offer_share", "ticket_uri": "lightning://v2/x", "offer_id": Uuid::nil(),
                "summary": { "name": "a.pdf", "file_count": 1, "total_bytes": 7, "is_dir": false }
            })
        );
        for (msg, kind) in [
            (
                ControlMessage::OfferCancel {
                    offer_id: Uuid::nil(),
                },
                "offer_cancel",
            ),
            (
                ControlMessage::OfferResult {
                    offer_id: Uuid::nil(),
                    ok: true,
                },
                "offer_result",
            ),
        ] {
            let json = serde_json::to_value(&msg).unwrap();
            assert_eq!(json["type"], kind);
            assert_eq!(
                serde_json::from_value::<ControlMessage>(json)
                    .unwrap()
                    .kind(),
                kind
            );
        }
        assert_eq!(
            serde_json::to_value(ControlMessage::offer_pending()).unwrap(),
            json!({ "type": "offer_response", "accepted": false, "reason": null, "pending": true })
        );
    }
}

#[cfg(test)]
mod transfer_event_tests {
    use super::*;

    #[test]
    fn the_offer_of_a_transfer_is_optional_on_the_wire() {
        let row = TransferProgressEvent::started(TransferDirection::Receive, "a.bin");
        let json = serde_json::to_value(&row).unwrap();
        assert!(json.get("offer_id").is_none(), "absent unless set");
        // A row written before the field existed reads back without one.
        let old: TransferProgressEvent = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(old.offer_id, None);

        let id = Uuid::new_v4();
        let row = row.with_offer(Some(id));
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(json["offer_id"], id.to_string());
        let back: TransferProgressEvent = serde_json::from_value(json).unwrap();
        assert_eq!(back.offer_id, Some(id));
    }

    #[test]
    fn progress_phase_and_cancel_have_builders_and_stay_optional_on_the_wire() {
        let started = TransferProgressEvent::started(TransferDirection::Send, "a.bin");
        let json = serde_json::to_value(&started).unwrap();
        assert!(json.get("phase").is_none(), "absent unless set");

        let preparing = started
            .clone()
            .in_phase(Some(TransferPhase::Preparing))
            .transferring(10, 40, 5);
        assert_eq!(preparing.state, TransferState::Transferring);
        assert_eq!((preparing.bytes_done, preparing.total_bytes), (10, 40));
        assert_eq!(
            serde_json::to_value(&preparing).unwrap()["phase"],
            "preparing"
        );

        let cancelled = preparing.clone().cancelled();
        assert_eq!(cancelled.state, TransferState::Cancelled);
        assert_eq!(cancelled.error_code.as_deref(), Some("cancelled"));
        assert_eq!(cancelled.bytes_done, 10, "how far it got stays");

        // Finishing leaves any phase behind.
        assert_eq!(preparing.completed(40).phase, None);

        let newer: TransferPhase = serde_json::from_str(r#""verifying""#).unwrap();
        assert_eq!(newer, TransferPhase::Unknown);
    }
}
