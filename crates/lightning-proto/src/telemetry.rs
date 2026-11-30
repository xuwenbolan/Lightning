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

/// The operating system, as one of a fixed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryOs {
    Windows,
    Macos,
    Linux,
    Other,
}

impl TelemetryOs {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "windows" => Self::Windows,
            "macos" => Self::Macos,
            "linux" => Self::Linux,
            _ => Self::Other,
        }
    }
}

/// The processor architecture, as one of a fixed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryArch {
    X86_64,
    Aarch64,
    Other,
}

impl TelemetryArch {
    pub fn current() -> Self {
        match std::env::consts::ARCH {
            "x86_64" => Self::X86_64,
            "aarch64" => Self::Aarch64,
            _ => Self::Other,
        }
    }
}

/// The UI language setting, as one of a fixed set: the setting is free text in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryLocale {
    Auto,
    ZhCn,
    EnUs,
    Other,
}

impl TelemetryLocale {
    pub fn from_setting(locale: &str) -> Self {
        match locale {
            "auto" => Self::Auto,
            "zh-CN" => Self::ZhCn,
            "en-US" => Self::EnUs,
            _ => Self::Other,
        }
    }
}

/// An app version: three numbers, written `1.2.3`. Anything after them (`-beta.1`) is
/// dropped, so no text can travel in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppVersion {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl AppVersion {
    /// The leading `major.minor.patch` of `version`; missing or unreadable parts are 0.
    pub fn parse_lenient(version: &str) -> Self {
        let mut parts = version
            .split(|c: char| !c.is_ascii_digit())
            .map(|part| part.parse::<u16>().unwrap_or(0));
        Self {
            major: parts.next().unwrap_or(0),
            minor: parts.next().unwrap_or(0),
            patch: parts.next().unwrap_or(0),
        }
    }
}

impl std::fmt::Display for AppVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl Serialize for AppVersion {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for AppVersion {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let parsed = Self::parse_lenient(&raw);
        if parsed.to_string() == raw {
            Ok(parsed)
        } else {
            Err(serde::de::Error::custom("an app version is three numbers"))
        }
    }
}

/// Which kind of transfer failed. Deliberately coarse: no error text, no code detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferFailure {
    P2pReceiveFailed,
    /// Wire names kept from 0.1.0.
    #[serde(rename = "openlist_upload_failed")]
    CloudUploadFailed,
    #[serde(rename = "openlist_receive_failed")]
    CloudReceiveFailed,
}

/// Strictly allowlisted anonymous telemetry events, sent only when the user opted in AND a
/// telemetry server is configured.
///
/// Closed by construction: every field is a random install id, a timestamp, a number, a
/// bool or one of the fixed enums above. There is no `String` anywhere, so no IP, device
/// name, file name, clipboard text, URL, credential, NodeID or error message can be put
/// into an event. Keep it that way: a new field is a new enum or a number (sizes in
/// [`SizeBucket`]s), never text. The test below fails on a free-form string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TelemetryEvent {
    AppStart {
        install_id: Uuid,
        os: TelemetryOs,
        arch: TelemetryArch,
        app_version: AppVersion,
        locale: TelemetryLocale,
        timestamp: DateTime<Utc>,
    },
    TransferFinished {
        install_id: Uuid,
        mode: ShareMode,
        channel: ChannelKind,
        size_bucket: SizeBucket,
        duration_ms: u64,
        success: bool,
        error_code: Option<TransferFailure>,
        timestamp: DateTime<Utc>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One of every event, with every optional field filled in. The `match` makes a new
    /// variant fail to compile here until it is added.
    fn one_of_each() -> Vec<TelemetryEvent> {
        let install_id = Uuid::new_v4();
        let timestamp = Utc::now();
        let events = vec![
            TelemetryEvent::AppStart {
                install_id,
                os: TelemetryOs::current(),
                arch: TelemetryArch::current(),
                app_version: AppVersion::parse_lenient("0.1.0"),
                locale: TelemetryLocale::from_setting("Alice's secret locale"),
                timestamp,
            },
            TelemetryEvent::TransferFinished {
                install_id,
                mode: ShareMode::CloudArchive,
                channel: ChannelKind::Cloud,
                size_bucket: SizeBucket::Small1To10Mb,
                duration_ms: 1234,
                success: false,
                error_code: Some(TransferFailure::CloudUploadFailed),
                timestamp,
            },
        ];
        for event in &events {
            match event {
                TelemetryEvent::AppStart { .. } | TelemetryEvent::TransferFinished { .. } => {}
            }
        }
        events
    }

    /// Every string in a serialized event is the event tag, an enum token, the install id,
    /// the timestamp or the version: nothing free-form. Adding a `String` field makes the
    /// value of that field show up here as text that is none of these.
    #[test]
    fn events_hold_no_free_form_text() {
        fn strings(value: &serde_json::Value, out: &mut Vec<String>) {
            match value {
                serde_json::Value::String(s) => out.push(s.clone()),
                serde_json::Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
                serde_json::Value::Object(map) => map.values().for_each(|v| strings(v, out)),
                _ => {}
            }
        }
        let is_token = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        };
        for event in one_of_each() {
            let json = serde_json::to_value(&event).unwrap();
            let mut found = Vec::new();
            strings(&json, &mut found);
            for s in found {
                let allowed = is_token(&s)
                    || Uuid::parse_str(&s).is_ok()
                    || DateTime::parse_from_rfc3339(&s).is_ok()
                    || serde_json::from_value::<AppVersion>(serde_json::Value::String(s.clone()))
                        .is_ok();
                assert!(allowed, "free-form text {s:?} in {json}");
            }
            // And it reads back.
            assert_eq!(
                serde_json::from_value::<TelemetryEvent>(json).unwrap(),
                event
            );
        }
    }

    #[test]
    fn versions_and_locales_carry_no_text() {
        assert_eq!(
            AppVersion::parse_lenient("1.22.3-beta.4").to_string(),
            "1.22.3"
        );
        assert_eq!(AppVersion::parse_lenient("garbage").to_string(), "0.0.0");
        assert!(serde_json::from_str::<AppVersion>("\"1.2.3 alice\"").is_err());
        assert_eq!(
            TelemetryLocale::from_setting("zh-CN"),
            TelemetryLocale::ZhCn
        );
        assert_eq!(
            TelemetryLocale::from_setting("/home/alice"),
            TelemetryLocale::Other
        );
    }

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
