//! The compact share link (`lightning://v3/...`) and the tolerant reader for links that arrive
//! wrapped in other text.
//!
//! A v2 link is base64 of JSON around an iroh blob ticket, and that ticket lists every address
//! the sender's machine has: its public IP, its LAN and VPN interfaces. Anyone who sees the
//! link in a group chat can read them without ever connecting. A v3 link names the sender by
//! its node id only, with a hint of which relay it uses; the receiver finds the sender's
//! current addresses itself (LAN discovery, the relay, address lookup), the same way it finds
//! a trusted device. It is also a third of the length.
//!
//! v3 is base32 in lowercase: no `_` (which chat apps turn into italics), no `+` or `/`, and
//! a link that someone retyped or a phone capitalised still reads.

use crate::relays::{known_relay_id, known_relay_url};
use crate::share::{LightningTicket, TicketError, TICKET_URI_PREFIX};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Prefix of a compact share link.
pub const COMPACT_TICKET_URI_PREFIX: &str = "lightning://v3/";

/// A P2P share named by who has it and what it is, without any network address.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CompactShareTicket {
    pub share_id: Uuid,
    /// The sender's node id (an Ed25519 public key).
    pub node_id: [u8; 32],
    /// Root hash of the share's collection.
    pub root_hash: [u8; 32],
    /// The relay the sender used when it made the link. A hint only: the sender may have
    /// moved to another one since.
    pub relay_url: Option<String>,
    pub is_dir: bool,
    pub requires_password: bool,
}

/// The format of the binary payload. Anything else is a link from a newer version.
const FORMAT_P2P_SHARE: u8 = 1;
/// A cloud archive ([`LightningTicket::Cloud`]): the format byte, then the ticket as JSON.
/// 0.1.0 reads only [`FORMAT_P2P_SHARE`] and calls anything else "made by a newer version
/// of Lightning" (`TicketError::UnsupportedVersion`, error code `unsupported_ticket`), which
/// is why cloud links are written in this form and not as v2 JSON (that 0.1.0 would call
/// damaged).
const FORMAT_CLOUD: u8 = 2;
const FLAG_DIR: u8 = 0b0000_0001;
const FLAG_PASSWORD: u8 = 0b0000_0010;
const RELAY_MASK: u8 = 0b0000_1100;
const RELAY_NONE: u8 = 0b0000_0000;
/// One of n0's public relays, stored as its region label (`euc1-1`).
const RELAY_N0: u8 = 0b0000_0100;
const RELAY_URL: u8 = 0b0000_1000;
/// A relay of [`crate::relays::KNOWN_RELAYS`], stored as its one-byte id. Links from before
/// this existed use the two other forms, and still decode.
const RELAY_ID: u8 = 0b0000_1100;
const KNOWN_FLAGS: u8 = FLAG_DIR | FLAG_PASSWORD | RELAY_MASK;
const FIXED_LEN: usize = 2 + 16 + 32 + 32;

/// The public relays most nodes use. Spelled out in full they would double the link.
const N0_RELAY_PREFIX: &str = "https://";
const N0_RELAY_SUFFIX: &str = ".relay.n0.iroh.link./";

impl CompactShareTicket {
    pub fn encode_uri(&self) -> Result<String, TicketError> {
        let mut flags = 0;
        if self.is_dir {
            flags |= FLAG_DIR;
        }
        if self.requires_password {
            flags |= FLAG_PASSWORD;
        }
        let id_byte: [u8; 1];
        let relay: Option<&[u8]> = match self.relay_url.as_deref() {
            None => None,
            // n0's relays keep their region label although they have ids too: 0.1.0 reads
            // only the label and URL forms and refuses a link with an id as malformed, and
            // almost every link names one of n0's relays. An id is written only for a known
            // relay that has no older short form.
            Some(url) => Some(match (n0_region(url), known_relay_id(url)) {
                (Some(region), _) => {
                    flags |= RELAY_N0;
                    region.as_bytes()
                }
                (None, Some(id)) => {
                    flags |= RELAY_ID;
                    id_byte = [id];
                    &id_byte
                }
                (None, None) => {
                    flags |= RELAY_URL;
                    url.as_bytes()
                }
            }),
        };
        let mut bytes = Vec::with_capacity(FIXED_LEN + 1 + relay.map_or(0, <[u8]>::len));
        bytes.push(FORMAT_P2P_SHARE);
        bytes.push(flags);
        bytes.extend_from_slice(self.share_id.as_bytes());
        bytes.extend_from_slice(&self.node_id);
        bytes.extend_from_slice(&self.root_hash);
        if let Some(relay) = relay {
            let len = u8::try_from(relay.len()).map_err(|_| TicketError::Malformed)?;
            bytes.push(len);
            bytes.extend_from_slice(relay);
        }
        Ok(format!(
            "{COMPACT_TICKET_URI_PREFIX}{}",
            base32_encode(&bytes)
        ))
    }

