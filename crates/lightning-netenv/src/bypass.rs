//! Which destinations go direct: the rules that hold whatever any setting says, and the
//! exception lists of the system settings and of `NO_PROXY`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use url::{Host, Url};

/// 198.18.0.0/15: the "fake IP" range proxy apps in TUN mode answer DNS queries with. Never a
/// real peer, never sent to a proxy explicitly.
pub fn is_fake_ip(ip: IpAddr) -> bool {
    match unmapped(ip) {
        IpAddr::V4(ip) => ip.octets()[0] == 198 && ip.octets()[1] & 0xfe == 18,
        IpAddr::V6(_) => false,
    }
}

/// An IPv4 address written as IPv6 (`::ffff:127.0.0.1`) is that IPv4 address.
pub(crate) fn unmapped(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// Addresses that are this machine, the local network or otherwise never behind a proxy:
/// loopback, private, link-local, carrier-grade NAT (also Tailscale), unique-local IPv6,
/// multicast, unspecified, and the fake-IP range.
pub fn is_local_ip(ip: IpAddr) -> bool {
    match unmapped(ip) {
        IpAddr::V4(ip) => is_local_v4(ip),
        IpAddr::V6(ip) => is_local_v6(ip),
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || (a == 100 && b & 0xc0 == 64)
        || is_fake_ip(IpAddr::V4(ip))
}

fn is_local_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // fc00::/7 unique local, fe80::/10 link-local.
        || first & 0xfe00 == 0xfc00
        || first & 0xffc0 == 0xfe80
}

/// Name suffixes that only resolve on the local network.
const LOCAL_SUFFIXES: [&str; 6] = [
    ".local",
    ".localhost",
    ".lan",
    ".home.arpa",
    ".internal",
    ".localdomain",
];

/// Destinations that never go through a proxy, whatever the settings say: this machine, the
/// local network (by address, by `.local`-style name, or a name without a dot), the LAN
/// bridge, and the fake-IP range. A proxy cannot reach them, and what goes to them (bridge
/// tokens, pairing secrets, a NAS password) must not leave the local network.
pub fn is_never_proxied(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => is_local_ip(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => is_local_ip(IpAddr::V6(ip)),
        Some(Host::Domain(name)) => is_local_name(name),
        None => true,
    }
}

/// [`is_never_proxied`] for a bare host name or address (as in `CONNECT host:port`).
pub fn is_never_proxied_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match host.parse::<IpAddr>() {
        Ok(ip) => is_local_ip(ip),
        Err(_) => is_local_name(host),
    }
}

fn is_local_name(name: &str) -> bool {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    // Some URL forms leave an address as a name (non-special schemes).
    if let Ok(ip) = name.parse::<IpAddr>() {
        return is_local_ip(ip);
    }
    name.is_empty()
        || name == "localhost"
        || !name.contains('.')
        || LOCAL_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

/// One exception: a destination that goes direct.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BypassRule {
    /// `*` alone: everything goes direct.
    All,
    /// A name and everything under it (`example.com`, `.example.com`).
    Domain(String),
    /// Exactly this name.
    Exact(String),
    /// A pattern with `*` wildcards, matched against the host (`*.corp`, `10.*`).
    Wildcard(String),
    /// An address range (`10.0.0.0/8`, `fd00::/8`, macOS's short `169.254/16`).
    Cidr { net: IpAddr, prefix: u8 },
    /// Names without a dot: WinINET's `<local>`, macOS's `ExcludeSimpleHostnames`.
    SimpleHostnames,
}

impl BypassRule {
    fn matches(&self, host: &str, ip: Option<IpAddr>) -> bool {
        match self {
            Self::All => true,
            Self::Domain(domain) => {
                host == domain
                    || (host.len() > domain.len()
                        && host.ends_with(domain.as_str())
                        && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
            }
            Self::Exact(name) => host == name,
            Self::Wildcard(pattern) => wildcard_match(pattern.as_bytes(), host.as_bytes()),
            Self::Cidr { net, prefix } => ip.is_some_and(|ip| in_cidr(ip, *net, *prefix)),
            Self::SimpleHostnames => ip.is_none() && !host.contains('.'),
        }
    }
}

/// A list of exceptions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct BypassList(pub Vec<BypassRule>);

impl BypassList {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `host` (a name, or an address with or without brackets) goes direct.
    pub fn matches_host(&self, host: &str) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let ip = host.parse::<IpAddr>().ok().map(unmapped);
        self.0.iter().any(|rule| rule.matches(&host, ip))
    }

    pub fn matches(&self, url: &Url) -> bool {
        url.host_str().is_some_and(|host| self.matches_host(host))
    }

    pub fn extend(&mut self, other: &BypassList) {
        for rule in &other.0 {
            if !self.0.contains(rule) {
                self.0.push(rule.clone());
            }
        }
    }

