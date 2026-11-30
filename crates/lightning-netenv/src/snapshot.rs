//! What the system (or the environment) says about proxies, at one moment.

use crate::bypass::BypassList;
use crate::endpoint::{ProxyEndpoint, ProxyScheme};
use serde::Serialize;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Where a snapshot was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxySource {
    /// macOS: `SCDynamicStoreCopyProxies` (System Settings > Network > Proxies).
    MacScDynamicStore,
    /// Windows: the user's WinINET settings (Settings > Network > Proxy).
    WinInet,
    /// Windows: the machine-wide WinHTTP proxy (`netsh winhttp set proxy`).
    WinHttp,
    /// `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`.
    Env,
    /// Linux: GNOME's `org.gnome.system.proxy`.
    Gnome,
    /// Linux: KDE's `kioslaverc`.
    Kde,
}

impl ProxySource {
    /// How Settings names the source: `macos`, `windows`, `env` or `desktop`.
    pub fn ui_name(self) -> &'static str {
        match self {
            Self::MacScDynamicStore => "macos",
            Self::WinInet | Self::WinHttp => "windows",
            Self::Env => "env",
            Self::Gnome | Self::Kde => "desktop",
        }
    }
}

/// An automatic proxy configuration the system names.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", content = "url", rename_all = "snake_case")]
pub enum PacSource {
    /// A PAC script at this address.
    Url(String),
    /// Web Proxy Auto-Discovery.
    Wpad,
}

/// The proxy settings one source gives, as read. Immutable; a new one is read on change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemProxySnapshot {
    pub source: Option<ProxySource>,
    /// For `http://` destinations.
    pub http: Option<ProxyEndpoint>,
    /// For `https://` destinations. A plain HTTP proxy that is used with `CONNECT`: what
    /// macOS calls the "Secure Web Proxy" and WinINET `https=`.
    pub https: Option<ProxyEndpoint>,
    /// For any destination the two above do not cover.
    pub socks: Option<ProxyEndpoint>,
    /// An automatic configuration (not evaluated by this version; see `ProxyStatus`).
    pub pac: Option<PacSource>,
    /// Destinations that go direct.
    pub bypass: BypassList,
}

impl SystemProxySnapshot {
    /// No proxy from this source.
    pub fn none() -> Self {
        Self::default()
    }

    /// Whether the source sets any proxy at all. A source that does decides alone: when it
    /// has no entry for a destination, that destination goes direct (a lower source is not
    /// asked), as browsers on that system would do.
    pub fn is_active(&self) -> bool {
        self.http.is_some() || self.https.is_some() || self.socks.is_some()
    }

    /// The proxy this source names for a destination with this URL scheme.
    pub fn endpoint_for(&self, target_scheme: &str) -> Option<&ProxyEndpoint> {
        let specific = match target_scheme {
            "http" | "ws" => self.http.as_ref(),
            _ => self.https.as_ref(),
        };
        specific.or(self.socks.as_ref())
    }

    /// The proxy this source names for https destinations, when it can open a `CONNECT`
    /// tunnel: what the relay connection needs. `None` when that proxy is SOCKS.
    pub fn tunnel_endpoint(&self) -> Option<&ProxyEndpoint> {
        self.endpoint_for("https").filter(|p| p.speaks_connect())
    }

