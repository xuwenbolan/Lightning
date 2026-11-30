//! The formats each system stores its proxy settings in, parsed into snapshots. Pure
//! functions, compiled on every system so that all of them are tested everywhere.

use crate::bypass::BypassList;
use crate::endpoint::{ProxyEndpoint, ProxyScheme};
use crate::snapshot::{PacSource, ProxySource, SystemProxySnapshot};
use std::collections::HashMap;

/// The values of macOS's proxy dictionary (`SCDynamicStoreCopyProxies`) this crate reads,
/// taken out of Core Foundation types.
#[derive(Debug, Clone, Default)]
pub struct MacProxyValues {
    /// `HTTPEnable`, `HTTPPort`, `ExcludeSimpleHostnames`, ...
    pub numbers: HashMap<String, i64>,
    /// `HTTPProxy`, `ProxyAutoConfigURLString`, ...
    pub strings: HashMap<String, String>,
    /// `ExceptionsList`.
    pub exceptions: Vec<String>,
}

impl MacProxyValues {
    fn flag(&self, key: &str) -> bool {
        self.numbers.get(key).is_some_and(|v| *v != 0)
    }

    fn endpoint(&self, prefix: &str, scheme: ProxyScheme) -> Option<ProxyEndpoint> {
        if !self.flag(&format!("{prefix}Enable")) {
            return None;
        }
        let host = self.strings.get(&format!("{prefix}Proxy"))?.trim();
        if host.is_empty() {
            return None;
        }
        let port = self
            .numbers
            .get(&format!("{prefix}Port"))
            .and_then(|p| u16::try_from(*p).ok())
            .filter(|p| *p != 0)?;
        Some(ProxyEndpoint::new(scheme, host, port))
    }
}

/// macOS: the HTTP, HTTPS ("Secure Web Proxy") and SOCKS entries, the exceptions, and
/// whether an automatic configuration is on. All three entries are plain proxies: the
/// "secure" one is the proxy for https destinations, spoken to with `CONNECT`.
pub fn snapshot_from_mac(values: &MacProxyValues) -> SystemProxySnapshot {
    let pac = if values.flag("ProxyAutoConfigEnable") {
        values
            .strings
            .get("ProxyAutoConfigURLString")
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty())
            .map(PacSource::Url)
    } else {
        None
    }
    .or_else(|| {
        values
            .flag("ProxyAutoDiscoveryEnable")
            .then_some(PacSource::Wpad)
    });
    let mut snapshot = SystemProxySnapshot {
        source: Some(ProxySource::MacScDynamicStore),
        http: values.endpoint("HTTP", ProxyScheme::Http),
        https: values.endpoint("HTTPS", ProxyScheme::Http),
        // macOS speaks SOCKS5 to it and lets it resolve names.
        socks: values.endpoint("SOCKS", ProxyScheme::Socks5 { remote_dns: true }),
        pac,
        bypass: BypassList::from_mac_exceptions(
            &values.exceptions,
            values.flag("ExcludeSimpleHostnames"),
        ),
    };
    if !snapshot.is_active() && snapshot.pac.is_none() {
        snapshot.source = None;
    }
    snapshot
}

/// The values of `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings` this
/// crate reads.
#[derive(Debug, Clone, Default)]
pub struct WinInetValues {
    pub proxy_enable: bool,
    pub proxy_server: Option<String>,
    pub proxy_override: Option<String>,
    pub auto_config_url: Option<String>,
    /// From the flags in `Connections\DefaultConnectionSettings`.
    pub auto_detect: bool,
}

/// Windows (WinINET): `ProxyServer` as `host:port` (every scheme) or as
/// `http=h:p;https=h:p;socks=h:p`, `ProxyOverride` with `<local>`, and the PAC / WPAD
/// switches.
pub fn snapshot_from_wininet(values: &WinInetValues) -> SystemProxySnapshot {
    let mut snapshot = SystemProxySnapshot {
        source: Some(ProxySource::WinInet),
        ..SystemProxySnapshot::none()
    };
    if values.proxy_enable {
        if let Some(server) = values.proxy_server.as_deref() {
            apply_proxy_server(&mut snapshot, server);
        }
        if let Some(bypass) = values.proxy_override.as_deref() {
            snapshot.bypass = BypassList::parse_wininet(bypass);
        }
    }
    snapshot.pac = values
        .auto_config_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| PacSource::Url(url.to_owned()))
        .or_else(|| values.auto_detect.then_some(PacSource::Wpad));
    if !snapshot.is_active() && snapshot.pac.is_none() {
        snapshot.source = None;
    }
    snapshot
}