    /// `NO_PROXY` syntax (also `network.proxy.no_proxy`): entries separated by commas or
    /// spaces; `*` for everything; an address or CIDR range; anything else a domain with
    /// its subdomains (a leading `.` or `*.` changes nothing). Entries with a port lose it.
    pub fn parse_no_proxy(raw: &str) -> Self {
        let mut rules = Vec::new();
        for entry in raw.split([',', ' ', '\t', '\n']).map(str::trim) {
            if let Some(rule) = no_proxy_rule(entry) {
                if !rules.contains(&rule) {
                    rules.push(rule);
                }
            }
        }
        Self(rules)
    }

    /// One entry each, as stored in `network.proxy.no_proxy`.
    pub fn from_entries<S: AsRef<str>>(entries: &[S]) -> Self {
        let joined: Vec<&str> = entries.iter().map(AsRef::as_ref).collect();
        Self::parse_no_proxy(&joined.join(","))
    }

    /// WinINET's `ProxyOverride`: entries separated by `;`, `*` wildcards, `<local>` for
    /// names without a dot. Entries without a wildcard match that host exactly.
    pub fn parse_wininet(raw: &str) -> Self {
        let mut rules = Vec::new();
        for entry in raw.split(';').map(str::trim).filter(|e| !e.is_empty()) {
            let lower = entry.to_ascii_lowercase();
            let rule = if lower == "<local>" {
                BypassRule::SimpleHostnames
            } else if lower == "*" {
                BypassRule::All
            } else {
                // `http://host` and `host:port` forms are written too; only the host counts.
                let host = strip_scheme_and_port(&lower);
                if host.is_empty() {
                    continue;
                }
                if let Some(rule) = cidr_rule(&lower) {
                    rule
                } else if host.contains('*') {
                    BypassRule::Wildcard(host.to_owned())
                } else {
                    BypassRule::Exact(host.to_owned())
                }
            };
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
        Self(rules)
    }

    /// macOS's `ExceptionsList` and `ExcludeSimpleHostnames`: `*.local`, `169.254/16`,
    /// `example.com` (with its subdomains), `10.0.0.1`.
    pub fn from_mac_exceptions<S: AsRef<str>>(entries: &[S], exclude_simple: bool) -> Self {
        let mut rules = Vec::new();
        if exclude_simple {
            rules.push(BypassRule::SimpleHostnames);
        }
        for entry in entries {
            let lower = entry.as_ref().trim().to_ascii_lowercase();
            let host = strip_scheme_and_port(&lower);
            if host.is_empty() {
                continue;
            }
            let rule = if host == "*" {
                BypassRule::All
            } else if let Some(rule) = cidr_rule(&lower) {
                rule
            } else if let Some(domain) = host.strip_prefix("*.") {
                BypassRule::Domain(domain.to_owned())
            } else if host.contains('*') {
                BypassRule::Wildcard(host.to_owned())
            } else {
                BypassRule::Domain(host.trim_start_matches('.').to_owned())
            };
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
        Self(rules)
    }
}

fn no_proxy_rule(entry: &str) -> Option<BypassRule> {
    let entry = entry.trim().to_ascii_lowercase();
    if entry.is_empty() {
        return None;
    }
    if entry == "*" {
        return Some(BypassRule::All);
    }
    if entry == "<local>" {
        return Some(BypassRule::SimpleHostnames);
    }
    if let Some(rule) = cidr_rule(&entry) {
        return Some(rule);
    }
    let host = strip_scheme_and_port(&entry);
    if host.is_empty() {
        return None;
    }
    if let Some(rule) = cidr_rule(host) {
        return Some(rule);
    }
    let domain = host.trim_start_matches("*.").trim_start_matches('.');
    if domain.contains('*') {
        return Some(BypassRule::Wildcard(domain.to_owned()));
    }
    (!domain.is_empty()).then(|| BypassRule::Domain(domain.to_owned()))
}

/// `http://host:port/x` -> `host`; `[::1]:80` -> `::1`; `host:80` -> `host`.
fn strip_scheme_and_port(entry: &str) -> &str {
    let entry = entry.split_once("://").map_or(entry, |(_, rest)| rest);
    let entry = entry.split('/').next().unwrap_or(entry);
    if let Some(rest) = entry.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    // One colon: a port. More: an IPv6 address without brackets.
    match entry.matches(':').count() {
        1 => entry.split(':').next().unwrap_or(entry),
        _ => entry,
    }
}

/// An address (`10.0.0.1`), a range (`10.0.0.0/8`), or macOS's short form (`169.254/16`).
fn cidr_rule(entry: &str) -> Option<BypassRule> {
    let (addr, prefix) = match entry.split_once('/') {
        Some((addr, prefix)) => (addr, Some(prefix.parse::<u8>().ok()?)),
        None => (entry, None),
    };
    let net = match addr.parse::<IpAddr>() {
        Ok(ip) => unmapped(ip),
        Err(_) => {
            // `169.254` with a prefix: the missing octets are zero.
            prefix?;
            let parts: Vec<&str> = addr.split('.').collect();
            if parts.is_empty() || parts.len() > 4 {
                return None;
            }
            let mut octets = [0u8; 4];
            for (i, part) in parts.iter().enumerate() {
                octets[i] = part.parse().ok()?;
            }
            IpAddr::V4(Ipv4Addr::from(octets))
        }
    };
    let max = if net.is_ipv4() { 32 } else { 128 };
    let prefix = prefix.unwrap_or(max);
    (prefix <= max).then_some(BypassRule::Cidr { net, prefix })
}

fn in_cidr(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(ip), IpAddr::V4(net)) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
            u32::from(ip) & mask == u32::from(net) & mask
        }
        (IpAddr::V6(ip), IpAddr::V6(net)) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0);
            u128::from(ip) & mask == u128::from(net) & mask
        }
        _ => false,
    }
}

