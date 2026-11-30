//! `network.proxy.*`: Lightning's own proxy settings (docs/proxy-and-routes.md §8), and
//! how they and the per-service `proxy_url` fields become the network environment's
//! [`ProxySettings`].

use super::AppConfig;
use lightning_netenv::{
    BypassList, ProxyEndpoint, ProxyMode, ProxySettings, ProxyUrlError, Purpose, RelayPolicy,
    RouteRule, RuleMode,
};
use lightning_secrets::SecretKey;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The shortest and longest `cache_ttl_secs` Settings takes: a minute, a week.
const CACHE_TTL_RANGE: std::ops::RangeInclusive<u64> = 60..=7 * 24 * 60 * 60;

/// `[[network.proxy.rules]]`: how one destination goes, whatever the mode says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyRuleConfig {
    /// `openlist` (the OpenList server and link downloads), `updater`, `telemetry`, `relay`
    /// (every relay), `relay:<url>` (one relay) or `host:<suffix>` (that host and its
    /// subdomains).
    #[serde(rename = "match")]
    pub target: String,
    /// `direct`, `proxy` (direct while the proxy fails), `proxy_only` (never direct: with no
    /// proxy nothing is sent) or `auto` (measured).
    pub mode: RuleMode,
}

/// `[network.proxy]`. Every key has a default, so files without the section load as
/// "automatic".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    /// `auto` (default): the system proxy when there is one, else direct. `system`: the
    /// system settings. `manual`: `manual_url` for everything that is not local. `off`:
    /// direct, whatever the system says (the per-service proxies still apply).
    pub mode: ProxyMode,
    /// The proxy for `manual`: `http://`, `https://` or `socks5h://` (also `socks5://`),
    /// `host[:port]`, optionally with a user name. Never a password: the file is plain
    /// text. Empty when unset.
    pub manual_url: String,
    /// The relay connection: `auto` (through the proxy when it can tunnel, which SOCKS
    /// cannot), `direct`, or `proxy` (refused when the only proxy is SOCKS).
    pub relay: RelayPolicy,
    /// Try direct UDP paths between devices (hole punching, the LAN). Off: everything goes
    /// through the relay, which hides this device's address from peers and also routes
    /// transfers on the local network through the relay. Takes effect at the next start.
    pub p2p_direct: bool,
    /// Extra destinations that go direct, in `NO_PROXY` syntax (`example.com`,
    /// `.corp.example`, `10.0.0.0/8`). The local network always goes direct.
    pub no_proxy: Vec<String>,
    /// The user name for the manual proxy (takes the place of one written into
    /// `manual_url`). Its password is kept in the system keychain under
    /// `lightning/proxy/<host>:<port>` (`LightningService::set_proxy_password`), never here.
    /// Empty when unset.
    pub username: String,
    /// In `auto` mode, measure the system proxy against direct per service in the
    /// background (a GET without credentials through each). Off: a choice changes only
    /// when real traffic fails.
    pub probe: bool,
    /// How long a measured choice is kept for a network, in seconds (60 to 604800).
    pub cache_ttl_secs: u64,
    /// Per-destination rules, the first that matches wins (empty by default; not shown in
    /// Settings in this version).
    pub rules: Vec<ProxyRuleConfig>,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            mode: ProxyMode::Auto,
            manual_url: String::new(),
            relay: RelayPolicy::Auto,
            p2p_direct: true,
            no_proxy: Vec::new(),
            username: String::new(),
            probe: true,
            cache_ttl_secs: lightning_netenv::DEFAULT_CACHE_TTL.as_secs(),
            rules: Vec::new(),
        }
    }
}

impl ProxyConfig {
    /// The manual proxy, checked. `Ok(None)` when none is set.
    pub fn manual(&self) -> Result<Option<ProxyEndpoint>, ProxyUrlError> {
        let raw = self.manual_url.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        // A bare `host:port` is accepted from the environment, but Settings asks for the
        // scheme so that SOCKS is never mistaken for HTTP.
        if !raw.contains("://") {
            return Err(ProxyUrlError::Scheme);
        }
        let endpoint = ProxyEndpoint::parse_setting(raw)?;
        if endpoint.scheme == lightning_netenv::ProxyScheme::Socks4 {
            return Err(ProxyUrlError::Scheme);
        }
        let mut endpoint = endpoint;
        let username = self.username.trim();
        if !username.is_empty() {
            endpoint.username = Some(username.to_owned());
        }
        Ok(Some(endpoint))
    }

