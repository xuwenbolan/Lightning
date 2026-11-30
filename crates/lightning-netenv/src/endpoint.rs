//! One proxy server: how it is reached and how its address is written.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;
use url::{Host, Url};

/// How a proxy is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyScheme {
    /// Plain HTTP to the proxy; `CONNECT` for https targets, so TLS still runs end to end.
    Http,
    /// TLS to the proxy itself, then as [`Http`](Self::Http).
    Https,
    /// SOCKS5. `remote_dns`: the proxy resolves names (`socks5h://`), which is what a proxy
    /// app needs to apply its rules by name and what keeps lookups away from a poisoned DNS.
    Socks5 { remote_dns: bool },
    /// SOCKS4a: what a WinINET `socks=` entry means. Names are resolved by the proxy.
    Socks4,
}

impl ProxyScheme {
    fn url_scheme(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks5 { remote_dns: true } => "socks5h",
            Self::Socks5 { remote_dns: false } => "socks5",
            Self::Socks4 => "socks4a",
        }
    }

    fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
            Self::Socks5 { .. } | Self::Socks4 => 1080,
        }
    }

    /// What the UI calls it: `http`, `https` or `socks5` (SOCKS4 is shown as SOCKS too).
    pub fn kind(self) -> ProxyKind {
        match self {
            Self::Http => ProxyKind::Http,
            Self::Https => ProxyKind::Https,
            Self::Socks5 { .. } | Self::Socks4 => ProxyKind::Socks5,
        }
    }
}

/// The kind of a proxy as Settings shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    Http,
    Https,
    Socks5,
}

/// A proxy address that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProxyUrlError {
    #[error("the proxy address is empty")]
    Empty,
    #[error("the proxy address must start with http://, https://, socks5:// or socks5h://")]
    Scheme,
    #[error("the proxy address has no host")]
    NoHost,
    #[error("the proxy address is not valid")]
    Invalid,
    /// Settings may not hold a proxy password (it belongs in the system keychain).
    #[error("the proxy address may not contain a password")]
    Password,
}

/// One proxy server. Its `Debug` and [`display`](Self::display) never show credentials.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ProxyEndpoint {
    pub scheme: ProxyScheme,
    /// A name or an IP address, without brackets.
    pub host: String,
    pub port: u16,
    /// Credentials for the proxy, percent-decoded. Only ever from the address the user or
    /// the environment gave; never sent to any other proxy.
    pub username: Option<String>,
    pub password: Option<String>,
}

impl fmt::Debug for ProxyEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyEndpoint")
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("credentials", &self.username.is_some())
            .finish()
    }
}

impl ProxyEndpoint {
    pub fn new(scheme: ProxyScheme, host: impl Into<String>, port: u16) -> Self {
        Self {
            scheme,
            host: host.into(),
            port,
            username: None,
            password: None,
        }
    }

