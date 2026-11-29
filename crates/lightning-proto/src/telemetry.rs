use crate::control::ChannelKind;
use crate::share::ShareMode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Coarse size bucket to avoid leaking exact file sizes in anonymous telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeBucket {
    TinyUnder1Mb,
    Small1To10Mb,
    Medium10To100Mb,
    Large100MbTo1Gb,
    HugeOver1Gb,
}

impl SizeBucket {
    pub fn from_bytes(bytes: u64) -> Self {
        const MB: u64 = 1024 * 1024;
        const GB: u64 = 1024 * MB;
        match bytes {
            0..MB => Self::TinyUnder1Mb,
            MB..10_485_760 => Self::Small1To10Mb,
            10_485_760..104_857_600 => Self::Medium10To100Mb,
            104_857_600..GB => Self::Large100MbTo1Gb,
            _ => Self::HugeOver1Gb,
        }
    }
}

/// Strictly allowlisted anonymous telemetry events.
/// Compile-time design guarantees zero PII: no IP, device name, filename, clipboard text,
/// OpenList URL, credentials, NodeID, or share password can be represented here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TelemetryEvent {
    AppStart {
        install_id: Uuid,
        os: String,
        arch: String,
        app_version: String,
        locale: String,
        timestamp: DateTime<Utc>,
    },
    TransferFinished {
        install_id: Uuid,
        mode: ShareMode,
        channel: ChannelKind,
        size_bucket: SizeBucket,
        duration_ms: u64,
        success: bool,
        error_code: Option<String>,
        timestamp: DateTime<Utc>,
    },
    CrashReport {
        install_id: Uuid,
        os: String,
        app_version: String,
        sanitized_summary: String,
        timestamp: DateTime<Utc>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_bucket_classification() {
        assert_eq!(SizeBucket::from_bytes(0), SizeBucket::TinyUnder1Mb);
        assert_eq!(
            SizeBucket::from_bytes(5 * 1024 * 1024),
            SizeBucket::Small1To10Mb
        );
        assert_eq!(
            SizeBucket::from_bytes(50 * 1024 * 1024),
            SizeBucket::Medium10To100Mb
        );
        assert_eq!(
            SizeBucket::from_bytes(500 * 1024 * 1024),
            SizeBucket::Large100MbTo1Gb
        );
        assert_eq!(
            SizeBucket::from_bytes(2 * 1024 * 1024 * 1024),
            SizeBucket::HugeOver1Gb
        );
    }
}