    /// Decode the part after the prefix.
    fn decode_payload(payload: &str) -> Result<Self, TicketError> {
        let bytes = base32_decode(payload).ok_or(TicketError::Malformed)?;
        let (&format, rest) = bytes.split_first().ok_or(TicketError::Malformed)?;
        if format != FORMAT_P2P_SHARE {
            return Err(TicketError::UnsupportedVersion);
        }
        if bytes.len() < FIXED_LEN {
            return Err(TicketError::Malformed);
        }
        let flags = rest[0];
        if flags & !KNOWN_FLAGS != 0 {
            return Err(TicketError::UnsupportedVersion);
        }
        let array = |range: std::ops::Range<usize>| -> [u8; 32] {
            bytes[range].try_into().expect("a 32-byte range")
        };
        let share_id = Uuid::from_slice(&bytes[2..18]).map_err(|_| TicketError::Malformed)?;
        let node_id = array(18..50);
        let root_hash = array(50..82);
        let tail = &bytes[FIXED_LEN..];
        let relay_url = match flags & RELAY_MASK {
            RELAY_NONE if tail.is_empty() => None,
            // One length byte saying 1, and the id. An id this build does not know is a
            // relay of a newer one: the hint is dropped, the link still works.
            RELAY_ID => match tail {
                [1, id] => known_relay_url(*id).map(String::from),
                _ => return Err(TicketError::Malformed),
            },
            kind @ (RELAY_N0 | RELAY_URL) => {
                // Exactly one length-prefixed string and nothing after it: a link with text
                // glued to its end must not decode as a link with a longer relay name.
                let (&len, text) = tail.split_first().ok_or(TicketError::Malformed)?;
                if text.len() != usize::from(len) || text.is_empty() {
                    return Err(TicketError::Malformed);
                }
                let text = std::str::from_utf8(text).map_err(|_| TicketError::Malformed)?;
                Some(if kind == RELAY_N0 {
                    if !is_region_label(text) {
                        return Err(TicketError::Malformed);
                    }
                    format!("{N0_RELAY_PREFIX}{text}{N0_RELAY_SUFFIX}")
                } else {
                    text.to_owned()
                })
            }
            _ => return Err(TicketError::Malformed),
        };
        Ok(Self {
            share_id,
            node_id,
            root_hash,
            relay_url,
            is_dir: flags & FLAG_DIR != 0,
            requires_password: flags & FLAG_PASSWORD != 0,
        })
    }
}

/// `euc1-1` for `https://euc1-1.relay.n0.iroh.link./`, with or without the final dot or slash.
fn n0_region(url: &str) -> Option<&str> {
    let host = url.strip_prefix(N0_RELAY_PREFIX)?;
    let host = host.strip_suffix('/').unwrap_or(host);
    let host = host.strip_suffix('.').unwrap_or(host);
    let region = host.strip_suffix(".relay.n0.iroh.link")?;
    is_region_label(region).then_some(region)
}

