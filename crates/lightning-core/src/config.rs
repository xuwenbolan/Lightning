use directories::{ProjectDirs, UserDirs};
use lightning_storage::OpenListConfig;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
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
pub struct BridgeConfig {
    pub enabled: bool,
    pub port: u16,
    pub enable_mdns: bool,
    /// Enable HTTPS (persistent self-signed TLS + SHA-256/BLAKE3 fingerprint pinning).
    #[serde(default = "default_true")]
    pub enable_tls: bool,
    /// Reject raw Bearer tokens over non-TLS HTTP by default; require TLS or signed requests.
    #[serde(default)]
    pub allow_insecure_http_bearer: bool,
}

fn default_true() -> bool {
    true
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NetworkConfig {
    pub custom_relay_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryConfig {
    /// Privacy-first opt-in anonymous telemetry (DISABLED by default for personal tools).
    /// Also respects `DO_NOT_TRACK=1`.
    pub enabled: bool,
    /// Independent random UUID, never derived from hardware or iroh NodeID.
    pub install_id: Uuid,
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
pub struct ClipboardConfig {
    pub enabled: bool,
    pub sync_with_trusted_devices: bool,
    pub sync_via_openlist: bool,
    pub max_history: usize,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sync_with_trusted_devices: true,
            sync_via_openlist: false,
            max_history: 100,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub device_id: Uuid,
    pub device_name: String,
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
    pub openlist: OpenListConfig,
    pub telemetry: TelemetryConfig,
    pub updater: UpdaterConfig,
    pub clipboard: ClipboardConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        let default_name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "Lightning-Device".into());
        let download_dir = UserDirs::new()
            .and_then(|u| u.download_dir().map(|d| d.join("Lightning")))
            .unwrap_or_else(|| PathBuf::from("./downloads"));

        Self {
            device_id: Uuid::new_v4(),
            device_name: default_name,
            locale: "auto".into(),
            onboarding_completed: false,
            theme: "system".into(),
            native_vibrancy: true,
            autostart: false,
            download_dir,
            shortcuts: HotkeyConfig::default(),
            bridge: BridgeConfig::default(),
            network: NetworkConfig::default(),
            openlist: OpenListConfig {
                base_dir: "lightning-drop".into(),
                ..Default::default()
            },
            telemetry: TelemetryConfig::default(),
            updater: UpdaterConfig::default(),
            clipboard: ClipboardConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn default_data_dir() -> PathBuf {
        ProjectDirs::from("dev", "lightning", "Lightning")
            .map(|p| p.data_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".lightning-data"))
    }

    pub fn load_or_default(data_dir: &Path) -> anyhow::Result<Self> {
        let path = data_dir.join("config.toml");
        if !path.exists() {
            let cfg = Self::default();
            cfg.save(data_dir)?;
            return Ok(cfg);
        }
        let raw = std::fs::read_to_string(&path)?;
        let cfg: Self = toml::from_str(&raw)?;
        Ok(cfg)
    }

    pub fn save(&self, data_dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(data_dir)?;
        let path = data_dir.join("config.toml");
        let raw = toml::to_string_pretty(self)?;
        std::fs::write(path, raw)?;
        Ok(())
    }

    /// Return a sanitized copy safe for diagnostic bundle exports (no passwords or tokens).
    pub fn sanitized_for_diagnostics(&self) -> Self {
        let mut copy = self.clone();
        copy.device_name = "<redacted>".into();
        copy.openlist.endpoint_url = if copy.openlist.endpoint_url.is_empty() {
            String::new()
        } else {
            "<configured>".into()
        };
        copy.openlist.username = "<redacted>".into();
        copy.openlist.password = "<redacted>".into();
        copy.openlist.public_base_url =
            copy.openlist.public_base_url.map(|_| "<configured>".into());
        copy.openlist.proxy_url = copy.openlist.proxy_url.map(|_| "<configured>".into());
        copy.updater.proxy_url = copy.updater.proxy_url.map(|_| "<configured>".into());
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
    fn diagnostics_config_redacts_secrets() {
        let mut cfg = AppConfig {
            device_name: "Alice-PC".into(),
            ..Default::default()
        };
        cfg.openlist.endpoint_url = "https://priv.example.com/dav".into();
        cfg.openlist.password = "supersecret".into();
        let safe = cfg.sanitized_for_diagnostics();
        let serialized = toml::to_string(&safe).unwrap();
        assert!(!serialized.contains("Alice-PC"));
        assert!(!serialized.contains("priv.example.com"));
        assert!(!serialized.contains("supersecret"));
    }
}
