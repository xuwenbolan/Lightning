use crate::offer::ShareOrigin;
use crate::share_link::CompactShareTicket;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub const TICKET_URI_PREFIX: &str = "lightning://v2/";

#[derive(Debug, Error)]
pub enum TicketError {
    #[error("invalid ticket prefix, expected {TICKET_URI_PREFIX}")]
    InvalidPrefix,
    #[error("failed to decode base64 ticket: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("failed to parse ticket JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The link is cut short, has something glued to it, or was damaged on the way.
    #[error("the link is damaged or incomplete")]
    Malformed,
    /// A link made by a newer version, in a form this one cannot read.
    #[error("the link was made by a newer version of Lightning")]
    UnsupportedVersion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareMode {
    /// Immediate P2P transfer to an online peer.
    P2pInstant,
    /// Background seeding in system tray waiting for receiver(s) to connect.
    P2pSeeding,
    /// Archived to the user's cloud storage (WebDAV, OpenList) for asynchronous download.
    /// Stored and sent under the name 0.1.0 gave it.
    #[serde(rename = "open_list_archive")]
    CloudArchive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveEncryption {
    /// Zero-knowledge streaming XChaCha20-Poly1305 encryption before upload.
    E2ee,
    /// Unencrypted direct file or ZIP upload so receivers can use OpenList direct links.
    PlainDirect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareStatus {
    Active,
    Completed,
    Expired,
    Revoked,
    Failed,
}

/// Explicitly distinguishes Lightning-enforced share governance (P2P data layer)
/// from OpenList-native archival (where direct URLs cannot be download-counted offline).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareControlScope {
    /// Lightning enforces password, max_downloads, burn-after-read, expiry, and instant revocation
    /// directly at the `iroh-blobs` data transfer layer.
    LightningEnforced,
    /// Hosted in cloud storage. E2EE protects confidentiality, and TTL cleanup is best-effort
    /// while the desktop client is online; direct links bypass download counts. Stored and
    /// sent under the name 0.1.0 gave it.
    #[serde(rename = "open_list_native")]
    CloudNative,
}

/// Access & lifecycle policy inspired by diced/zipline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SharePolicy {
    pub expires_at: Option<DateTime<Utc>>,
    pub max_downloads: Option<u32>,
    /// Argon2id password hash if password protection is enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
    pub burn_after_read: bool,
}

impl SharePolicy {
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|exp| now >= exp)
    }

    pub fn effective_max_downloads(&self) -> Option<u32> {
        if self.burn_after_read {
            Some(1)
        } else {
            self.max_downloads
        }
    }

    pub fn is_exhausted(&self, current_downloads: u32) -> bool {
        self.effective_max_downloads()
            .is_some_and(|max| current_downloads >= max)
    }

    pub fn requires_password(&self) -> bool {
        self.password_hash.is_some()
    }
}

/// Stored as JSON in the `shares` table, so every field added after 0.1.0 needs
/// `#[serde(default)]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareRecord {
    pub id: Uuid,
    pub mode: ShareMode,
    pub control_scope: ShareControlScope,
    pub name: String,
    #[serde(default)]
    pub source_paths: Vec<String>,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub file_count: u32,
    #[serde(default)]
    pub policy: SharePolicy,
    #[serde(default)]
    pub downloads: u32,
    pub status: ShareStatus,
    /// Compact `lightning://v2/...` ticket or OpenList direct URL.
    pub share_uri: String,
    /// Optional iroh-blobs root hash (hex/base32 string) for P2P shares.
    pub blob_hash: Option<String>,
    /// Optional remote WebDAV path for OpenList TTL cleanup.
    pub remote_path: Option<String>,
    pub encryption: Option<ArchiveEncryption>,
    pub created_at: DateTime<Utc>,
    /// A link, or a direct send to one peer (which is not listed or handed out as a link).
    #[serde(default, skip_serializing_if = "ShareOrigin::is_link")]
    pub origin: ShareOrigin,
    /// The only node that may fetch this share. Anyone else is told it does not exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience_node_id: Option<String>,
    /// How many entries of the selected folders are not part of the share: symbolic links
    /// that are not followed, files that could not be read, sockets and the like. Zero for
    /// most shares; when it is not, the sender should be told that the copy is incomplete.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_entries: u32,
    /// The storage backend (`[[storage.backends]]` id) a cloud archive was uploaded to: its
    /// copy is deleted there, and only there. Absent for P2P shares and for archives made
    /// before backends had ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_id: Option<Uuid>,
    /// The state of the copy in cloud storage, for shares archived there by this version or
    /// later. Stored and sent as `openlist`, the name 0.1.0 gave it.
    #[serde(rename = "openlist", default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<crate::cloud::CloudShareState>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Self-contained share ticket exchanged between sender and receiver. Tickets outlive the