/// Fill `snapshot` from a WinINET / WinHTTP proxy list.
fn apply_proxy_server(snapshot: &mut SystemProxySnapshot, server: &str) {
    let server = server.trim();
    if server.is_empty() {
        return;
    }
    if !server.contains('=') {
        // One proxy for everything. WinHTTP also allows a space-separated list; the first
        // entry is the one in use.
        let first = server.split([';', ' ']).find(|s| !s.is_empty());
        if let Some(endpoint) = first.and_then(|s| ProxyEndpoint::parse(s).ok()) {
            snapshot.http = Some(endpoint.clone());
            snapshot.https = Some(endpoint);
        }
        return;
    }
    for entry in server
        .split([';', ' '])
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        let Some((protocol, address)) = entry.split_once('=') else {
            continue;
        };
        let address = address.trim();
        match protocol.trim().to_ascii_lowercase().as_str() {
            "http" => snapshot.http = ProxyEndpoint::parse(address).ok(),
            "https" => snapshot.https = ProxyEndpoint::parse(address).ok(),
            // WinINET speaks SOCKS4 to a `socks=` proxy.
            "socks" => {
                let bare = address.split_once("://").map_or(address, |(_, rest)| rest);
                snapshot.socks = ProxyEndpoint::parse(&format!("socks4a://{bare}")).ok();
            }
            _ => {}
        }
    }
}

/// Windows (WinHTTP): the machine-wide proxy, stored as the binary
/// `HKLM\...\Internet Settings\Connections\WinHttpSettings`: a header (size, counter,
/// flags), then the proxy list and the bypass list, each as a 32-bit length and that many
/// bytes. Flag `0x2` means a proxy is set. Anything malformed reads as no proxy.
pub fn snapshot_from_winhttp(blob: &[u8]) -> SystemProxySnapshot {
    let none = SystemProxySnapshot::none();
    let mut reader = Blob { data: blob, at: 0 };
    let (Some(_size), Some(_counter), Some(flags)) = (reader.u32(), reader.u32(), reader.u32())
    else {
        return none;
    };
    if flags & 0x2 == 0 {
        return none;
    }
    let Some(server) = reader.string() else {
        return none;
    };
    let bypass = reader.string().unwrap_or_default();
    let mut snapshot = SystemProxySnapshot {
        source: Some(ProxySource::WinHttp),
        ..SystemProxySnapshot::none()
    };
    apply_proxy_server(&mut snapshot, &server);
    snapshot.bypass = BypassList::parse_wininet(&bypass);
    if !snapshot.is_active() {
        return none;
    }
    snapshot
}

/// Whether the flags in `Connections\DefaultConnectionSettings` turn on WPAD (`0x8`).
pub fn wininet_auto_detect(blob: &[u8]) -> bool {
    let mut reader = Blob { data: blob, at: 0 };
    matches!((reader.u32(), reader.u32(), reader.u32()), (Some(_), Some(_), Some(flags)) if flags & 0x8 != 0)
}

struct Blob<'a> {
    data: &'a [u8],
    at: usize,
}

impl Blob<'_> {
    fn u32(&mut self) -> Option<u32> {
        let bytes = self.data.get(self.at..self.at.checked_add(4)?)?;
        self.at += 4;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    }

    fn string(&mut self) -> Option<String> {
        let len = usize::try_from(self.u32()?).ok()?;
        if len > 64 * 1024 {
            return None;
        }
        let bytes = self.data.get(self.at..self.at.checked_add(len)?)?;
        self.at += len;
        Some(
            String::from_utf8_lossy(bytes)
                .trim_end_matches('\0')
                .to_owned(),
        )
    }
}

