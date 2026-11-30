//! Relays every Lightning build knows by a one-byte id, so that a link can name the
//! sender's relay in two bytes instead of its whole URL.
//!
//! The table only grows: an id, once given, always names the same relay. A build that does
//! not know an id (a link from a newer one) drops the hint and finds the sender by its node
//! id, which is what a hint-less link does anyway.
//!
//! 0.1.0 reads no ids at all: a link with one is malformed to it. So a relay that already
//! has a short form readable by 0.1.0 (n0's, by region label) is still written in that form,
//! and its id is only ever read (`share_link.rs`).

/// `(id, url)`, in the canonical spelling iroh uses. Id 0 is never given.
pub const KNOWN_RELAYS: &[(u8, &str)] = &[
    // n0's public relays (iroh 1.5 `defaults::prod`).
    (1, "https://use1-1.relay.n0.iroh.link./"),
    (2, "https://usw1-1.relay.n0.iroh.link./"),
    (3, "https://euc1-1.relay.n0.iroh.link./"),
    (4, "https://aps1-1.relay.n0.iroh.link./"),
];

/// The id of `url` if it is a known relay, however it is spelled (scheme, trailing dot or
/// slash, case of the host).
pub fn known_relay_id(url: &str) -> Option<u8> {
    let key = relay_key(url)?;
    KNOWN_RELAYS
        .iter()
        .find(|(_, known)| relay_key(known).as_deref() == Some(key.as_str()))
        .map(|(id, _)| *id)
}

/// The relay a known id stands for.
pub fn known_relay_url(id: u8) -> Option<&'static str> {
    KNOWN_RELAYS
        .iter()
        .find(|(known, _)| *known == id)
        .map(|(_, url)| *url)
}

/// `https://Host.Example./` and `https://host.example` are the same relay.
fn relay_key(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("https://")?;
    let host = rest.strip_suffix('/').unwrap_or(rest);
    let host = host.strip_suffix('.').unwrap_or(host);
    (!host.is_empty() && !host.contains('/')).then(|| host.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_never_zero() {
        let mut ids: Vec<u8> = KNOWN_RELAYS.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), KNOWN_RELAYS.len());
        assert!(!ids.contains(&0));
        for (id, url) in KNOWN_RELAYS {
            assert_eq!(known_relay_id(url), Some(*id));
            assert_eq!(known_relay_url(*id), Some(*url));
        }
    }

    #[test]
    fn any_spelling_of_a_known_relay_has_its_id() {
        for url in [
            "https://euc1-1.relay.n0.iroh.link./",
            "https://euc1-1.relay.n0.iroh.link.",
            "https://euc1-1.relay.n0.iroh.link/",
            "https://EUC1-1.relay.n0.iroh.link",
        ] {
            assert_eq!(known_relay_id(url), Some(3), "{url}");
        }
        for url in [
            "http://euc1-1.relay.n0.iroh.link./",
            "https://euc1-1.relay.n0.iroh.link./path",
            "https://relay.example.com/",
            "",
        ] {
            assert_eq!(known_relay_id(url), None, "{url}");
        }
        assert_eq!(known_relay_url(0), None);
        assert_eq!(known_relay_url(200), None);
    }
}
