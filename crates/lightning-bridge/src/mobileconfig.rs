//! The configuration profile an iPhone installs to trust this desktop's bridge: the root CA
//! (`com.apple.security.root`) and a Home Screen icon to the phone page
//! (`com.apple.webClip.managed`).
//!
//! Unsigned: iOS shows it as "not verified", which is the truth, since nothing the phone
//! already trusts can vouch for it. The user checks the root's SHA-256 (shown by iOS under
//! the profile's details and by the desktop) before enabling full trust for it. The root
//! itself can only vouch for this desktop's own `.local` name (see [`crate::tls`]).
//!
//! The identifiers are stable per desktop, so installing the profile again (a renewed root,
//! another address) replaces the earlier one instead of adding a second icon.

use base64::{engine::general_purpose::STANDARD, Engine as _};

/// What goes into the profile.
#[derive(Debug, Clone)]
pub struct MobileConfig<'a> {
    /// The root CA, DER.
    pub ca_der: &'a [u8],
    /// Its SHA-256, colon hex. The first four bytes go into the profile's name, so the user
    /// can tell this desktop's profile from another one at a glance.
    pub ca_fingerprint: &'a str,
    /// The short desktop id: what keeps the identifiers of two desktops apart.
    pub desktop_id: &'a str,
    /// The phone page, for the Home Screen icon: `https://<label>.local:53318/`.
    pub web_clip_url: &'a str,
    /// The icon, PNG.
    pub icon_png: &'a [u8],
}

/// The first four bytes of a colon-hex fingerprint: `AB:CD:EF:01`.
pub fn short_fingerprint(fingerprint: &str) -> String {
    fingerprint.split(':').take(4).collect::<Vec<_>>().join(":")
}

/// The profile, as an XML property list.
pub fn mobileconfig(config: &MobileConfig<'_>) -> Vec<u8> {
    let short = short_fingerprint(config.ca_fingerprint);
    let base = format!(
        "dev.lightning.desktop.setup.{}",
        identifier_part(config.desktop_id)
    );
    let uuid = |part: &str| stable_uuid(&format!("{base}.{part}.{}", config.ca_fingerprint));

    let root = Dict(vec![
        ("PayloadType", s("com.apple.security.root")),
        ("PayloadVersion", Value::Integer(1)),
        ("PayloadIdentifier", s(&format!("{base}.root"))),
        ("PayloadUUID", s(&uuid("root"))),
        (
            "PayloadDisplayName",
            s(&format!("Lightning Local CA ({short})")),
        ),
        ("PayloadCertificateFileName", s("Lightning-Local-CA.cer")),
        ("PayloadContent", Value::Data(config.ca_der.to_vec())),
    ]);
    let web_clip = Dict(vec![
        ("PayloadType", s("com.apple.webClip.managed")),
        ("PayloadVersion", Value::Integer(1)),
        ("PayloadIdentifier", s(&format!("{base}.webclip"))),
        ("PayloadUUID", s(&uuid("webclip"))),
        ("PayloadDisplayName", s("Lightning")),
        ("Label", s("Lightning")),
        ("URL", s(config.web_clip_url)),
        ("Icon", Value::Data(config.icon_png.to_vec())),
        ("IsRemovable", Value::Bool(true)),
        // In Safari, so the page shares Safari's storage for this address.
        ("FullScreen", Value::Bool(false)),
        ("Precomposed", Value::Bool(true)),
    ]);
    let profile = Dict(vec![
        ("PayloadType", s("Configuration")),
        ("PayloadVersion", Value::Integer(1)),
        ("PayloadIdentifier", s(&base)),
        ("PayloadUUID", s(&uuid("profile"))),
        ("PayloadDisplayName", s(&format!("Lightning ({short})"))),
        ("PayloadOrganization", s("Lightning")),
        (
            "PayloadDescription",
            s(&format!(
                "让这台 iPhone 信任局域网里的 Lightning 桌面端（根证书 SHA-256 以 {short} 开头，\
                 只能为这台电脑的 .local 名字担保），并在主屏幕添加 Lightning。\n\
                 Lets this iPhone trust the Lightning desktop on your local network (root \
                 certificate SHA-256 starting with {short}, good only for this computer's \
                 .local name) and adds Lightning to the Home Screen."
            )),
        ),
        ("PayloadRemovalDisallowed", Value::Bool(false)),
        (
            "PayloadContent",
            Value::Array(vec![Value::Dict(root), Value::Dict(web_clip)]),
        ),
    ]);

    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n",
    );
    Value::Dict(profile).write(&mut out, 0);
    out.push_str("</plist>\n");
    out.into_bytes()
}

