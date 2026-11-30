//! The settings in `config.toml`. Reading and writing the file is in `file.rs`.
//!
//! Every struct here is `#[serde(default)]`: a file written before a field existed still
//! loads, and the field takes its default. Unknown fields are ignored, so a file from a newer
//! version loads too. New fields therefore need nothing but a sensible `Default`.

mod defaults;
mod file;
mod proxy;
mod speed;
mod storage;
mod validate;

pub(crate) use file::back_up_before_migration;
pub use file::{ConfigRecovery, LoadedConfig, PRE_MIGRATION_BACKUP};
pub use proxy::{ProxyConfig, ProxyRuleConfig};
pub use speed::{CongestionSetting, QuicWindows, RelayEntry, PARALLEL_STREAMS_RANGE};
pub use storage::{
    migrate_legacy_openlist, LegacyMigration, StorageBackendConfig, StorageConfig, StorageKind,
    DEFAULT_BASE_DIR,
};
pub(crate) use storage::{secret_error_kind, secret_key};
pub use validate::{
    ConfigIssue, BRIDGE_PORT_RANGE, CLIPBOARD_HISTORY_RANGE, MAX_DEVICE_NAME_CHARS,
};

use crate::error::{AppError, ErrorCode};
use directories::ProjectDirs;
use lightning_storage::OpenListConfig;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub clipboard_popup: String,
    pub quick_send: String,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        if cfg!(target_os = "macos") {
            Self {
                clipboard_popup: "Cmd+Shift+V".into(),
                quick_send: "Cmd+Shift+L".into(),
            }
        } else {
            Self {
                clipboard_popup: "Ctrl+Shift+V".into(),
                quick_send: "Ctrl+Shift+L".into(),
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BridgeConfig {
    pub enabled: bool,
    pub port: u16,
    pub enable_mdns: bool,
    /// Serve HTTPS with the bridge's own self-signed certificate. Its key is kept for good, so
    /// native clients can pin it (the pin travels in the pairing QR); browsers cannot pin and
    /// warn about the certificate on first use.
    pub enable_tls: bool,
    /// Reject raw Bearer tokens over non-TLS HTTP by default; require TLS or signed requests.
    pub allow_insecure_http_bearer: bool,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 53318,
            enable_mdns: true,
            enable_tls: true,
            allow_insecure_http_bearer: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub custom_relay_url: Option<String>,
    /// Announce this device on the local network (mDNS) and listen for other Lightning
    /// devices there, so that paired desktops and the sender of a link on the same network
    /// find each other directly, also without internet. What it shows the network: that
    /// Lightning runs here, with this device's node id (no name). Off means peers are found
    /// through n0's lookup service and relays only.
    pub lan_discovery: bool,
    /// `[network.proxy]`: how Lightning reaches the internet (see `config/proxy.rs`).
    pub proxy: ProxyConfig,
    /// More relay servers, each with an optional token. Used next to n0's relays (see
    /// `default_relays`); the node takes the one with the lowest latency as its home relay.
    /// Ignored while `custom_relay_url` is set, which keeps its old meaning: that one relay
    /// and no other.
    pub relays: Vec<RelayEntry>,
    /// Whether n0's public relays stay in the list next to `relays`. Without `relays` they
    /// are always used.
    pub default_relays: bool,
    /// QUIC flow-control windows: `long_range` (16 MiB per stream, 64 MiB per connection,
    /// for paths up to about 250 ms) or `standard` (the QUIC library's 1.25 MB / 10 MB).
    pub quic_windows: QuicWindows,
    /// Congestion controller: `cubic` (default) or `bbr3`. Takes effect at the next start.
    pub congestion_control: CongestionSetting,
    /// Streams a large file (32 MiB and more) is fetched over at once, per sender; 1 fetches
    /// everything on one stream. Between 1 and 16.
    pub parallel_streams: u8,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            custom_relay_url: None,
            lan_discovery: true,
            proxy: ProxyConfig::default(),
            relays: Vec::new(),
            default_relays: true,
            quic_windows: QuicWindows::default(),
            congestion_control: CongestionSetting::default(),
            parallel_streams: speed::DEFAULT_PARALLEL_STREAMS,
        }
    }
}

