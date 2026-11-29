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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareMode {
    /// Immediate P2P transfer to an online peer.
    P2pInstant,
    /// Background seeding in system tray waiting for receiver(s) to connect.
    P2pSeeding,
    /// Archived to OpenList (WebDAV) for asynchronous download.
    OpenListArchive,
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
    /// Hosted on OpenList WebDAV. E2EE protects confidentiality, and TTL cleanup is best-effort
    /// while the desktop client is online; raw OpenList direct links bypass download counts.
    OpenListNative,
}

/// Access & lifecycle policy inspired by diced/zipline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareRecord {
    pub id: Uuid,
    pub mode: ShareMode,
    pub control_scope: ShareControlScope,
    pub name: String,
    pub source_paths: Vec<String>,
    pub total_bytes: u64,
    pub file_count: u32,
    pub policy: SharePolicy,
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
}

/// Self-contained share ticket exchanged between sender and receiver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LightningTicket {
    P2p {
        share_id: Uuid,
        blob_ticket: String,
        name: String,
        is_dir: bool,
        requires_password: bool,
    },
    OpenListE2ee {
        share_id: Uuid,
        remote_path: String,
        key_b64: String,
        file_name: String,
        is_zip: bool,
        total_bytes: u64,
    },
    OpenListDirect {
        share_id: Uuid,
        download_url: String,
        file_name: String,
        total_bytes: u64,
    },
}

impl LightningTicket {
    pub fn encode_uri(&self) -> Result<String, TicketError> {
        let json = serde_json::to_vec(self)?;
        let encoded = URL_SAFE_NO_PAD.encode(json);
        Ok(format!("{TICKET_URI_PREFIX}{encoded}"))
    }

    pub fn decode_uri(uri: &str) -> Result<Self, TicketError> {
        let trimmed = uri.trim();
        let payload = trimmed
            .strip_prefix(TICKET_URI_PREFIX)
            .ok_or(TicketError::InvalidPrefix)?;
        let bytes = URL_SAFE_NO_PAD.decode(payload)?;
        let ticket = serde_json::from_slice(&bytes)?;
        Ok(ticket)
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
