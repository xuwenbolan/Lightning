//! Checking addresses before anything is sent to them: the ones the user typed for OpenList,
//! and the download addresses that arrive inside share links.

use crate::StorageError;
use std::net::IpAddr;
use url::{Host, Url};

/// An address from the settings, ready to build request URLs from: http(s), with a host,
/// and with any `user:password@` taken out of it.
#[derive(Debug, Clone)]
pub(crate) struct ConfiguredUrl {
    pub(crate) url: Url,
    /// Credentials that were embedded in the address, if any.
    pub(crate) username: Option<String>,
    pub(crate) password: Option<String>,
}

/// Parse an address the user typed. `what` names the setting in the error ("OpenList
/// address"). The error never repeats the input: it may hold a password.
pub(crate) fn parse_configured_url(raw: &str, what: &str) -> Result<ConfiguredUrl, StorageError> {
    let invalid = |why: &str| StorageError::InvalidUrl(format!("the {what} {why}"));
    let mut url = Url::parse(raw.trim())
        .map_err(|_| invalid("is not a valid address; it must start with http:// or https://"))?;
    // `nas.local:5244/dav` parses too: as a URL whose scheme is `nas.local`. Such a URL has no
    // host and cannot take path segments, which used to panic on first use.
    if !matches!(url.scheme(), "http" | "https") || url.cannot_be_a_base() {
        return Err(invalid("must start with http:// or https://"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(invalid("has no host name"));
    }

    let decode = |part: &str| {
        percent_decode(part)
            .ok_or_else(|| invalid("has a user name or password that cannot be read"))
    };
    let username = match url.username() {
        "" => None,
        name => Some(decode(name)?),
    };
    let password = url.password().map(decode).transpose()?;
    // Every request URL and every public link is built from this value. Credentials left
    // in it would be handed to whoever receives a link.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.pop_if_empty();
    }
    Ok(ConfiguredUrl {
        url,
        username,
        password,
    })
}

pub(crate) fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `scheme://host:port` of a URL, for messages: enough to recognise a server, and free of
/// paths, signatures and credentials.
pub(crate) fn origin_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    }
}

pub(crate) fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Whether `url` can only lead to this machine or the local network: an address in a
/// private range, or a name that is never public (`nas`, `nas.local`, `localhost`).
/// Unencrypted HTTP is acceptable there; across the internet it exposes the password.
pub(crate) fn is_local_network(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => is_private_ip(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => is_private_ip(IpAddr::V6(ip)),
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            const LOCAL_SUFFIXES: [&str; 5] =
                [".local", ".localhost", ".lan", ".home.arpa", ".internal"];
            name == "localhost"
                || !name.contains('.')
                || LOCAL_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        }
        None => false,
    }
}

fn is_private_ip(ip: IpAddr) -> bool {
    match unmapped(ip) {
        IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                // 100.64.0.0/10: carrier-grade NAT, which is also what Tailscale hands out.
                || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                // fc00::/7 unique local, fe80::/10 link-local.
                || ip.segments()[0] & 0xfe00 == 0xfc00
                || ip.segments()[0] & 0xffc0 == 0xfe80
        }
    }
}

/// An IPv4 address written as IPv6 (`::ffff:127.0.0.1`) is still that IPv4 address.
fn unmapped(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// What a download address from a share link may point at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FetchPolicy {
    /// Accept this machine and link-local addresses too. Only for a link to the user's own
    /// OpenList server, and for tests, whose servers listen on 127.0.0.1.
    pub allow_local_hosts: bool,
}

/// Whether a link must never make this machine connect to `ip`: the machine itself, the
/// link-local range (which holds cloud metadata services), and addresses that are not hosts.
/// Private LAN ranges are allowed: an OpenList on a home NAS is an ordinary setup.
pub(crate) fn is_forbidden_fetch_ip(ip: IpAddr) -> bool {
    match unmapped(ip) {
        IpAddr::V4(ip) => {
            ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || ip.octets()[0] == 0
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.segments()[0] & 0xffc0 == 0xfe80
        }
    }
}

/// Whether the host of `url`, as written, is one a link may not point at. A name that only
/// resolves to such an address is caught when it is resolved.
pub(crate) fn is_forbidden_fetch_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => is_forbidden_fetch_ip(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => is_forbidden_fetch_ip(IpAddr::V6(ip)),
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => true,
    }
}