    /// Parse a proxy address as Lightning's settings and the environment write it:
    /// `http://`, `https://`, `socks5://`, `socks5h://`, `socks4://` or `socks4a://`, with an
    /// optional port and `user:password@`. A bare `host:port` (as in `HTTP_PROXY=...` and in
    /// the old `proxy_url` settings) means `http://host:port`.
    pub fn parse(raw: &str) -> Result<Self, ProxyUrlError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(ProxyUrlError::Empty);
        }
        let with_scheme = if raw.contains("://") {
            raw.to_owned()
        } else {
            format!("http://{raw}")
        };
        let url = Url::parse(&with_scheme).map_err(|_| ProxyUrlError::Invalid)?;
        let scheme = match url.scheme() {
            "http" => ProxyScheme::Http,
            "https" => ProxyScheme::Https,
            "socks5" => ProxyScheme::Socks5 { remote_dns: false },
            "socks5h" => ProxyScheme::Socks5 { remote_dns: true },
            "socks4" | "socks4a" => ProxyScheme::Socks4,
            _ => return Err(ProxyUrlError::Scheme),
        };
        let host = match url.host() {
            Some(Host::Domain(name)) if !name.is_empty() => name.to_owned(),
            Some(Host::Ipv4(ip)) => ip.to_string(),
            Some(Host::Ipv6(ip)) => ip.to_string(),
            _ => return Err(ProxyUrlError::NoHost),
        };
        // A proxy is a host and a port: anything after it is a typo, not something to drop.
        if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
            return Err(ProxyUrlError::Invalid);
        }
        let username = (!url.username().is_empty()).then(|| percent_decode(url.username()));
        let password = url.password().map(percent_decode);
        Ok(Self {
            scheme,
            port: url.port().unwrap_or(scheme.default_port()),
            host,
            username,
            password,
        })
    }

    /// [`parse`](Self::parse) for a value from Settings, which must not hold a password.
    pub fn parse_setting(raw: &str) -> Result<Self, ProxyUrlError> {
        let endpoint = Self::parse(raw)?;
        if endpoint.password.is_some() {
            return Err(ProxyUrlError::Password);
        }
        Ok(endpoint)
    }

    /// The address with credentials, for the HTTP client and the relay tunnel.
    pub fn to_url(&self) -> Url {
        let host = match self.host.parse::<IpAddr>() {
            Ok(IpAddr::V6(ip)) => format!("[{ip}]"),
            // As an address: a client that resolves names only to public addresses (link
            // downloads) must still reach a proxy on this machine.
            _ if self.host.eq_ignore_ascii_case("localhost") => "127.0.0.1".to_owned(),
            _ => self.host.clone(),
        };
        let mut url = Url::parse(&format!(
            "{}://{}:{}",
            self.scheme.url_scheme(),
            host,
            self.port
        ))
        .unwrap_or_else(|_| Url::parse("http://invalid.invalid:1").expect("a valid URL"));
        if let Some(user) = &self.username {
            let _ = url.set_username(user);
            let _ = url.set_password(self.password.as_deref());
        }
        url
    }

    /// `host:port`, for the UI and logs. Never the credentials.
    pub fn display(&self) -> String {
        match self.host.parse::<IpAddr>() {
            Ok(IpAddr::V6(ip)) => format!("[{ip}]:{}", self.port),
            _ => format!("{}:{}", self.host, self.port),
        }
    }

    /// The proxy runs on this machine: what travels to it never leaves the computer.
    pub fn is_loopback(&self) -> bool {
        let host = self.host.trim_end_matches('.').to_ascii_lowercase();
        match host.parse::<IpAddr>() {
            Ok(ip) => crate::bypass::unmapped(ip).is_loopback(),
            Err(_) => host == "localhost" || host.ends_with(".localhost"),
        }
    }

    /// Whether the proxy can open an HTTP `CONNECT` tunnel: what iroh's relay connection
    /// (and the relay tunnel) need. SOCKS cannot carry it.
    pub fn speaks_connect(&self) -> bool {
        matches!(self.scheme, ProxyScheme::Http | ProxyScheme::Https)
    }

    /// The credentials go to the proxy unencrypted: a password over plain HTTP to a proxy
    /// on another machine. Settings warn about it.
    pub fn sends_password_in_clear(&self) -> bool {
        self.password.is_some() && self.scheme == ProxyScheme::Http && !self.is_loopback()
    }

    /// The same proxy without credentials: for the status shown in the UI.
    pub fn without_credentials(&self) -> Self {
        Self {
            username: None,
            password: None,
            ..self.clone()
        }
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_forms_people_write_are_understood() {
        let p = ProxyEndpoint::parse("http://127.0.0.1:7890").unwrap();
        assert_eq!(
            (p.scheme, p.host.as_str(), p.port),
            (ProxyScheme::Http, "127.0.0.1", 7890)
        );
        let p = ProxyEndpoint::parse("127.0.0.1:7890").unwrap();
        assert_eq!((p.scheme, p.port), (ProxyScheme::Http, 7890));
        let p = ProxyEndpoint::parse("socks5h://proxy.lan").unwrap();
        assert_eq!(p.scheme, ProxyScheme::Socks5 { remote_dns: true });
        assert_eq!(p.port, 1080);
        let p = ProxyEndpoint::parse("https://proxy.example.com").unwrap();
        assert_eq!(p.port, 443);
        let p = ProxyEndpoint::parse("http://[::1]:8080/").unwrap();
        assert_eq!(p.host, "::1");
        assert_eq!(p.display(), "[::1]:8080");
        assert!(p.is_loopback());
        assert_eq!(p.to_url().as_str(), "http://[::1]:8080/");
    }

    #[test]
    fn unusable_addresses_are_refused() {
        for bad in [
            "",
            "  ",
            "ftp://x:1",
            "http://",
            "http://h:1/path",
            "http://h:1?q",
            "::nope::",
        ] {
            assert!(ProxyEndpoint::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn credentials_are_decoded_kept_out_of_display_and_refused_in_settings() {
        let p = ProxyEndpoint::parse("http://us%40er:p%3Ass@10.0.0.2:3128").unwrap();
        assert_eq!(p.username.as_deref(), Some("us@er"));
        assert_eq!(p.password.as_deref(), Some("p:ss"));
        assert_eq!(p.display(), "10.0.0.2:3128");
        assert!(!format!("{p:?}").contains("p:ss"));
        assert!(p.sends_password_in_clear());
        let url = p.to_url();
        assert_eq!(url.username(), "us%40er");
        assert_eq!(url.password(), Some("p%3Ass"));
        assert_eq!(
            ProxyEndpoint::parse_setting("http://u:p@h:1"),
            Err(ProxyUrlError::Password)
        );
        assert!(ProxyEndpoint::parse_setting("http://u@h:1").is_ok());
        // To this machine, or over TLS, a password is not exposed.
        assert!(!ProxyEndpoint::parse("http://u:p@127.0.0.1:1")
            .unwrap()
            .sends_password_in_clear());
        assert!(!ProxyEndpoint::parse("https://u:p@h:1")
            .unwrap()
            .sends_password_in_clear());
    }

    #[test]
    fn only_http_proxies_open_tunnels() {
        assert!(ProxyEndpoint::parse("http://h:1").unwrap().speaks_connect());
        assert!(ProxyEndpoint::parse("https://h:1")
            .unwrap()
            .speaks_connect());
        assert!(!ProxyEndpoint::parse("socks5h://h:1")
            .unwrap()
            .speaks_connect());
    }
}