    /// A stable hash of everything in the snapshot, to tell whether a re-read changed
    /// anything.
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.source.hash(&mut hasher);
        self.http.hash(&mut hasher);
        self.https.hash(&mut hasher);
        self.socks.hash(&mut hasher);
        self.pac.hash(&mut hasher);
        self.bypass.hash(&mut hasher);
        hasher.finish()
    }

    /// Read the proxy environment variables through `var` (`std::env::var` in production).
    ///
    /// `HTTPS_PROXY` / `https_proxy` for https destinations, `HTTP_PROXY` / `http_proxy`
    /// for http ones, `ALL_PROXY` / `all_proxy` for whatever those leave open, and
    /// `NO_PROXY` / `no_proxy` for exceptions. Lowercase wins where both are set, as in curl.
    /// `HTTP_PROXY` is ignored when `REQUEST_METHOD` is set (a CGI environment, where it is
    /// a request header). Values that cannot be parsed are ignored.
    pub fn from_env_with(var: impl Fn(&str) -> Option<String>) -> Self {
        let get = |lower: &str, upper: &str| {
            var(lower)
                .or_else(|| var(upper))
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let parse = |value: Option<String>| value.and_then(|v| ProxyEndpoint::parse(&v).ok());
        let cgi = var("REQUEST_METHOD").is_some();
        let http = if cgi {
            None
        } else {
            parse(get("http_proxy", "HTTP_PROXY"))
        };
        let https = parse(get("https_proxy", "HTTPS_PROXY"));
        let all = parse(get("all_proxy", "ALL_PROXY"));
        let bypass = get("no_proxy", "NO_PROXY")
            .map(|v| BypassList::parse_no_proxy(&v))
            .unwrap_or_default();

        let mut snapshot = Self {
            source: Some(ProxySource::Env),
            http,
            https,
            socks: None,
            pac: None,
            bypass,
        };
        if let Some(all) = all {
            match all.scheme {
                ProxyScheme::Http | ProxyScheme::Https => {
                    snapshot.http.get_or_insert_with(|| all.clone());
                    snapshot.https.get_or_insert(all);
                }
                _ => snapshot.socks = Some(all),
            }
        }
        if !snapshot.is_active() {
            snapshot.source = None;
        }
        snapshot
    }

    /// [`from_env_with`](Self::from_env_with) on this process's environment.
    pub fn from_process_env() -> Self {
        Self::from_env_with(|name| std::env::var(name).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> SystemProxySnapshot {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        SystemProxySnapshot::from_env_with(|name| map.get(name).cloned())
    }

    #[test]
    fn environment_variables_by_destination_scheme() {
        let s = env(&[
            ("HTTP_PROXY", "http://h:1"),
            ("https_proxy", "http://s:2"),
            ("HTTPS_PROXY", "http://ignored:9"),
            ("NO_PROXY", "example.com"),
        ]);
        assert_eq!(s.source, Some(ProxySource::Env));
        assert_eq!(s.endpoint_for("http").unwrap().host, "h");
        assert_eq!(s.endpoint_for("https").unwrap().host, "s");
        assert!(s.bypass.matches_host("www.example.com"));
    }

    #[test]
    fn all_proxy_fills_the_gaps() {
        let s = env(&[
            ("ALL_PROXY", "socks5h://127.0.0.1:7891"),
            ("HTTPS_PROXY", "127.0.0.1:7890"),
        ]);
        assert_eq!(s.endpoint_for("https").unwrap().port, 7890);
        assert_eq!(s.endpoint_for("http").unwrap().port, 7891);
        let s = env(&[("all_proxy", "http://127.0.0.1:7890")]);
        assert_eq!(s.endpoint_for("http").unwrap().port, 7890);
        assert_eq!(s.tunnel_endpoint().unwrap().port, 7890);
    }

    #[test]
    fn cgi_and_garbage_are_ignored() {
        let s = env(&[("HTTP_PROXY", "http://h:1"), ("REQUEST_METHOD", "GET")]);
        assert!(!s.is_active());
        assert_eq!(s.source, None);
        let s = env(&[("HTTPS_PROXY", "::garbage::")]);
        assert!(!s.is_active());
    }

    #[test]
    fn the_relay_tunnel_takes_only_connect_proxies() {
        let mut s = env(&[("ALL_PROXY", "socks5://127.0.0.1:1080")]);
        assert!(s.tunnel_endpoint().is_none());
        // A proxy for http destinations only is not one for the (https) relay.
        s.http = Some(ProxyEndpoint::parse("http://127.0.0.1:8080").unwrap());
        assert!(s.tunnel_endpoint().is_none());
        s.https = Some(ProxyEndpoint::parse("http://127.0.0.1:8443").unwrap());
        assert_eq!(s.tunnel_endpoint().unwrap().port, 8443);
    }

    #[test]
    fn fingerprints_follow_content() {
        let a = env(&[("HTTP_PROXY", "http://h:1")]);
        let b = env(&[("HTTP_PROXY", "http://h:1")]);
        let c = env(&[("HTTP_PROXY", "http://h:2")]);
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_ne!(a.fingerprint(), c.fingerprint());
    }
}
