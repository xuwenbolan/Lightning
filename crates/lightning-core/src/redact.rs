//! Scrubbing text for the diagnostics bundle.
//!
//! Log lines are written by this app, by iroh and by everything in between, and carry
//! whatever those put into them. They cannot be trusted to be free of personal data, so
//! every line that goes into the bundle passes through [`Redactor`]:
//!
//! 1. Known values are replaced wherever they appear (ASCII case-insensitively): this
//!    device's names, the user name and home folder, the names of paired devices, shared
//!    and received files, OpenList credentials and hosts, custom server addresses.
//! 2. Every remaining word is classified, and anything that looks like a URL, an email
//!    address, a path, an IP address or socket address, a UUID, a long id or key (hex and
//!    base32 node ids, hashes, tokens) or a host / file name is replaced by a placeholder.
//! 3. In a JSON log line, fields whose name says they hold an address, a path, a name, a
//!    node, a key or a token are dropped whole, and only scalar fields are kept.
//!
//! This errs on the side of removing too much: a bundle is for finding out what went wrong,
//! and the messages and error kinds survive.

use serde_json::{Map, Value};

/// Values shorter than this are not replaced as literals: they would match all over the
/// place ("pc", "me") and say nothing on their own.
const MIN_LITERAL_CHARS: usize = 3;

/// Field names (or parts of them) whose values are dropped from log lines.
const SECRET_FIELD_PARTS: &[&str] = &[
    "addr", "path", "url", "uri", "name", "node", "peer", "remote", "endpoint", "relay", "host",
    "token", "password", "secret", "key", "ticket", "backup", "dir", "file", "hash",
];

pub(crate) struct Redactor {
    /// Lower-case (ASCII) literals, longest first, so a longer value is replaced before a
    /// shorter one inside it.
    literals: Vec<String>,
}

impl Redactor {
    pub(crate) fn new(literals: impl IntoIterator<Item = String>) -> Self {
        let mut literals: Vec<String> = literals
            .into_iter()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| l.chars().count() >= MIN_LITERAL_CHARS)
            .collect();
        literals.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        literals.dedup();
        Self { literals }
    }

    /// `text` with known values and anything that looks personal replaced.
    pub(crate) fn text(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for literal in &self.literals {
            text = replace_ignore_ascii_case(&text, literal, "<name>");
        }
        text.split_inclusive(char::is_whitespace)
            .map(|word| {
                let (core, rest) = word.split_at(word.trim_end().len());
                format!("{}{rest}", scrub_word(core))
            })
            .collect()
    }

    /// A log line as it may go into the bundle, or `None` to leave it out (it is not one
    /// of the JSON lines this app writes).
    pub(crate) fn log_line(&self, line: &str) -> Option<String> {
        let Value::Object(event) = serde_json::from_str::<Value>(line).ok()? else {
            return None;
        };
        let mut out = Map::new();
        for key in ["timestamp", "level", "target"] {
            if let Some(Value::String(value)) = event.get(key) {
                out.insert(key.into(), Value::String(self.text(value)));
            }
        }
        if let Some(Value::Object(fields)) = event.get("fields") {
            let mut kept = Map::new();
            for (name, value) in fields {
                kept.insert(name.clone(), self.field(name, value));
            }
            out.insert("fields".into(), Value::Object(kept));
        }
        serde_json::to_string(&Value::Object(out)).ok()
    }

    fn field(&self, name: &str, value: &Value) -> Value {
        let lower = name.to_ascii_lowercase();
        if name != "message" && SECRET_FIELD_PARTS.iter().any(|part| lower.contains(part)) {
            return Value::String("<redacted>".into());
        }
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(_) | Value::Object(_) => Value::String("<redacted>".into()),
        }
    }
}

fn replace_ignore_ascii_case(text: &str, needle_lower: &str, with: &str) -> String {
    let haystack = text.to_ascii_lowercase();
    // ASCII lower-casing keeps every byte where it was, so positions carry over.
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, _) in haystack.match_indices(needle_lower) {
        if at < last {
            continue;
        }
        out.push_str(&text[last..at]);
        out.push_str(with);
        last = at + needle_lower.len();
    }
    out.push_str(&text[last..]);
    out
}

/// One whitespace-free word: kept, or replaced whole by a placeholder. Punctuation around
/// it (quotes, brackets, a trailing comma) stays.
fn scrub_word(word: &str) -> String {
    // Square brackets are part of an IPv6 socket address (`[::1]:4433`), so they are only
    // taken off once the word is known not to be one.
    for wrappers in ["\"'`(){}<>,;", "\"'`()[]{}<>,;"] {
        let is_wrapper = |c: char| wrappers.contains(c);
        let start = word.len() - word.trim_start_matches(is_wrapper).len();
        let inner = word
            .trim_start_matches(is_wrapper)
            .trim_end_matches(is_wrapper);
        // A sentence's full stop or colon is not part of the word.
        let inner = inner.trim_end_matches(['.', ':']);
        if inner.is_empty() || inner.starts_with('<') {
            return word.to_owned();
        }
        if let Some(placeholder) = classify(inner) {
            let end = start + inner.len();
            return format!("{}{placeholder}{}", &word[..start], &word[end..]);
        }
    }
    scrub_parts(word)
}