/// `*` matches any run of characters, everything else itself.
fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn the_local_network_and_this_machine_are_never_proxied() {
        for local in [
            "http://127.0.0.1:53318/",
            "https://[::1]/",
            "http://192.168.1.20/",
            "http://10.1.2.3/",
            "http://172.16.0.9/",
            "http://169.254.3.4/",
            "http://100.101.102.103/",
            "http://198.18.0.7/",
            "http://198.19.255.1/",
            "http://[fd12::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:192.168.0.1]/",
            "http://nas.local/",
            "http://nas/",
            "http://localhost:1/",
            "http://a.localhost/",
            "http://router.lan/",
            "http://x.home.arpa/",
            "http://svc.internal/",
            "socks5h://127.0.0.1:1080",
        ] {
            assert!(is_never_proxied(&url(local)), "{local}");
        }
        for public in [
            "https://example.com/",
            "https://8.8.8.8/",
            "https://198.20.0.1/",
            "https://198.17.255.255/",
            "https://[2001:db8::1]/",
            "https://use1-1.relay.n0.iroh.link/",
        ] {
            assert!(!is_never_proxied(&url(public)), "{public}");
        }
        assert!(is_never_proxied_host("[::1]"));
        assert!(is_never_proxied_host("192.168.0.2"));
        assert!(!is_never_proxied_host("relay.example.com"));
    }

    #[test]
    fn fake_ip_is_exactly_198_18_slash_15() {
        assert!(is_fake_ip("198.18.0.1".parse().unwrap()));
        assert!(is_fake_ip("198.19.255.254".parse().unwrap()));
        assert!(is_fake_ip("::ffff:198.18.1.1".parse().unwrap()));
        assert!(!is_fake_ip("198.20.0.1".parse().unwrap()));
        assert!(!is_fake_ip("198.17.0.1".parse().unwrap()));
    }

    #[test]
    fn no_proxy_entries() {
        let list = BypassList::parse_no_proxy(
            "example.com, .corp.net ,10.0.0.0/8 fd00::/8,*.wild.org,host:8080",
        );
        for direct in [
            "example.com",
            "www.example.com",
            "a.corp.net",
            "corp.net",
            "10.9.9.9",
            "[fd00::5]",
            "x.wild.org",
            "host",
        ] {
            assert!(list.matches_host(direct), "{direct}");
        }
        for proxied in ["notexample.com", "example.org", "11.0.0.1", "wild.org.evil"] {
            assert!(!list.matches_host(proxied), "{proxied}");
        }
        assert!(BypassList::parse_no_proxy("*").matches_host("anything.example"));
        assert!(BypassList::parse_no_proxy("").is_empty());
    }

    #[test]
    fn wininet_override_with_local_and_wildcards() {
        let list = BypassList::parse_wininet(
            "*.corp;10.*;192.168.*;intranet;<local>;http://web.example:80;",
        );
        for direct in [
            "a.corp",
            "b.c.corp",
            "10.20.30.40",
            "192.168.1.1",
            "intranet",
            "printer",
            "web.example",
        ] {
            assert!(list.matches_host(direct), "{direct}");
        }
        for proxied in [
            "corp.example.com",
            "11.0.0.1",
            "intranet.example.com",
            "example.com",
        ] {
            assert!(!list.matches_host(proxied), "{proxied}");
        }
    }

    #[test]
    fn mac_exceptions_with_short_ranges() {
        let list = BypassList::from_mac_exceptions(
            &["*.local", "169.254/16", "example.com", "10.0.0.1"],
            true,
        );
        for direct in [
            "printer.local",
            "169.254.10.10",
            "example.com",
            "www.example.com",
            "10.0.0.1",
            "nas",
        ] {
            assert!(list.matches_host(direct), "{direct}");
        }
        for proxied in ["169.255.0.1", "10.0.0.2", "example.org"] {
            assert!(!list.matches_host(proxied), "{proxied}");
        }
        let without_simple = BypassList::from_mac_exceptions::<&str>(&[], false);
        assert!(!without_simple.matches_host("nas"));
    }

    #[test]
    fn wildcards() {
        assert!(wildcard_match(b"*", b"anything"));
        assert!(wildcard_match(b"a*c", b"abbbc"));
        assert!(wildcard_match(b"*example*", b"www.example.com"));
        assert!(!wildcard_match(b"a*c", b"abd"));
        assert!(wildcard_match(b"10.*", b"10.0.0.1"));
        assert!(!wildcard_match(b"10.*", b"110.0.0.1"));
    }
}