/// Check the download address a share link carries. It is whatever the link's author wrote:
/// only plain http(s) addresses are accepted, without credentials, and not ones that lead
/// back to this machine. The error does not repeat the address, which holds the signature.
pub fn check_fetch_url(raw: &str, policy: FetchPolicy) -> Result<Url, StorageError> {
    let refuse = |why: &str| StorageError::UnsafeUrl(why.to_owned());
    let url = Url::parse(raw.trim()).map_err(|_| refuse("it is not a valid address"))?;
    if !matches!(url.scheme(), "http" | "https") || url.cannot_be_a_base() {
        return Err(refuse("only http and https addresses are downloaded"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(refuse("it has no host name"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(refuse("it contains a user name or password"));
    }
    if !policy.allow_local_hosts && is_forbidden_fetch_host(&url) {
        return Err(refuse("it points to this computer or a link-local address"));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    fn configured(raw: &str) -> Result<ConfiguredUrl, StorageError> {
        parse_configured_url(raw, "OpenList address")
    }

    #[test]
    fn an_address_without_http_is_refused_instead_of_panicking_later() {
        for typo in [
            "localhost:5244/dav",
            "nas.local:5244/dav",
            "alist.example.com:5244/dav",
            "alist.example.com/dav",
            "192.168.1.5:5244/dav",
            "mailto:x@y",
            "ftp://host/dav",
            "file:///etc",
            "https://",
            "not a url",
            "",
        ] {
            let err = configured(typo).unwrap_err();
            assert!(matches!(err, StorageError::InvalidUrl(_)), "{typo}: {err}");
        }
        for fine in [
            "https://alist.example.com/dav",
            " http://192.168.1.5:5244/dav/ ",
            "http://[fd00::1]:5244/dav",
            "https://alist.example.com",
        ] {
            configured(fine).unwrap_or_else(|err| panic!("{fine}: {err}"));
        }
    }

    #[test]
    fn credentials_in_the_address_are_taken_out_of_it() {
        let parsed = configured("https://dav%40user:p%3Ass%2Fword@host.example/dav/").unwrap();
        assert_eq!(parsed.url.as_str(), "https://host.example/dav");
        assert_eq!(parsed.username.as_deref(), Some("dav@user"));
        assert_eq!(parsed.password.as_deref(), Some("p:ss/word"));

        let plain = configured("https://host.example/dav?x=1#frag").unwrap();
        assert_eq!(plain.url.as_str(), "https://host.example/dav");
        assert_eq!((plain.username, plain.password), (None, None));

        // The message names the setting and never the value.
        let err = configured("user:hunter2@host/dav").unwrap_err().to_string();
        assert!(err.contains("OpenList address"), "{err}");
        assert!(!err.contains("hunter2"), "{err}");
    }

    #[test]
    fn local_network_hosts_are_told_from_public_ones() {
        let local = |raw: &str| is_local_network(&Url::parse(raw).unwrap());
        for url in [
            "http://localhost:5244",
            "http://127.0.0.1",
            "http://192.168.1.10:5244/dav",
            "http://10.0.0.2",
            "http://172.20.1.1",
            "http://100.101.102.103",
            "http://169.254.1.1",
            "http://nas:5244",
            "http://nas.local",
            "http://files.home.arpa",
            "http://[::1]:5244",
            "http://[fd12:3456::1]",
            "http://[fe80::1]",
            "http://[::ffff:192.168.1.1]",
        ] {
            assert!(local(url), "{url}");
        }
        for url in [
            "http://alist.example.com",
            "http://8.8.8.8",
            "http://172.32.0.1",
            "http://100.128.0.1",
            "http://[2001:db8::1]",
            "http://local.example.com",
        ] {
            assert!(!local(url), "{url}");
        }
    }

    #[test]
    fn a_link_may_not_point_back_at_this_machine() {
        let check = |raw: &str| check_fetch_url(raw, FetchPolicy::default());
        for refused in [
            "http://127.0.0.1:5244/d/x?sign=s",
            "http://localhost/d/x",
            "http://app.localhost/d/x",
            "http://[::1]/d/x",
            "http://[::ffff:127.0.0.1]/d/x",
            "http://169.254.169.254/latest/meta-data",
            "http://0.0.0.0/x",
            "http://[fe80::1]/x",
            "https://user:pw@alist.example.com/d/x",
            "file:///etc/passwd",
            "ftp://alist.example.com/x",
            "javascript:alert(1)",
            "alist.example.com/d/x",
            "",
        ] {
            let err = check(refused).unwrap_err();
            assert!(
                matches!(err, StorageError::UnsafeUrl(_)),
                "{refused}: {err}"
            );
            // The address carries the signature and stays out of the message.
            assert!(!err.to_string().contains("sign="), "{err}");
        }
        for accepted in [
            "https://alist.example.com/d/drop/x.lenc?sign=abc",
            "http://alist.example.com:5244/d/x",
            "http://192.168.1.10:5244/d/x",
            "http://[fd00::10]/d/x",
        ] {
            check(accepted).unwrap_or_else(|err| panic!("{accepted}: {err}"));
        }
        // The user's own server, and test servers, may be local.
        let own = FetchPolicy {
            allow_local_hosts: true,
        };
        check_fetch_url("http://127.0.0.1:5244/d/x", own).unwrap();
        assert!(check_fetch_url("file:///etc/passwd", own).is_err());
    }

    #[test]
    fn forbidden_addresses() {
        for ip in [
            v4(127, 0, 0, 1),
            v4(127, 255, 0, 3),
            v4(169, 254, 169, 254),
            v4(0, 0, 0, 0),
            v4(0, 1, 2, 3),
            v4(224, 0, 0, 1),
            v4(255, 255, 255, 255),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
        ] {
            assert!(is_forbidden_fetch_ip(ip), "{ip}");
        }
        for ip in [v4(192, 168, 1, 10), v4(10, 0, 0, 1), v4(93, 184, 216, 34)] {
            assert!(!is_forbidden_fetch_ip(ip), "{ip}");
        }
    }

    #[test]
    fn origins_for_messages_have_no_path_or_secret() {
        let url = Url::parse("https://alist.example.com:8443/d/secret/path?sign=abc").unwrap();
        assert_eq!(origin_of(&url), "https://alist.example.com:8443");
        let other = Url::parse("https://alist.example.com:8443/else").unwrap();
        assert!(same_origin(&url, &other));
        assert!(!same_origin(
            &url,
            &Url::parse("http://alist.example.com:8443/").unwrap()
        ));
        assert!(same_origin(
            &Url::parse("https://a.example/").unwrap(),
            &Url::parse("https://a.example:443/x").unwrap()
        ));
    }
}