/// Characters that join values into one word in Display and Debug output:
/// `peer=192.168.1.2:4433`, `PublicKey(9f86d08188)`, `{path:"/home/a"}`.
const JOINERS: &[char] = &[
    '=', '(', ')', '[', ']', '{', '}', '<', '>', ',', ';', '"', '\'', '`', '|',
];

/// A word that is not personal as a whole may still hold something that is: each piece
/// between [`JOINERS`] is scrubbed on its own, and so is the value after a `key:` label.
fn scrub_parts(word: &str) -> String {
    if word.contains(JOINERS) {
        let mut out = String::with_capacity(word.len());
        let mut piece_start = 0;
        for (at, c) in word.char_indices() {
            if JOINERS.contains(&c) {
                out.push_str(&scrub_piece(&word[piece_start..at]));
                out.push(c);
                piece_start = at + c.len_utf8();
            }
        }
        out.push_str(&scrub_piece(&word[piece_start..]));
        return out;
    }
    if let Some((label, value)) = word.split_once(':') {
        let is_label = !label.is_empty()
            && label
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == '_' || c == '-');
        if is_label && !value.is_empty() && !value.starts_with(':') {
            return format!("{label}:{}", scrub_piece(value));
        }
    }
    word.to_owned()
}

/// One piece of a word split by [`scrub_parts`]; it holds no joiner.
fn scrub_piece(piece: &str) -> String {
    let inner = piece.trim_end_matches(['.', ':']);
    if inner.is_empty() {
        return piece.to_owned();
    }
    match classify(inner) {
        Some(placeholder) => format!("{placeholder}{}", &piece[inner.len()..]),
        None if piece.contains(':') => scrub_parts(piece),
        None => piece.to_owned(),
    }
}

fn classify(word: &str) -> Option<&'static str> {
    if word.contains("://") {
        return Some("<url>");
    }
    if let Some((user, domain)) = word.split_once('@') {
        if !user.is_empty() && domain.contains('.') {
            return Some("<email>");
        }
    }
    if looks_like_address(word) {
        return Some("<addr>");
    }
    if uuid::Uuid::parse_str(word).is_ok() {
        return Some("<id>");
    }
    if looks_like_path(word) {
        return Some("<path>");
    }
    if looks_like_id(word) {
        return Some("<id>");
    }
    if looks_like_host_or_file(word) {
        return Some("<name>");
    }
    None
}

fn looks_like_address(word: &str) -> bool {
    let bare = word.trim_start_matches('[').trim_end_matches(']');
    word.parse::<std::net::SocketAddr>().is_ok()
        || bare.parse::<std::net::IpAddr>().is_ok()
        || word
            .rsplit_once(':')
            .is_some_and(|(ip, port)| ip.parse::<std::net::IpAddr>().is_ok() && !port.is_empty())
}

fn looks_like_path(word: &str) -> bool {
    let bytes = word.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    // Module paths (`lightning_core::service`) have no slashes and stay.
    drive
        || word.starts_with('/')
        || word.starts_with('~')
        || word.starts_with('\\')
        || (word.len() > 2 && (word.contains('/') || word.contains('\\')))
}

/// Node ids, hashes, keys, tokens: long runs of letters and digits that mix both, or long
/// hex.
fn looks_like_id(word: &str) -> bool {
    let alnum = word
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !alnum {
        return false;
    }
    let digits = word.chars().filter(char::is_ascii_digit).count();
    let letters = word.chars().filter(char::is_ascii_alphabetic).count();
    let hex = word.chars().all(|c| c.is_ascii_hexdigit());
    // iroh prints node ids short as their first ten hex digits (`fmt_short`, and the
    // `Debug` of a key); ten mixed hex characters are not an English word.
    let short_hex = hex && word.len() >= 10 && digits > 0 && letters > 0;
    (hex && word.len() >= 12) || short_hex || (word.len() >= 16 && digits > 0 && letters > 0)
}