    /// Where the manual proxy's password is kept: `lightning/proxy/<host>:<port>`. `None`
    /// without a usable manual proxy.
    pub fn password_key(&self) -> Option<SecretKey> {
        let manual = self.manual().ok().flatten()?;
        SecretKey::proxy(&manual.host, manual.port).ok()
    }

    /// The rules, as the network environment takes them (unreadable ones left out; Settings
    /// refuses them).
    pub fn route_rules(&self) -> Vec<RouteRule> {
        self.rules
            .iter()
            .filter_map(|rule| RouteRule::parse(&rule.target, rule.mode).ok())
            .collect()
    }
}

/// A per-service proxy (the default storage backend's `proxy_url`, `updater.proxy_url`), as the network
/// environment takes it. Unusable values are left out (Settings refuses them; an old file
/// may still hold one).
fn override_of(raw: Option<&str>) -> Option<ProxyEndpoint> {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| ProxyEndpoint::parse(raw).ok())
}

impl AppConfig {
    /// The network environment's settings: `network.proxy.*` and the per-service proxies.
    /// `env_first`: the environment variables come before the system's settings (the CLI;
    /// always on Linux).
    pub fn proxy_settings(&self, env_first: bool) -> ProxySettings {
        self.proxy_settings_with_password(env_first, None)
    }

    /// [`proxy_settings`](Self::proxy_settings) with the manual proxy's password (from the
    /// keychain). The password is used only with a user name.
    pub fn proxy_settings_with_password(
        &self,
        env_first: bool,
        password: Option<&str>,
    ) -> ProxySettings {
        let proxy = &self.network.proxy;
        let mut overrides = std::collections::BTreeMap::new();
        // The default storage backend's own proxy (0.1.0's `openlist.proxy_url`, which the
        // migration moves there) is the override for storage traffic.
        let storage_proxy = match self.storage.default_backend() {
            Some(backend) => backend.proxy_url.as_deref(),
            None => self
                .legacy_openlist
                .as_ref()
                .and_then(|legacy| legacy.proxy_url.as_deref()),
        };
        if let Some(storage) = override_of(storage_proxy) {
            overrides.insert(Purpose::OpenList, storage);
        }
        if let Some(updater) = override_of(self.updater.proxy_url.as_deref()) {
            overrides.insert(Purpose::Updater, updater);
        }
        let manual = proxy.manual().ok().flatten().map(|mut manual| {
            if manual.username.is_some() {
                manual.password = password.filter(|p| !p.is_empty()).map(str::to_owned);
            }
            manual
        });
        ProxySettings {
            mode: proxy.mode,
            manual,
            overrides,
            relay: proxy.relay,
            no_proxy: BypassList::from_entries(&proxy.no_proxy),
            env_first: env_first || cfg!(not(any(target_os = "macos", windows))),
            p2p_direct: proxy.p2p_direct,
            rules: proxy.route_rules(),
            probe: proxy.probe,
            cache_ttl: Duration::from_secs(
                proxy
                    .cache_ttl_secs
                    .clamp(*CACHE_TTL_RANGE.start(), *CACHE_TTL_RANGE.end()),
            ),
        }
    }
}