/// Linux (GNOME): the output of `gsettings list-recursively org.gnome.system.proxy`, lines
/// like `org.gnome.system.proxy.http host 'proxy.example'`.
pub fn snapshot_from_gsettings(output: &str) -> SystemProxySnapshot {
    let mut values: HashMap<(String, String), String> = HashMap::new();
    for line in output.lines() {
        let mut parts = line.splitn(3, ' ');
        let (Some(schema), Some(key), Some(value)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Some(section) = schema.strip_prefix("org.gnome.system.proxy") else {
            continue;
        };
        values.insert(
            (section.trim_start_matches('.').to_owned(), key.to_owned()),
            value.trim().to_owned(),
        );
    }
    let get = |section: &str, key: &str| values.get(&(section.to_owned(), key.to_owned()));
    let text = |section: &str, key: &str| get(section, key).map(|v| unquote(v));
    let none = SystemProxySnapshot::none();
    let mut snapshot = SystemProxySnapshot {
        source: Some(ProxySource::Gnome),
        ..SystemProxySnapshot::none()
    };
    match text("", "mode").as_deref() {
        Some("manual") => {
            let endpoint = |section: &str, scheme: ProxyScheme| {
                let host = text(section, "host").filter(|h| !h.is_empty())?;
                let port: u16 = get(section, "port")?
                    .trim_start_matches("uint32 ")
                    .parse()
                    .ok()
                    .filter(|p| *p != 0)?;
                Some(ProxyEndpoint::new(scheme, host, port))
            };
            snapshot.http = endpoint("http", ProxyScheme::Http);
            snapshot.https = endpoint("https", ProxyScheme::Http);
            snapshot.socks = endpoint("socks", ProxyScheme::Socks5 { remote_dns: true });
            if let Some(hosts) = get("", "ignore-hosts") {
                snapshot.bypass = BypassList::from_entries(&gvariant_strings(hosts));
            }
        }
        Some("auto") => {
            snapshot.pac = Some(
                text("", "autoconfig-url")
                    .filter(|u| !u.is_empty())
                    .map_or(PacSource::Wpad, PacSource::Url),
            );
        }
        _ => return none,
    }
    if !snapshot.is_active() && snapshot.pac.is_none() {
        return none;
    }
    snapshot
}

/// `'text'` -> `text`.
fn unquote(value: &str) -> String {
    value.trim().trim_matches('\'').trim_matches('"').to_owned()
}

/// `['localhost', '127.0.0.0/8']` (or `@as []`) -> the strings.
fn gvariant_strings(value: &str) -> Vec<String> {
    value
        .trim()
        .trim_start_matches("@as")
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(unquote)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Linux (KDE): `~/.config/kioslaverc`, section `[Proxy Settings]`. `ProxyType` 1 is a
/// manual proxy, 2 a PAC script, 3 WPAD, 4 "use the environment" (left to the environment
/// snapshot). Proxies are written `http://host port` or `http://host:port`.
pub fn snapshot_from_kioslaverc(content: &str) -> SystemProxySnapshot {
    let mut in_section = false;
    let mut values: HashMap<String, String> = HashMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line == "[Proxy Settings]";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            // `httpProxy[$e]=...` marks a value with shell expansion.
            let key = key.trim().split('[').next().unwrap_or_default().to_owned();
            values.insert(key, value.trim().to_owned());
        }
    }
    let none = SystemProxySnapshot::none();
    let mut snapshot = SystemProxySnapshot {
        source: Some(ProxySource::Kde),
        ..SystemProxySnapshot::none()
    };
    let endpoint = |key: &str, scheme: ProxyScheme| -> Option<ProxyEndpoint> {
        let raw = values.get(key)?.trim();
        if raw.is_empty() {
            return None;
        }
        let normalized = match raw.rsplit_once(' ') {
            Some((host, port)) if port.parse::<u16>().is_ok() => format!("{}:{port}", host.trim()),
            _ => raw.to_owned(),
        };
        // KDE writes `socks://` for its SOCKS entry; which entry it is says how to speak.
        let bare = normalized
            .split_once("://")
            .map_or(normalized.as_str(), |(_, rest)| rest);
        let mut parsed = ProxyEndpoint::parse(bare).ok()?;
        parsed.scheme = scheme;
        Some(parsed)
    };
    match values.get("ProxyType").map(String::as_str) {
        Some("1") => {
            snapshot.http = endpoint("httpProxy", ProxyScheme::Http);
            snapshot.https = endpoint("httpsProxy", ProxyScheme::Http);
            snapshot.socks = endpoint("socksProxy", ProxyScheme::Socks5 { remote_dns: true });
            if let Some(no_proxy) = values.get("NoProxyFor") {
                snapshot.bypass = BypassList::parse_no_proxy(no_proxy);
            }
        }
        Some("2") => {
            snapshot.pac = values
                .get("Proxy Config Script")
                .filter(|u| !u.is_empty())
                .map(|u| PacSource::Url(u.clone()));
        }
        Some("3") => snapshot.pac = Some(PacSource::Wpad),
        _ => return none,
    }
    if !snapshot.is_active() && snapshot.pac.is_none() {
        return none;
    }
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac(
        numbers: &[(&str, i64)],
        strings: &[(&str, &str)],
        exceptions: &[&str],
    ) -> MacProxyValues {
        MacProxyValues {
            numbers: numbers.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            strings: strings
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            exceptions: exceptions.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn macos_clash_style_system_proxy() {
        let values = mac(
            &[
                ("HTTPEnable", 1),
                ("HTTPPort", 7890),
                ("HTTPSEnable", 1),
                ("HTTPSPort", 7890),
                ("SOCKSEnable", 1),
                ("SOCKSPort", 7891),
                ("ExcludeSimpleHostnames", 1),
            ],
            &[
                ("HTTPProxy", "127.0.0.1"),
                ("HTTPSProxy", "127.0.0.1"),
                ("SOCKSProxy", "127.0.0.1"),
            ],
            &["*.local", "169.254/16", "localhost"],
        );
        let s = snapshot_from_mac(&values);
        assert_eq!(s.source, Some(ProxySource::MacScDynamicStore));
        assert_eq!(s.endpoint_for("https").unwrap().display(), "127.0.0.1:7890");
        assert_eq!(s.endpoint_for("https").unwrap().scheme, ProxyScheme::Http);
        assert_eq!(
            s.socks.as_ref().unwrap().scheme,
            ProxyScheme::Socks5 { remote_dns: true }
        );
        assert_eq!(s.tunnel_endpoint().unwrap().port, 7890);
        assert!(s.bypass.matches_host("printer.local"));
        assert!(s.bypass.matches_host("169.254.1.1"));
        assert!(s.bypass.matches_host("nas"));
        assert!(!s.bypass.matches_host("example.com"));
    }

    #[test]
    fn macos_disabled_entries_pac_and_wpad() {
        let off = mac(
            &[("HTTPEnable", 0), ("HTTPPort", 8080)],
            &[("HTTPProxy", "p")],
            &[],
        );
        let s = snapshot_from_mac(&off);
        assert!(!s.is_active());
        assert_eq!(s.source, None);
        let pac = mac(
            &[("ProxyAutoConfigEnable", 1)],
            &[("ProxyAutoConfigURLString", "http://127.0.0.1:7890/pac")],
            &[],
        );
        let s = snapshot_from_mac(&pac);
        assert_eq!(
            s.pac,
            Some(PacSource::Url("http://127.0.0.1:7890/pac".into()))
        );
        assert_eq!(s.source, Some(ProxySource::MacScDynamicStore));
        let wpad = mac(&[("ProxyAutoDiscoveryEnable", 1)], &[], &[]);
        assert_eq!(snapshot_from_mac(&wpad).pac, Some(PacSource::Wpad));
        // An entry without a port is not a proxy.
        let no_port = mac(&[("HTTPSEnable", 1)], &[("HTTPSProxy", "p")], &[]);
        assert!(!snapshot_from_mac(&no_port).is_active());
    }

    #[test]
    fn wininet_single_proxy_for_everything() {
        let s = snapshot_from_wininet(&WinInetValues {
            proxy_enable: true,
            proxy_server: Some("127.0.0.1:7897".into()),
            proxy_override: Some("localhost;127.*;10.*;192.168.*;<local>".into()),
            ..Default::default()
        });
        assert_eq!(s.source, Some(ProxySource::WinInet));
        assert_eq!(s.endpoint_for("http").unwrap().port, 7897);
        assert_eq!(s.endpoint_for("https").unwrap().port, 7897);
        assert!(s.socks.is_none());
        assert!(s.bypass.matches_host("192.168.3.3"));
        assert!(s.bypass.matches_host("fileserver"));
        assert!(!s.bypass.matches_host("example.com"));
    }

    #[test]
    fn wininet_per_protocol_form() {
        let s = snapshot_from_wininet(&WinInetValues {
            proxy_enable: true,
            proxy_server: Some(
                "http=web.corp:80;https=secure.corp:8443;ftp=f:21;socks=s.corp:1080".into(),
            ),
            ..Default::default()
        });
        assert_eq!(s.endpoint_for("http").unwrap().display(), "web.corp:80");
        assert_eq!(
            s.endpoint_for("https").unwrap().display(),
            "secure.corp:8443"
        );
        assert_eq!(s.socks.as_ref().unwrap().scheme, ProxyScheme::Socks4);
        // Only SOCKS: https destinations fall back to it, the relay cannot use it.
        let socks_only = snapshot_from_wininet(&WinInetValues {
            proxy_enable: true,
            proxy_server: Some("socks=127.0.0.1:1080".into()),
            ..Default::default()
        });
        assert_eq!(
            socks_only.endpoint_for("https").unwrap().scheme,
            ProxyScheme::Socks4
        );
        assert!(socks_only.tunnel_endpoint().is_none());
        // A proxy that is switched off is not used, but a PAC address still counts.
        let off = snapshot_from_wininet(&WinInetValues {
            proxy_enable: false,
            proxy_server: Some("127.0.0.1:7897".into()),
            auto_config_url: Some("http://wpad/wpad.dat".into()),
            ..Default::default()
        });
        assert!(!off.is_active());
        assert_eq!(off.pac, Some(PacSource::Url("http://wpad/wpad.dat".into())));
        let nothing = snapshot_from_wininet(&WinInetValues::default());
        assert_eq!(nothing.source, None);
    }

    fn winhttp_blob(flags: u32, server: &str, bypass: &str) -> Vec<u8> {
        let mut blob = Vec::new();
        blob.extend(0x28u32.to_le_bytes());
        blob.extend(0u32.to_le_bytes());
        blob.extend(flags.to_le_bytes());
        blob.extend((server.len() as u32).to_le_bytes());
        blob.extend(server.as_bytes());
        blob.extend((bypass.len() as u32).to_le_bytes());
        blob.extend(bypass.as_bytes());
        blob
    }

    #[test]
    fn winhttp_machine_proxy() {
        let s = snapshot_from_winhttp(&winhttp_blob(3, "proxy.corp:3128", "<local>;*.corp"));
        assert_eq!(s.source, Some(ProxySource::WinHttp));
        assert_eq!(
            s.endpoint_for("https").unwrap().display(),
            "proxy.corp:3128"
        );
        assert!(s.bypass.matches_host("intranet"));
        assert!(s.bypass.matches_host("a.corp"));
        // "Direct access" and damaged values are no proxy.
        assert!(!snapshot_from_winhttp(&winhttp_blob(1, "", "")).is_active());
        assert!(!snapshot_from_winhttp(&[1, 2, 3]).is_active());
        let mut truncated = winhttp_blob(3, "proxy.corp:3128", "");
        truncated.truncate(18);
        assert!(!snapshot_from_winhttp(&truncated).is_active());
        assert!(wininet_auto_detect(&winhttp_blob(0x9, "", "")));
        assert!(!wininet_auto_detect(&winhttp_blob(0x1, "", "")));
    }

    #[test]
    fn gnome_manual_and_auto() {
        let manual = "org.gnome.system.proxy autoconfig-url ''\n\
            org.gnome.system.proxy ignore-hosts ['localhost', '127.0.0.0/8', '::1', '*.corp']\n\
            org.gnome.system.proxy mode 'manual'\n\
            org.gnome.system.proxy.http host '127.0.0.1'\n\
            org.gnome.system.proxy.http port 7890\n\
            org.gnome.system.proxy.https host '127.0.0.1'\n\
            org.gnome.system.proxy.https port 7890\n\
            org.gnome.system.proxy.socks host ''\n\
            org.gnome.system.proxy.socks port 0\n";
        let s = snapshot_from_gsettings(manual);
        assert_eq!(s.source, Some(ProxySource::Gnome));
        assert_eq!(s.endpoint_for("https").unwrap().display(), "127.0.0.1:7890");
        assert!(s.socks.is_none());
        assert!(s.bypass.matches_host("a.corp"));
        let auto = "org.gnome.system.proxy mode 'auto'\norg.gnome.system.proxy autoconfig-url 'http://h/p.pac'\n";
        assert_eq!(
            snapshot_from_gsettings(auto).pac,
            Some(PacSource::Url("http://h/p.pac".into()))
        );
        assert_eq!(
            snapshot_from_gsettings("org.gnome.system.proxy mode 'none'\n").source,
            None
        );
        assert_eq!(snapshot_from_gsettings("").source, None);
    }

    #[test]
    fn kde_kioslaverc() {
        let manual = "[Proxy Settings]\nProxyType=1\nhttpProxy=http://127.0.0.1 7890\n\
            httpsProxy=http://127.0.0.1:7890\nsocksProxy=socks://127.0.0.1 7891\nNoProxyFor=.corp,10.0.0.0/8\n\
            [Other]\nProxyType=3\n";
        let s = snapshot_from_kioslaverc(manual);
        assert_eq!(s.source, Some(ProxySource::Kde));
        assert_eq!(s.endpoint_for("http").unwrap().display(), "127.0.0.1:7890");
        assert_eq!(s.endpoint_for("https").unwrap().display(), "127.0.0.1:7890");
        assert!(s.bypass.matches_host("x.corp"));
        assert!(s.bypass.matches_host("10.1.1.1"));
        assert_eq!(
            snapshot_from_kioslaverc("[Proxy Settings]\nProxyType=3\n").pac,
            Some(PacSource::Wpad)
        );
        assert_eq!(
            snapshot_from_kioslaverc("[Proxy Settings]\nProxyType=0\n").source,
            None
        );
    }
}