fn is_region_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 32
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl LightningTicket {
    /// Decode a link of any version: `lightning://v3/...` (compact P2P share) or
    /// `lightning://v2/...`. Surrounding whitespace is ignored; for a link inside other text
    /// use [`find_in_text`](Self::find_in_text).
    pub fn decode_uri(uri: &str) -> Result<Self, TicketError> {
        let trimmed = uri.trim();
        if let Some(payload) = strip_prefix_ignore_case(trimmed, COMPACT_TICKET_URI_PREFIX) {
            if let Some(cloud) = decode_cloud_payload(payload) {
                return cloud;
            }
            return CompactShareTicket::decode_payload(payload).map(LightningTicket::P2pCompact);
        }
        let payload = strip_prefix_ignore_case(trimmed, TICKET_URI_PREFIX)
            .ok_or(TicketError::InvalidPrefix)?;
        LightningTicket::decode_v2_payload(payload)
    }

    /// The first share link in `text` that decodes, wherever it sits: a whole chat message
    /// ("here you go: lightning://v3/... enjoy"), a link a chat app broke over several lines,
    /// or one in angle brackets or Markdown. Device codes (`lightning://device/...`) are not
    /// share links and are skipped.
    ///
    /// A link may have been broken at any point by spaces or line breaks, and the text after
    /// it may start with something that looks like more of the link. So the pieces after a
    /// break are tried longest first: the right one is the longest that decodes, since a
    /// link with anything glued to its end does not.
    ///
    /// The text may be anything that was on the clipboard, so the work is bounded whatever
    /// it holds: at most [`MAX_LINK_CANDIDATES`] places that start like a share link are
    /// looked at, each read to at most [`MAX_LINK_CHARS`] characters in at most
    /// [`MAX_LINK_PIECES`] pieces.
    pub fn find_in_text(text: &str) -> Result<Self, TicketError> {
        find_link(
            text,
            &[
                (COMPACT_TICKET_URI_PREFIX, is_base32_char),
                (TICKET_URI_PREFIX, is_base64url_char),
            ],
            LightningTicket::decode_uri,
        )
    }
}

/// A cloud ticket as a v3 link: `lightning://v3/` + base32(`FORMAT_CLOUD` + JSON).
pub(crate) fn encode_cloud_uri(ticket: &LightningTicket) -> Result<String, TicketError> {
    let mut bytes = vec![FORMAT_CLOUD];
    serde_json::to_writer(&mut bytes, ticket)?;
    Ok(format!(
        "{COMPACT_TICKET_URI_PREFIX}{}",
        base32_encode(&bytes)
    ))
}

/// The cloud ticket in a v3 payload, if the payload is one (`None`: another format).
fn decode_cloud_payload(payload: &str) -> Option<Result<LightningTicket, TicketError>> {
    let bytes = base32_decode(payload)?;
    let (&format, json) = bytes.split_first()?;
    if format != FORMAT_CLOUD {
        return None;
    }
    Some(match serde_json::from_slice::<LightningTicket>(json) {
        Ok(ticket @ LightningTicket::Cloud { .. }) => Ok(ticket),
        // Only cloud tickets are written this way; a cloud ticket a newer version extended
        // in a way this one cannot read fails like any other newer link.
        Ok(_) => Err(TicketError::Malformed),
        Err(err) if err.is_data() => Err(TicketError::UnsupportedVersion),
        // Cut short or damaged on the way.
        Err(_) => Err(TicketError::Malformed),
    })
}