/// `nas.example.com`, `report.pdf`, `Alices-MacBook-Pro.local`: dotted names whose last part
/// is a word, not a version number.
fn looks_like_host_or_file(word: &str) -> bool {
    if !word.contains('.') {
        return false;
    }
    let Some(last) = word.rsplit('.').next() else {
        return false;
    };
    let first = word.split('.').next().unwrap_or_default();
    !first.is_empty() && last.chars().next().is_some_and(char::is_alphabetic)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub(text: &str) -> String {
        Redactor::new(["Alice's MacBook".to_string(), "alice".to_string()]).text(text)
    }

    #[test]
    fn personal_values_become_placeholders() {
        let cases = [
            ("connected to Alice's MacBook", "connected to <name>"),
            ("user ALICE logged in", "user <name> logged in"),
            (
                "GET https://nas.example.com/dav?sign=abc failed",
                "GET <url> failed",
            ),
            ("saved to /home/bob/Downloads/x.pdf.", "saved to <path>."),
            ("saved to C:\\Users\\bob\\x.pdf", "saved to <path>"),
            ("peer 192.168.1.20:53318 refused", "peer <addr> refused"),
            ("bound [::1]:4433", "bound <addr>"),
            ("addr fe80::1", "addr <addr>"),
            (
                "node 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08 online",
                "node <id> online",
            ),
            (
                "share 1b4e28ba-2fa1-11d2-883f-0016d3cca427 done",
                "share <id> done",
            ),
            ("ticket blobaaaqmzx4kl2u5n3ga6wv7 ok", "ticket <id> ok"),
            ("mail bob@example.com", "mail <email>"),
            ("uploaded \"report.pdf\", 3 MB", "uploaded \"<name>\", 3 MB"),
            ("host nas.local:", "host <name>:"),
        ];
        for (input, expected) in cases {
            assert_eq!(scrub(input), expected, "{input}");
        }
    }

    /// Display and Debug output glues values to labels and brackets; the value inside is
    /// still found.
    #[test]
    fn values_joined_to_labels_and_brackets_are_found() {
        let cases = [
            ("peer=192.168.1.20:53318 refused", "peer=<addr> refused"),
            ("addr:10.0.0.5 gone", "addr:<addr> gone"),
            (
                "remote_node_id=9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
                "remote_node_id=<id>",
            ),
            ("PublicKey(9f86d08188) closed", "PublicKey(<id>) closed"),
            ("dialing 9f86d08188", "dialing <id>"),
            ("Os{code:2,addr:10.0.0.5}", "Os{code:2,addr:<addr>}"),
            (
                "state=Failed(PermissionDenied)",
                "state=Failed(PermissionDenied)",
            ),
            ("bytes=1234567", "bytes=1234567"),
            ("peer=[fe80::1]:4433", "peer=[<addr>]:4433"),
        ];
        for (input, expected) in cases {
            assert_eq!(scrub(input), expected, "{input}");
        }
    }

    #[test]
    fn ordinary_words_and_codes_stay() {
        for text in [
            "failed to bind configured bridge port; trying ephemeral port",
            "error kind: peer_unreachable (code 7)",
            "lightning_core::service applied migration 2",
            "iroh 1.5.0 started in 0.25s at 2026-11-29T10:00:00.000Z",
            "and/or",
        ] {
            let scrubbed = scrub(text);
            if text == "and/or" {
                // Over-redaction is acceptable; leaking is not.
                assert_eq!(scrubbed, "<path>");
            } else {
                assert_eq!(scrubbed, text);
            }
        }
    }

    #[test]
    fn log_lines_keep_only_scalar_fields_and_drop_secret_ones() {
        let redactor = Redactor::new(["Desk-of-Alice".to_string()]);
        let line = serde_json::json!({
            "timestamp": "2026-11-29T10:00:00.000Z",
            "level": "INFO",
            "target": "lightning_bridge::mdns",
            "fields": {
                "message": "advertised on Desk-of-Alice at 10.0.0.5:53318",
                "fullname": "Desk-of-Alice._lightning._tcp.local.",
                "node_id": "abc",
                "remote_path": "share/x.pdf",
                "port": 53318,
                "ok": true,
                "err": "connect to https://relay.example.com failed",
                "list": ["a", "b"],
            },
            "spans": [{ "name": "secret span" }],
        })
        .to_string();
        let out: Value = serde_json::from_str(&redactor.log_line(&line).unwrap()).unwrap();
        assert_eq!(
            out,
            serde_json::json!({
                "timestamp": "2026-11-29T10:00:00.000Z",
                "level": "INFO",
                "target": "lightning_bridge::mdns",
                "fields": {
                    "message": "advertised on <name> at <addr>",
                    "fullname": "<redacted>",
                    "node_id": "<redacted>",
                    "remote_path": "<redacted>",
                    "port": 53318,
                    "ok": true,
                    "err": "connect to <url> failed",
                    "list": "<redacted>",
                },
            })
        );
        assert_eq!(redactor.log_line("plain text from an old version"), None);
        assert_eq!(redactor.log_line("[1, 2]"), None);
    }
}
