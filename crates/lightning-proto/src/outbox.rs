use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

/// A file the desktop has queued for a phone paired over the LAN bridge. The phone has no P2P
/// node, so it fetches queued files from the bridge web page when the user taps download.
/// Stored as JSON in the `bridge_outbox` table, so every field added after 0.1.0 needs
/// `#[serde(default)]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxItem {
    pub id: Uuid,
    /// The bridge-paired device allowed to download this item.
    pub target_device_id: Uuid,
    /// Name shown to the phone and used for the downloaded file.
    pub name: String,
    #[serde(default)]
    pub size_bytes: u64,
    /// File on this desktop that is served. Never sent over the bridge.
    pub path: PathBuf,
    /// `path` is a zip this app built from a folder and should delete when the item goes.
    #[serde(default)]
    pub is_temp_archive: bool,
    #[serde(default)]
    pub downloads: u32,
    pub last_downloaded_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}