/// A link prefix and the alphabet of the payload after it.
pub(crate) type LinkKindPattern = (&'static str, fn(char) -> bool);

/// The first link in `text` that starts with one of `kinds` (a prefix, matched in any case,
/// and the alphabet of what follows it) and that `decode` takes, given the canonical prefix
/// and the payload. The extraction [`LightningTicket::find_in_text`] describes, with its
/// bounds, for every kind of Lightning link: share links, invites, device codes.
pub(crate) fn find_link<T>(
    text: &str,
    kinds: &[LinkKindPattern],
    decode: impl Fn(&str) -> Result<T, TicketError>,
) -> Result<T, TicketError> {
    let lower = text.to_ascii_lowercase();
    let mut first_error = None;
    let mut candidates = 0;
    for (start, _) in lower.match_indices("lightning://") {
        let rest = &text[start..];
        let Some(&(prefix, alphabet)) = kinds
            .iter()
            .find(|(prefix, _)| strip_prefix_ignore_case(rest, prefix).is_some())
        else {
            continue;
        };
        candidates += 1;
        if candidates > MAX_LINK_CANDIDATES {
            break;
        }
        let pieces = link_pieces(&rest[prefix.len()..], alphabet);
        for count in (1..=pieces.len()).rev() {
            let payload: String = pieces[..count].concat();
            match decode(&format!("{prefix}{payload}")) {
                Ok(found) => return Ok(found),
                Err(err) => {
                    first_error.get_or_insert(err);
                }
            }
        }
    }
    Err(first_error.unwrap_or(TicketError::InvalidPrefix))
}

/// Places in a text that start like a share link and are tried, at most. A text with more
/// than this many links in it is not one to pick a link out of.
pub const MAX_LINK_CANDIDATES: usize = 16;
/// The longest payload a link is read to. A compact link is under 600 characters, a v2 link
/// with a long OpenList path a few thousand.
pub const MAX_LINK_CHARS: usize = 16 * 1024;
/// The most pieces a link broken by spaces or line breaks is put back together from.
pub const MAX_LINK_PIECES: usize = 32;

/// The run of payload characters after a prefix, as pieces: a new piece starts after every
/// gap of whitespace. A gap with a blank line in it, or anything else that is not payload,
/// ends the link. Never more than [`MAX_LINK_PIECES`] pieces, nor more than one character
/// beyond [`MAX_LINK_CHARS`], so that an overlong run fails to decode instead of being read
/// to its end.
fn link_pieces(text: &str, alphabet: fn(char) -> bool) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = text;
    let mut length = 0;
    while pieces.len() < MAX_LINK_PIECES {
        let window = MAX_LINK_CHARS + 1 - length;
        // Payload characters are ASCII: up to the first other character, a count of them is
        // also a byte offset.
        let end = rest
            .char_indices()
            .take(window)
            .find(|&(_, c)| !alphabet(c))
            .map_or_else(|| rest.len().min(window), |(at, _)| at);
        if end == 0 {
            break;
        }
        pieces.push(&rest[..end]);
        length += end;
        if length > MAX_LINK_CHARS {
            break;
        }
        rest = &rest[end..];
        let gap = rest
            .find(|c: char| !(c.is_whitespace() || is_invisible(c)))
            .unwrap_or(rest.len());
        let gap_text = &rest[..gap];
        if gap == 0 || gap_text.matches('\n').count() > 1 {
            break;
        }
        rest = &rest[gap..];
    }
    pieces
}

/// Characters some apps put into long words so they can wrap them.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}' | '\u{ad}'
    )
}

fn is_base32_char(c: char) -> bool {
    c.is_ascii_alphabetic() || ('2'..='7').contains(&c)
}

pub(crate) fn is_base64url_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

const BASE32_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// RFC 4648 base32, lowercase, without padding.
fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32_ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32_ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// The inverse of [`base32_encode`], in either case. `None` for anything it could not have
/// produced, padding bits included.
fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for c in text.bytes() {
        let value = match c.to_ascii_lowercase() {
            c @ b'a'..=b'z' => c - b'a',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    // What is left over is padding: fewer than five bits, all zero.
    (bits < 5 && buffer & ((1 << bits) - 1) == 0).then_some(out)
}

/// What a pasted link is, for a "Receive <name> from <sender>?" sheet, before anything is
/// downloaded (`LightningService::describe_link`). Everything in it is what the link and its
/// sender say: display text, unsanitised only where noted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkDescription {
    pub share_id: Uuid,
    pub kind: LinkKind,
    /// Who is sending, as they put it (sanitised). Absent when they do not share it, for
    /// OpenList links, and when only the link could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<crate::PeerInfo>,
    /// The link is to a share of this device.
    #[serde(default)]
    pub own: bool,
    #[serde(default)]
    pub requires_password: bool,
    /// Absent for a share with a password: the link alone reveals nothing about its files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The sender could not tell (it runs 0.1.0): only what the link itself carries is known.
    #[serde(default)]
    pub from_link_only: bool,
}