impl NetworkConfig {
    /// The custom relay to use: `Ok(None)` when none is set, an error when the value cannot
    /// work as a relay address. It is free text in Settings, and iroh refuses to start on a
    /// value it cannot parse, so nothing may be passed on unchecked.
    pub fn relay_url(&self) -> Result<Option<String>, AppError> {
        let Some(raw) = self
            .custom_relay_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        // `relay.example.com:443` parses as a URL too, with scheme `relay.example.com`, so
        // the scheme and host are checked and not just whether it parses.
        let usable = reqwest::Url::parse(raw).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some_and(|h| !h.is_empty())
        });
        if usable {
            Ok(Some(raw.to_owned()))
        } else {
            Err(AppError::new(
                ErrorCode::InvalidConfig,
                "the custom relay must be an http(s) URL such as https://relay.example.com",
            ))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetryConfig {
    /// Opt-in anonymous usage statistics, off by default. Has no effect unless
    /// `endpoint_url` is set, and `DO_NOT_TRACK=1` overrides it.
    pub enabled: bool,
    /// Independent random UUID, never derived from hardware or iroh NodeID.
    pub install_id: Uuid,
    /// The telemetry server to send to: https, or http to this computer. There is no
    /// built-in server: while this is unset nothing is collected or sent.
    pub endpoint_url: Option<String>,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            install_id: Uuid::new_v4(),
            endpoint_url: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdaterConfig {
    /// Single official release channel: silent check + background download.
    pub auto_check_and_download: bool,
    pub custom_endpoint_url: Option<String>,
    pub mirror_prefix: Option<String>,
    pub proxy_url: Option<String>,
}

impl Default for UpdaterConfig {
    fn default() -> Self {
        Self {
            auto_check_and_download: true,
            custom_endpoint_url: None,
            mirror_prefix: None,
            proxy_url: None,
        }
    }
}

impl UpdaterConfig {
    /// Resolve the effective update manifest URL applying custom endpoint or mirror prefix.
    pub fn resolve_manifest_url(&self, default_manifest_url: &str) -> String {
        let base = self
            .custom_endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_manifest_url);

        if let Some(prefix) = self
            .mirror_prefix
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let clean_prefix = prefix.trim_end_matches('/');
            format!("{clean_prefix}/{base}")
        } else {
            base.to_string()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipboardConfig {
    pub enabled: bool,
    pub sync_with_trusted_devices: bool,
    pub max_history: usize,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sync_with_trusted_devices: true,
            max_history: 100,
        }
    }
}

/// What this device tells others about the person using it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacyConfig {
    /// Send a name and platform (`PeerInfo`) to the devices this one talks to: whoever
    /// downloads a link (sender's name), the sender of a link this user downloads (own name),
    /// invites and pairing. Off: nothing is sent, other people see this device by its key
    /// fingerprint only and cannot be suggested as contacts on the other side.
    pub share_identity: bool,
    /// Let the user's People see when this device is online: answer their presence pings,
    /// and ping them in turn (a ping says as much as its answer). Off: People see this
    /// device as offline and this device shows no presence for them; what they queue for
    /// it still arrives on their next retry. The user's own devices always see it. On for
    /// a file that does not say (0.1.0 answered contacts' pings already).
    pub share_presence: bool,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            share_identity: true,
            share_presence: true,
        }
    }
}

/// Who may ask to send this device files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestPolicy {
    /// The user's People, and the people the user has downloaded a link from.
    #[default]
    PeopleAndSenders,
    /// Also the people who downloaded a link of the user's.
    PeopleAndRecent,
    /// Only the user's People.
    People,
    /// Nobody but the user's own devices.
    Nobody,
}

/// Files that other people send this device directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ReceiveConfig {
    /// Who may send a request. The user's own trusted devices always may.
    pub requests_from: RequestPolicy,
    /// The largest offer taken without asking from a person set to "always accept"; anything
    /// larger becomes a request.
    pub auto_accept_max_bytes: u64,
}

impl Default for ReceiveConfig {
    fn default() -> Self {
        Self {
            requests_from: RequestPolicy::default(),
            auto_accept_max_bytes: 2 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub device_id: Uuid,
    pub device_name: String,
    /// "Your name": what other people see this user as. Unset: the device name is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// `"auto"`, `"zh-CN"`, or `"en-US"`.
    pub locale: String,
    pub onboarding_completed: bool,
    /// `"system"`, `"light"`, or `"dark"`.
    pub theme: String,
    pub native_vibrancy: bool,
    pub autostart: bool,
    pub download_dir: PathBuf,
    pub shortcuts: HotkeyConfig,
    pub bridge: BridgeConfig,
    pub network: NetworkConfig,
    /// The user's cloud storage backends. Not changed by `update_config`: it has commands of
    /// its own, which keep the passwords in the secret store.
    pub storage: StorageConfig,
    /// `[openlist]` as 0.1.0 wrote it, password included, until the service moves it into
    /// `storage` and the secret store ([`migrate_legacy_openlist`]). Never written back once
    /// it is gone; never shown to a webview.
    #[serde(rename = "openlist", skip_serializing_if = "Option::is_none")]
    pub legacy_openlist: Option<OpenListConfig>,
    pub telemetry: TelemetryConfig,
    pub updater: UpdaterConfig,
    pub clipboard: ClipboardConfig,
    pub privacy: PrivacyConfig,
    pub receive: ReceiveConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            device_id: Uuid::new_v4(),
            device_name: defaults::device_name(),
            display_name: None,
            locale: "auto".into(),
            onboarding_completed: false,
            theme: "system".into(),
            native_vibrancy: true,
            autostart: false,
            download_dir: defaults::download_dir(),
            shortcuts: HotkeyConfig::default(),
            bridge: BridgeConfig::default(),
            network: NetworkConfig::default(),
            storage: StorageConfig::default(),
            legacy_openlist: None,
            telemetry: TelemetryConfig::default(),
            updater: UpdaterConfig::default(),
            clipboard: ClipboardConfig::default(),
            privacy: PrivacyConfig::default(),
            receive: ReceiveConfig::default(),
        }
    }
}