/// What is wrong with `network.proxy.*`, as `(dotted key, message)`.
pub(super) fn proxy_issue(config: &AppConfig) -> Option<(&'static str, String)> {
    let proxy = &config.network.proxy;
    let manual = match proxy.manual() {
        Ok(manual) => manual,
        Err(ProxyUrlError::Password) => {
            return Some((
                "network.proxy.manual_url",
                "the proxy address may not contain a password: the settings file is not the \
                 place for it"
                    .into(),
            ))
        }
        Err(_) => {
            return Some((
                "network.proxy.manual_url",
                "enter an address starting with http://, https:// or socks5h://".into(),
            ))
        }
    };
    if proxy.mode == ProxyMode::Manual && manual.is_none() {
        return Some((
            "network.proxy.manual_url",
            "a manual proxy needs an address".into(),
        ));
    }
    if proxy.relay == RelayPolicy::Proxy
        && proxy.mode == ProxyMode::Manual
        && manual.as_ref().is_some_and(|m| !m.speaks_connect())
    {
        return Some((
            "network.proxy.relay",
            "the relay connection needs an HTTP or HTTPS proxy; a SOCKS proxy cannot carry it"
                .into(),
        ));
    }
    if proxy
        .no_proxy
        .iter()
        .any(|entry| entry.trim().is_empty() || entry.contains([';', '\n']))
    {
        return Some((
            "network.proxy.no_proxy",
            "each exception must be one host, domain or address range".into(),
        ));
    }
    if proxy.username.contains([':', '@', '/']) || proxy.username.chars().any(char::is_control) {
        return Some((
            "network.proxy.username",
            "the user name may not contain `:`, `@` or `/`".into(),
        ));
    }
    if !CACHE_TTL_RANGE.contains(&proxy.cache_ttl_secs) {
        return Some((
            "network.proxy.cache_ttl_secs",
            "keep measured routes between a minute and a week (60 to 604800 seconds)".into(),
        ));
    }
    if proxy
        .rules
        .iter()
        .any(|rule| RouteRule::parse(&rule.target, rule.mode).is_err())
    {
        return Some((
            "network.proxy.rules",
            "a rule matches `openlist`, `updater`, `telemetry`, `relay`, `relay:<url>` or \
             `host:<suffix>`"
                .into(),
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn missing_section_means_automatic_with_direct_paths() {
        let cfg: AppConfig = toml::from_str("[network]\nlan_discovery = true\n").unwrap();
        assert_eq!(cfg.network.proxy, ProxyConfig::default());
        let settings = cfg.proxy_settings(false);
        assert_eq!(settings.mode, ProxyMode::Auto);
        assert!(settings.p2p_direct);
        assert!(settings.overrides.is_empty());
        let partial: ProxyConfig = toml::from_str("mode = \"off\"").unwrap();
        assert_eq!(partial.mode, ProxyMode::Off);
        assert!(partial.p2p_direct);
    }

    #[test]
    fn old_per_service_proxies_become_overrides() {
        let mut cfg = AppConfig {
            legacy_openlist: Some(lightning_storage::OpenListConfig {
                endpoint_url: "https://pan.example.com/dav".into(),
                proxy_url: Some("socks5://127.0.0.1:1080".into()),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        cfg.updater.proxy_url = Some("http://127.0.0.1:7890".into());
        let settings = cfg.proxy_settings(false);
        assert_eq!(settings.overrides[&Purpose::OpenList].port, 1080);
        assert_eq!(settings.overrides[&Purpose::Updater].port, 7890);
        // A value Settings would refuse is left out rather than breaking every request.
        cfg.updater.proxy_url = Some("::broken::".into());
        assert!(!cfg
            .proxy_settings(false)
            .overrides
            .contains_key(&Purpose::Updater));
    }

    #[test]
    fn manual_settings_are_checked() {
        let field = |cfg: &AppConfig| cfg.validate().err().map(|e| (e.code, e.field));
        let mut cfg = AppConfig::default();
        cfg.network.proxy.mode = ProxyMode::Manual;
        assert_eq!(
            field(&cfg),
            Some((
                ErrorCode::InvalidConfig,
                Some("network.proxy.manual_url".into())
            ))
        );
        for bad in [
            "127.0.0.1:7890",
            "ftp://h:1",
            "http://u:secret@h:1",
            "socks4://h:1",
        ] {
            cfg.network.proxy.manual_url = bad.into();
            assert_eq!(
                field(&cfg).and_then(|(_, f)| f).as_deref(),
                Some("network.proxy.manual_url"),
                "{bad}"
            );
        }
        for good in [
            "http://127.0.0.1:7890",
            "https://proxy.example.com",
            "socks5h://h:1080",
            "http://user@h:3128",
        ] {
            cfg.network.proxy.manual_url = good.into();
            assert_eq!(field(&cfg), None, "{good}");
        }
        cfg.network.proxy.manual_url = "socks5h://127.0.0.1:7891".into();
        cfg.network.proxy.relay = RelayPolicy::Proxy;
        assert_eq!(
            field(&cfg).and_then(|(_, f)| f).as_deref(),
            Some("network.proxy.relay")
        );
        cfg.network.proxy.relay = RelayPolicy::Auto;
        cfg.network.proxy.no_proxy = vec!["a.example; b.example".into()];
        assert_eq!(
            field(&cfg).and_then(|(_, f)| f).as_deref(),
            Some("network.proxy.no_proxy")
        );
    }

    #[test]
    fn settings_follow_the_config() {
        let mut cfg = AppConfig::default();
        cfg.network.proxy.mode = ProxyMode::Manual;
        cfg.network.proxy.manual_url = "http://127.0.0.1:7890".into();
        cfg.network.proxy.p2p_direct = false;
        cfg.network.proxy.no_proxy = vec!["corp.example".into()];
        let settings = cfg.proxy_settings(true);
        assert_eq!(settings.manual.unwrap().port, 7890);
        assert!(!settings.p2p_direct);
        assert!(settings.env_first);
        assert!(settings.no_proxy.matches_host("dav.corp.example"));
    }
}