/// How a link is fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// From the sender's device.
    P2p,
    /// From cloud storage (OpenList, WebDAV). Sent as `open_list`, the name 0.1.0 knows.
    #[serde(rename = "open_list")]
    Cloud,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(relay_url: Option<&str>) -> CompactShareTicket {
        CompactShareTicket {
            share_id: Uuid::from_u128(0x1234_5678_9abc_4def_8123_4567_89ab_cdef),
            node_id: [0xa7; 32],
            root_hash: [0x3c; 32],
            relay_url: relay_url.map(String::from),
            is_dir: true,
            requires_password: false,
        }
    }

    #[test]
    fn base32_round_trips_every_length() {
        for len in 0..40 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let text = base32_encode(&bytes);
            assert_eq!(base32_decode(&text).unwrap(), bytes, "{len}");
            assert_eq!(base32_decode(&text.to_uppercase()).unwrap(), bytes);
        }
        assert_eq!(base32_encode(b"foobar"), "mzxw6ytboi");
        // Not the alphabet, and padding bits that are not zero.
        assert!(base32_decode("mzxw6ytbo1").is_none());
        assert!(base32_decode("mzxw6ytboj").is_none());
    }

    #[test]
    fn compact_links_round_trip_and_stay_short() {
        for relay in [
            None,
            Some("https://euc1-1.relay.n0.iroh.link./"),
            Some("https://relay.example.com/"),
        ] {
            let ticket = sample(relay);
            let uri = ticket.encode_uri().unwrap();
            assert!(uri.starts_with(COMPACT_TICKET_URI_PREFIX));
            assert!(
                uri.bytes()
                    .skip(COMPACT_TICKET_URI_PREFIX.len())
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
                "{uri}"
            );
            let decoded = LightningTicket::decode_uri(&uri).unwrap();
            assert_eq!(decoded, LightningTicket::P2pCompact(ticket));
            // Retyped in capitals, or capitalised by a phone at the start of a sentence.
            assert_eq!(
                LightningTicket::decode_uri(&uri.to_uppercase()).unwrap(),
                decoded
            );
        }
        let usual = sample(Some("https://euc1-1.relay.n0.iroh.link./"))
            .encode_uri()
            .unwrap();
        assert!(usual.len() <= 160, "{} characters", usual.len());
        // The other spellings of an n0 relay come back in the canonical one.
        let spelled = sample(Some("https://use1-1.relay.n0.iroh.link"));
        let LightningTicket::P2pCompact(back) =
            LightningTicket::decode_uri(&spelled.encode_uri().unwrap()).unwrap()
        else {
            panic!("not a compact ticket");
        };
        assert_eq!(
            back.relay_url.as_deref(),
            Some("https://use1-1.relay.n0.iroh.link./")
        );
    }

    #[test]
    fn damaged_or_newer_compact_links_are_refused_with_a_reason() {
        let uri = sample(Some("https://euc1-1.relay.n0.iroh.link./"))
            .encode_uri()
            .unwrap();
        let payload = &uri[COMPACT_TICKET_URI_PREFIX.len()..];
        // Cut short, or with something glued to the end.
        for broken in [&payload[..payload.len() - 8], &format!("{payload}abcdefgh")] {
            assert!(matches!(
                LightningTicket::decode_uri(&format!("{COMPACT_TICKET_URI_PREFIX}{broken}")),
                Err(TicketError::Malformed)
            ));
        }
        // A format this version does not know (2 is a cloud link's).
        let mut newer = base32_decode(payload).unwrap();
        newer[0] = 3;
        assert!(matches!(
            LightningTicket::decode_uri(&format!(
                "{COMPACT_TICKET_URI_PREFIX}{}",
                base32_encode(&newer)
            )),
            Err(TicketError::UnsupportedVersion)
        ));
    }

    #[test]
    fn relay_ids_decode_and_unknown_ids_only_lose_the_hint() {
        // n0's relays have ids, but are written as their region label, which 0.1.0 reads.
        let uri = sample(Some("https://aps1-1.relay.n0.iroh.link"))
            .encode_uri()
            .unwrap();
        let bytes = base32_decode(&uri[COMPACT_TICKET_URI_PREFIX.len()..]).unwrap();
        assert_eq!(bytes[1] & RELAY_MASK, RELAY_N0);
        assert_eq!(&bytes[FIXED_LEN..], b"\x06aps1-1");

        let with_tail = |tail: &[u8]| {
            let mut newer = bytes[..FIXED_LEN].to_vec();
            newer[1] = (newer[1] & !RELAY_MASK) | RELAY_ID;
            newer.extend_from_slice(tail);
            LightningTicket::decode_uri(&format!(
                "{COMPACT_TICKET_URI_PREFIX}{}",
                base32_encode(&newer)
            ))
        };
        // An id this build knows names its relay.
        let LightningTicket::P2pCompact(back) = with_tail(&[1, 4]).unwrap() else {
            panic!("not a compact ticket");
        };
        assert_eq!(
            back.relay_url.as_deref(),
            Some("https://aps1-1.relay.n0.iroh.link./")
        );
        // A relay a newer build knows and this one does not: the link works without a hint.
        let LightningTicket::P2pCompact(newer) = with_tail(&[1, 250]).unwrap() else {
            panic!("not a compact ticket");
        };
        assert_eq!(newer.relay_url, None);
        assert_eq!(newer.root_hash, [0x3c; 32]);
        // Anything else after the flag is damage.
        for broken in [&[][..], &[1], &[2, 4, 4], &[1, 4, 0], &[0]] {
            assert!(
                matches!(with_tail(broken), Err(TicketError::Malformed)),
                "{broken:?}"
            );
        }
    }

    #[test]
    fn links_are_found_in_whatever_text_they_arrived_in() {
        let compact = sample(Some("https://euc1-1.relay.n0.iroh.link./"));
        let uri = compact.encode_uri().unwrap();
        let v2 = LightningTicket::P2p {
            share_id: Uuid::nil(),
            blob_ticket: "blobaaaa1234".into(),
            name: "report.pdf".into(),
            is_dir: false,
            requires_password: true,
        };
        let v2_uri = v2.encode_uri().unwrap();
        let expected = LightningTicket::P2pCompact(compact);
        let (head, tail) = uri.split_at(60);

        for text in [
            format!("Here is the file: {uri} enjoy!"),
            format!("<{uri}>"),
            format!("[link]({uri})."),
            format!("{uri}\nThanks"),
            format!("{head}\n{tail}\nsee you"),
            format!("{head} {tail}"),
            format!("{head}\u{200b}{tail} ok"),
            uri.replacen("lightning", "Lightning", 1),
            format!("first a device code lightning://device/v1/abc then {uri}"),
        ] {
            assert_eq!(
                LightningTicket::find_in_text(&text).unwrap(),
                expected,
                "{text:?}"
            );
        }
        assert_eq!(
            LightningTicket::find_in_text(&format!("from 0.1.0:\n{v2_uri}\n-- sent from my phone"))
                .unwrap(),
            v2
        );

        // A blank line ends a link: the rest is another paragraph.
        assert!(LightningTicket::find_in_text(&format!("{head}\n\n{tail}")).is_err());
        assert!(matches!(
            LightningTicket::find_in_text("no link here"),
            Err(TicketError::InvalidPrefix)
        ));
        assert!(matches!(
            LightningTicket::find_in_text("lightning://device/v1/abc"),
            Err(TicketError::InvalidPrefix)
        ));
        // Several links: the first one that decodes, trailing punctuation and CRLF aside.
        let other = sample(None).encode_uri().unwrap();
        assert_eq!(
            LightningTicket::find_in_text(&format!(
                "lightning://v3/broken, then {head}\r\n{tail}.\r\nand {other}"
            ))
            .unwrap(),
            expected
        );
    }

    /// Whatever was copied, finding a link in it is quick: the text is the clipboard's, and
    /// the clipboard watcher looks at every copy.
    #[test]
    fn looking_for_a_link_in_hostile_text_is_bounded() {
        let uri = sample(None).encode_uri().unwrap();
        let hostile = [
            // One endless "link".
            format!("lightning://v3/{}", "a".repeat(4 << 20)),
            // A link broken into a million pieces.
            format!("lightning://v3/{}", "a ".repeat(1 << 20)),
            // A million links that do not decode, the real one at the end.
            format!("{}{uri}", "lightning://v3/aaaa ".repeat(1 << 16)),
            format!("{}{uri}", "lightning://v2/aaaa\n".repeat(1 << 16)),
        ];
        let started = std::time::Instant::now();
        for text in &hostile {
            assert!(LightningTicket::find_in_text(text).is_err());
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        // A real link of the longest kind still fits.
        let long = LightningTicket::OpenListE2ee {
            share_id: Uuid::nil(),
            remote_path: format!("/lightning/{}", "deep/".repeat(1000)),
            key_b64: "k".repeat(44),
            file_name: "x".repeat(255),
            is_zip: false,
            total_bytes: 1,
            // The server-signed download address of the same object (lane B's D4).
            fetch_url: Some(format!(
                "https://openlist.example/d/lightning/{}x.lenc?sign={}",
                "deep/".repeat(1000),
                "s".repeat(64)
            )),
            fetch_parts: Vec::new(),
        };
        let long_uri = long.encode_uri().unwrap();
        assert!(long_uri.len() < MAX_LINK_CHARS);
        assert_eq!(
            LightningTicket::find_in_text(&format!("see {long_uri} ok")).unwrap(),
            long
        );
    }
}