/// A reverse-DNS component: letters, digits and `-` only.
fn identifier_part(text: &str) -> String {
    let part: String = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    if part.is_empty() {
        "desktop".to_owned()
    } else {
        part
    }
}

/// A UUID derived from `seed`, formatted the way profiles carry them: the same profile
/// content always has the same UUIDs.
fn stable_uuid(seed: &str) -> String {
    let hash = blake3::hash(seed.as_bytes());
    let mut bytes: [u8; 16] = hash.as_bytes()[..16].try_into().expect("16 bytes");
    // Version 8 (custom), RFC 4122 variant.
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes)
        .hyphenated()
        .to_string()
        .to_uppercase()
}

struct Dict(Vec<(&'static str, Value)>);

enum Value {
    String(String),
    Integer(i64),
    Bool(bool),
    Data(Vec<u8>),
    Array(Vec<Value>),
    Dict(Dict),
}

fn s(text: &str) -> Value {
    Value::String(text.to_owned())
}

impl Value {
    fn write(&self, out: &mut String, depth: usize) {
        let pad = "\t".repeat(depth);
        match self {
            Value::String(text) => {
                out.push_str(&format!("{pad}<string>{}</string>\n", escape(text)))
            }
            Value::Integer(n) => out.push_str(&format!("{pad}<integer>{n}</integer>\n")),
            Value::Bool(true) => out.push_str(&format!("{pad}<true/>\n")),
            Value::Bool(false) => out.push_str(&format!("{pad}<false/>\n")),
            Value::Data(bytes) => {
                out.push_str(&format!("{pad}<data>\n"));
                let encoded = STANDARD.encode(bytes);
                for line in encoded.as_bytes().chunks(68) {
                    out.push_str(&pad);
                    out.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
                    out.push('\n');
                }
                out.push_str(&format!("{pad}</data>\n"));
            }
            Value::Array(items) => {
                out.push_str(&format!("{pad}<array>\n"));
                for item in items {
                    item.write(out, depth + 1);
                }
                out.push_str(&format!("{pad}</array>\n"));
            }
            Value::Dict(Dict(entries)) => {
                out.push_str(&format!("{pad}<dict>\n"));
                for (key, value) in entries {
                    out.push_str(&format!("{pad}\t<key>{}</key>\n", escape(key)));
                    value.write(out, depth + 1);
                }
                out.push_str(&format!("{pad}</dict>\n"));
            }
        }
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            // Not representable in XML 1.0.
            c if c.is_control() && !matches!(c, '\n' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ca_fingerprint: &str) -> String {
        String::from_utf8(mobileconfig(&MobileConfig {
            ca_der: &[0x30, 0x82, 0x01, 0x00],
            ca_fingerprint,
            desktop_id: "0123456789abcdef",
            web_clip_url: "https://desk-0123.local:53318/?a=1&b=<2>",
            icon_png: crate::web_ui::ICON_180,
        }))
        .unwrap()
    }

    #[test]
    fn the_profile_carries_the_root_and_the_icon() {
        let fp = "AB:CD:EF:01:23:45";
        let xml = sample(fp);
        assert!(xml.starts_with("<?xml"));
        for expected in [
            "<string>com.apple.security.root</string>",
            "<string>com.apple.webClip.managed</string>",
            "<string>Configuration</string>",
            "<string>Lightning (AB:CD:EF:01)</string>",
            "<string>dev.lightning.desktop.setup.0123456789abcdef</string>",
            // The root, base64.
            "MIIBAA==",
            // Escaped, not taken as markup.
            "https://desk-0123.local:53318/?a=1&amp;b=&lt;2&gt;",
        ] {
            assert!(xml.contains(expected), "{expected}");
        }
        // Balanced: every dict and array is closed.
        assert_eq!(
            xml.matches("<dict>").count(),
            xml.matches("</dict>").count()
        );
        assert_eq!(
            xml.matches("<array>").count(),
            xml.matches("</array>").count()
        );
    }

    #[test]
    fn the_same_desktop_and_root_give_the_same_identifiers() {
        assert_eq!(sample("AB:CD"), sample("AB:CD"));
        // A new root is a new profile version, under the same identifier.
        let (a, b) = (sample("AB:CD"), sample("EF:01"));
        assert_ne!(a, b);
        assert!(b.contains("<string>dev.lightning.desktop.setup.0123456789abcdef</string>"));
        assert!(stable_uuid("x").len() == 36 && stable_uuid("x") != stable_uuid("y"));
    }

    #[test]
    fn short_fingerprints_are_four_bytes() {
        assert_eq!(short_fingerprint("AA:BB:CC:DD:EE"), "AA:BB:CC:DD");
        assert_eq!(short_fingerprint("AA"), "AA");
    }
}