/// A switch that exposes what the user copies or does. `section` and `key` are where it lives
/// in the file.
struct PrivacyToggle {
    section: &'static str,
    key: &'static str,
    turn_off: fn(&mut AppConfig),
}

const PRIVACY_TOGGLES: &[PrivacyToggle] = &[
    PrivacyToggle {
        section: "clipboard",
        key: "enabled",
        turn_off: |c| c.clipboard.enabled = false,
    },
    PrivacyToggle {
        section: "clipboard",
        key: "sync_with_trusted_devices",
        turn_off: |c| c.clipboard.sync_with_trusted_devices = false,
    },
    PrivacyToggle {
        section: "telemetry",
        key: "enabled",
        turn_off: |c| c.telemetry.enabled = false,
    },
    PrivacyToggle {
        section: "privacy",
        key: "share_identity",
        turn_off: |c| c.privacy.share_identity = false,
    },
    // Not `privacy.share_presence`: 0.1.0 already answered its contacts' presence pings, so
    // an upgraded config that does not state it keeps doing that (owner decision for 0.2.0).
];

impl AppConfig {
    pub fn default_data_dir() -> PathBuf {
        ProjectDirs::from("dev", "lightning", "Lightning")
            .map(|p| p.data_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".lightning-data"))
    }

    /// The defaults, with everything that exposes what the user copies or does switched
    /// off. This is what a setting falls back to when an existing config file cannot say what
    /// the user had chosen: recovering from a damaged file must never turn sharing on.
    pub fn recovery_defaults() -> Self {
        let mut config = Self::default();
        for toggle in PRIVACY_TOGGLES {
            (toggle.turn_off)(&mut config);
        }
        config
    }

    /// Return a sanitized copy safe for diagnostic bundle exports (no passwords or tokens).
    pub fn sanitized_for_diagnostics(&self) -> Self {
        let mut copy = self.clone();
        copy.device_name = "<redacted>".into();
        copy.display_name = copy.display_name.map(|_| "<redacted>".into());
        // Of a storage backend only its kind and switches are kept.
        let configured_text = |value: &str| {
            if value.trim().is_empty() {
                String::new()
            } else {
                "<configured>".to_owned()
            }
        };
        for backend in &mut copy.storage.backends {
            backend.label = configured_text(&backend.label);
            backend.endpoint_url = configured_text(&backend.endpoint_url);
            backend.username = "<redacted>".into();
            backend.base_dir = "<redacted>".into();
            backend.site_url = backend.site_url.take().map(|_| "<configured>".into());
            backend.proxy_url = backend.proxy_url.take().map(|_| "<configured>".into());
        }
        if let Some(legacy) = copy.legacy_openlist.as_mut() {
            legacy.endpoint_url = configured_text(&legacy.endpoint_url);
            legacy.username = "<redacted>".into();
            legacy.password = "<redacted>".into();
            legacy.base_dir = "<redacted>".into();
            legacy.public_base_url = legacy.public_base_url.take().map(|_| "<configured>".into());
            legacy.proxy_url = legacy.proxy_url.take().map(|_| "<configured>".into());
        }
        copy.updater.proxy_url = copy.updater.proxy_url.map(|_| "<configured>".into());
        // The download folder holds the OS user name; the custom addresses can name a
        // private host. Whether they are set is what helps, not what they are.
        copy.download_dir = PathBuf::from("<redacted>");
        let configured = |value: Option<String>| value.map(|_| "<configured>".to_owned());
        copy.network.custom_relay_url = configured(copy.network.custom_relay_url);
        for relay in &mut copy.network.relays {
            relay.url = "<configured>".into();
            relay.auth_token = relay.auth_token.take().map(|_| "<redacted>".into());
        }
        copy.telemetry.endpoint_url = configured(copy.telemetry.endpoint_url);
        copy.updater.custom_endpoint_url = configured(copy.updater.custom_endpoint_url);
        copy.updater.mirror_prefix = configured(copy.updater.mirror_prefix);
        if !copy.network.proxy.manual_url.trim().is_empty() {
            copy.network.proxy.manual_url = "<configured>".into();
        }
        if !copy.network.proxy.no_proxy.is_empty() {
            copy.network.proxy.no_proxy = vec!["<configured>".into()];
        }
        if !copy.network.proxy.username.is_empty() {
            copy.network.proxy.username = "<redacted>".into();
        }
        for rule in &mut copy.network.proxy.rules {
            if rule.target.contains(':') {
                rule.target = "<configured>".into();
            }
        }
        copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_manifest_mirror_resolution() {
        let mut cfg = UpdaterConfig::default();
        assert_eq!(
            cfg.resolve_manifest_url("https://github.com/a/b/releases/latest/download/latest.json"),
            "https://github.com/a/b/releases/latest/download/latest.json"
        );
        cfg.mirror_prefix = Some("https://mirror.example.com/".into());
        assert_eq!(
            cfg.resolve_manifest_url("https://github.com/a/b/releases/latest/download/latest.json"),
            "https://mirror.example.com/https://github.com/a/b/releases/latest/download/latest.json"
        );
    }

    #[test]
    fn lan_discovery_is_on_unless_the_file_says_otherwise() {
        let unstated: NetworkConfig =
            toml::from_str("custom_relay_url = \"https://r.example\"").unwrap();
        assert!(unstated.lan_discovery);
        let off: NetworkConfig = toml::from_str("lan_discovery = false").unwrap();
        assert!(!off.lan_discovery);
        assert!(AppConfig::default().network.lan_discovery);
    }

    #[test]
    fn custom_relay_url_must_be_an_http_url_with_a_host() {
        let relay = |value: Option<&str>| {
            NetworkConfig {
                custom_relay_url: value.map(String::from),
                ..NetworkConfig::default()
            }
            .relay_url()
        };

        assert_eq!(relay(None).unwrap(), None);
        // Blank is "not set", not an error.
        assert_eq!(relay(Some("")).unwrap(), None);
        assert_eq!(relay(Some("   ")).unwrap(), None);
        assert_eq!(
            relay(Some("https://relay.example.com")).unwrap().as_deref(),
            Some("https://relay.example.com")
        );
        assert_eq!(
            relay(Some("  http://10.0.0.5:3340/  ")).unwrap().as_deref(),
            Some("http://10.0.0.5:3340/")
        );

        for typo in [
            "relay.example.com",
            "https//relay.example.com",
            "not a url",
            // These parse as URLs, with the host name as the scheme.
            "relay.example.com:443",
            "localhost:3340",
            "ftp://relay.example.com",
            "https://",
        ] {
            let err = relay(Some(typo)).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidConfig, "{typo}");
        }
    }

    #[test]
    fn recovery_defaults_share_nothing() {
        let config = AppConfig::recovery_defaults();
        assert!(!config.clipboard.enabled);
        assert!(!config.clipboard.sync_with_trusted_devices);
        assert!(!config.telemetry.enabled);
        assert!(!config.privacy.share_identity);
        // Everything else is the ordinary default.
        assert!(config.bridge.enabled);
        assert_eq!(config.clipboard.max_history, 100);
    }

    #[test]
    fn diagnostics_config_redacts_secrets() {
        let mut cfg = AppConfig {
            device_name: "Alice-PC".into(),
            display_name: Some("Alice Liddell".into()),
            ..Default::default()
        };
        cfg.storage.backends.push(StorageBackendConfig {
            id: Uuid::new_v4(),
            label: "Alice's NAS".into(),
            endpoint_url: "https://priv.example.com/dav".into(),
            username: "alice-login".into(),
            base_dir: "alice-drops".into(),
            site_url: Some("https://site.priv.example.com".into()),
            ..Default::default()
        });
        cfg.legacy_openlist = Some(OpenListConfig {
            endpoint_url: "https://old.priv.example.com/dav".into(),
            username: "alice-old".into(),
            password: "supersecret".into(),
            ..Default::default()
        });
        cfg.download_dir = PathBuf::from("/Users/alice/Downloads/Lightning");
        cfg.network.custom_relay_url = Some("https://relay.alice.internal".into());
        cfg.telemetry.endpoint_url = Some("https://t.alice.internal".into());
        cfg.updater.custom_endpoint_url = Some("https://upd.alice.internal/latest.json".into());
        cfg.updater.mirror_prefix = Some("https://mirror.alice.internal/".into());
        let safe = cfg.sanitized_for_diagnostics();
        let serialized = toml::to_string(&safe).unwrap();
        assert!(!serialized.contains("Alice-PC"));
        assert!(!serialized.contains("Liddell"));
        assert!(!serialized.contains("priv.example.com"));
        assert!(!serialized.contains("supersecret"));
        assert!(!serialized.contains("alice"), "{serialized}");
    }
}