/// version that made them (they sit in chats and in the `shares` table), so only the fields a
/// download cannot do without are required; everything descriptive has a default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LightningTicket {
    /// A P2P share as 0.1.0 linked it (`lightning://v2/`): the iroh blob ticket in it carries
    /// all of the sender's addresses. Still read, and still what goes to a trusted device in
    /// an offer, where the addresses help and no one else sees them.
    P2p {
        share_id: Uuid,
        blob_ticket: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        is_dir: bool,
        #[serde(default)]
        requires_password: bool,
    },
    /// An encrypted cloud archive as 0.1.0 linked it (and this version until `Cloud`). Still
    /// read.
    OpenListE2ee {
        share_id: Uuid,
        remote_path: String,
        key_b64: String,
        #[serde(default)]
        file_name: String,
        #[serde(default)]
        is_zip: bool,
        #[serde(default)]
        total_bytes: u64,
        /// A download address for the encrypted object, signed by the OpenList server, so
        /// that a receiver without the sender's OpenList account can fetch it. Absent in
        /// links made by 0.1.0 and when the server would not sign one; `remote_path` then
        /// only helps a receiver that uses the same account. Untrusted on the receiving side.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fetch_url: Option<String>,
        /// For an archive stored in parts (`remote_path` is then a folder of them): the
        /// server-signed download address of every part, in order. The ciphertext is their
        /// concatenation. `fetch_url` is absent then. Empty for an archive stored as one
        /// object, and when the server would not sign the parts. Untrusted on the receiving
        /// side.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fetch_parts: Vec<String>,
    },
    /// A plain cloud archive as 0.1.0 linked it. Still read.
    OpenListDirect {
        share_id: Uuid,
        download_url: String,
        #[serde(default)]
        file_name: String,
        #[serde(default)]
        total_bytes: u64,
    },
    /// A P2P share as links name it now (`lightning://v3/`): without network addresses.
    /// Always encoded in the compact form, never as v2 JSON.
    P2pCompact(CompactShareTicket),
    /// An archive in cloud storage, as this version links it. The ticket never carries a
    /// credential: anyone may fetch a `Link`, and an `OwnBackend` archive is fetched with the
    /// receiver's own account. The key, when there is one, is only ever in the ticket.
    Cloud {
        share_id: Uuid,
        #[serde(default)]
        file_name: String,
        #[serde(default)]
        is_zip: bool,
        #[serde(default)]
        total_bytes: u64,
        source: CloudSource,
        /// The E2EE key (base64); `None` for a plain archive, which opens in a browser.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_b64: Option<String>,
    },
}

/// Where a [`LightningTicket::Cloud`] archive is fetched from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "via", rename_all = "snake_case")]
pub enum CloudSource {
    /// Download addresses that need no account, issued by the server (OpenList signs them);
    /// anyone with the ticket can fetch the archive. One address today; more once large
    /// archives are stored in parts. Untrusted on the receiving side.
    Link {
        parts: Vec<String>,
        /// When the addresses stop working, if the server said.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at: Option<DateTime<Utc>>,
        /// The object's path in the sender's folder: a receiver whose default backend is the
        /// same account can still fetch it after the addresses expired.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_path: Option<String>,
    },
    /// For the sender's own devices only: the backend cannot issue links, so the receiver
    /// uses its own configured backend with the same fingerprint (address, folder, user).
    OwnBackend {
        backend_fp: String,
        remote_path: String,
    },
}

impl LightningTicket {
    pub fn encode_uri(&self) -> Result<String, TicketError> {
        match self {
            LightningTicket::P2pCompact(compact) => return compact.encode_uri(),
            // As a v3 link of its own format: 0.1.0 then says the link is from a newer version.
            LightningTicket::Cloud { .. } => return crate::share_link::encode_cloud_uri(self),
            _ => {}
        }
        let json = serde_json::to_vec(self)?;
        let encoded = URL_SAFE_NO_PAD.encode(json);
        Ok(format!("{TICKET_URI_PREFIX}{encoded}"))
    }

    /// The part of a v2 link after its prefix. Decoding as a whole is in `share_link.rs`.
    /// (A cloud ticket as v2 JSON is still read: development builds of 0.2.0 wrote them.)
    pub(crate) fn decode_v2_payload(payload: &str) -> Result<Self, TicketError> {
        let bytes = URL_SAFE_NO_PAD.decode(payload)?;
        let ticket: Self = serde_json::from_slice(&bytes)?;
        // The JSON form was never written for compact tickets; one that claims to be is
        // somebody's experiment, not a link.
        if matches!(ticket, LightningTicket::P2pCompact(_)) {
            return Err(TicketError::Malformed);
        }
        Ok(ticket)
    }

    /// The share id, whatever kind of link it is.
    pub fn share_id(&self) -> Uuid {
        match self {
            LightningTicket::P2p { share_id, .. }
            | LightningTicket::OpenListE2ee { share_id, .. }
            | LightningTicket::OpenListDirect { share_id, .. }
            | LightningTicket::Cloud { share_id, .. } => *share_id,
            LightningTicket::P2pCompact(compact) => compact.share_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn share_policy_checks() {
        let now = Utc::now();
        let policy = SharePolicy {
            expires_at: Some(now - Duration::seconds(1)),
            max_downloads: Some(3),
            password_hash: Some("hash".into()),
            burn_after_read: false,
        };
        assert!(policy.is_expired(now));
        assert!(!policy.is_exhausted(2));
        assert!(policy.is_exhausted(3));
        assert!(policy.requires_password());

        let burn = SharePolicy {
            burn_after_read: true,
            ..Default::default()
        };
        assert!(!burn.is_exhausted(0));
        assert!(burn.is_exhausted(1));
    }

    #[test]
    fn ticket_roundtrip() {
        let ticket = LightningTicket::P2p {
            share_id: Uuid::new_v4(),
            blob_ticket: "blobaaaa1234".into(),
            name: "project-folder".into(),
            is_dir: true,
            requires_password: true,
        };
        let uri = ticket.encode_uri().expect("encode");
        assert!(uri.starts_with(TICKET_URI_PREFIX));
        let decoded = LightningTicket::decode_uri(&uri).expect("decode");
        assert_eq!(ticket, decoded);
    }
}
