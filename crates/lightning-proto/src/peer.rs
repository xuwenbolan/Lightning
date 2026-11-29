//! What the other side says about itself.
//!
//! A [`PeerInfo`] is self-asserted and display-only: anybody can put any name in it. Who a peer
//! is, is the iroh node id of the connection it came on, never this. So what is received is
//! [`sanitized`](PeerInfo::sanitized) before anything stores or shows it, and nothing decides
//! anything by it.

use crate::device::DevicePlatform;
use serde::{Deserialize, Serialize};

/// Longest name kept, in characters. Longer ones are cut.
pub const MAX_PEER_NAME_CHARS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub name: String,
    #[serde(default)]
    pub platform: DevicePlatform,
}

impl PeerInfo {
    /// The same, made safe to store and show; `None` when no name is left.
    pub fn sanitized(self) -> Option<Self> {
        Some(Self {
            name: sanitize_peer_name(&self.name)?,
            platform: self.platform,
        })
    }
}

/// A name someone else chose, made fit for one line of UI: control and invisible formatting
/// characters removed (they reorder text or hide parts of it), runs of whitespace turned into
/// one space, trimmed, and cut to [`MAX_PEER_NAME_CHARS`]. `None` when nothing is left.
pub fn sanitize_peer_name(raw: &str) -> Option<String> {
    sanitize_display_text(raw, MAX_PEER_NAME_CHARS)
}

/// [`sanitize_peer_name`] with another length limit, for other one-line text a peer chose
/// (the file names in an offer).
pub fn sanitize_display_text(raw: &str, max_chars: usize) -> Option<String> {
    let mut name = String::with_capacity(raw.len().min(max_chars.saturating_mul(4)));
    let mut chars = 0;
    let mut pending_space = false;
    for c in raw.chars() {
        if c.is_whitespace() {
            pending_space = !name.is_empty();
            continue;
        }
        if c.is_control() || is_format_char(c) {
            continue;
        }
        let needed = if pending_space { 2 } else { 1 };
        if chars + needed > max_chars {
            break;
        }
        if pending_space {
            name.push(' ');
            pending_space = false;
        }
        name.push(c);
        chars += needed;
    }
    (!name.is_empty()).then_some(name)
}

/// Unicode general category Cf (format): zero-width characters, bidirectional overrides and
/// isolates, tag characters and the like. None of them has a glyph of its own.
fn is_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned_of_what_does_not_show_and_cut_to_length() {
        assert_eq!(sanitize_peer_name("  Anna  ").as_deref(), Some("Anna"));
        // A right-to-left override makes "Anna\u{202E}fdp.exe" read as "Annaexe.pdf".
        assert_eq!(
            sanitize_peer_name("Anna\u{202E}fdp.exe").as_deref(),
            Some("Annafdp.exe")
        );
        assert_eq!(
            sanitize_peer_name("An\u{200B}na\u{0007}\r\n's\tMac\u{2028}Book").as_deref(),
            Some("Anna 's Mac Book")
        );
        for empty in ["", "   ", "\u{200B}\u{FEFF}", "\n\t\u{0000}"] {
            assert_eq!(sanitize_peer_name(empty), None, "{empty:?}");
        }
        // Characters, not bytes, and never a trailing space from the cut.
        let long = "名".repeat(100);
        assert_eq!(
            sanitize_peer_name(&long).unwrap().chars().count(),
            MAX_PEER_NAME_CHARS
        );
        let spaced = format!("{} b", "a".repeat(MAX_PEER_NAME_CHARS - 1));
        assert_eq!(
            sanitize_peer_name(&spaced).unwrap(),
            "a".repeat(MAX_PEER_NAME_CHARS - 1)
        );
        // Joiners are format characters too: an emoji sequence falls apart into its
        // pieces, which still show.
        assert_eq!(
            sanitize_peer_name("🧑\u{200D}💻 Li").as_deref(),
            Some("🧑💻 Li")
        );
    }

    #[test]
    fn a_peer_without_a_name_left_is_absent() {
        let peer = |name: &str| PeerInfo {
            name: name.into(),
            platform: DevicePlatform::MacOs,
        };
        assert_eq!(
            peer(" Anna\u{202E} ").sanitized(),
            Some(PeerInfo {
                name: "Anna".into(),
                platform: DevicePlatform::MacOs
            })
        );
        assert_eq!(peer("\u{2066}\u{2069}").sanitized(), None);
    }
}
