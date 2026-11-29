use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardKind {
    Text,
    ImagePng,
    FileRef,
}

/// Stored as JSON in the `clipboard_history` table and sent between devices, so every field
/// added after 0.1.0 needs `#[serde(default)]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardItem {
    pub id: Uuid,
    pub kind: ClipboardKind,
    /// BLAKE3 hex hash of payload content for echo-loop prevention.
    pub content_hash: String,
    pub text: Option<String>,
    /// Optional base64-encoded PNG data for image clipboard sync.
    pub image_b64: Option<String>,
    pub file_name: Option<String>,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub source_device_id: String,
    #[serde(default)]
    pub source_device_name: String,
    #[serde(default)]
    pub pinned: bool,
    pub created_at: DateTime<Utc>,
}

/// WebDAV manifest compatible with Jeric-X/SyncClipboard (`SyncClipboard.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncClipboardProfileJson {
    #[serde(rename = "type")]
    pub kind: String,
    pub hash: String,
    pub text: String,
    pub has_data: bool,
    pub data_name: String,
    pub size: u64,
    pub synced_at: DateTime<Utc>,
}

impl SyncClipboardProfileJson {
    pub fn from_text(text: String, hash: String) -> Self {
        let size = text.len() as u64;
        Self {
            kind: "Text".to_string(),
            hash,
            text,
            has_data: false,
            data_name: String::new(),
            size,
            synced_at: Utc::now(),
        }
    }

    pub fn from_binary(kind: &str, hash: String, data_name: String, size: u64) -> Self {
        Self {
            kind: kind.to_string(),
            hash,
            text: data_name.clone(),
            has_data: true,
            data_name,
            size,
            synced_at: Utc::now(),
        }
    }
}
