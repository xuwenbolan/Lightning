//! Cloud links (`LightningTicket::Cloud`) are v3 links of their own payload format (2), so
//! that 0.1.0, which reads only format 1, says such a link was made by a newer version
//! (`TicketError::UnsupportedVersion`, error code `unsupported_ticket`) instead of calling
//! it damaged. `fixtures/cloud/v3_e2ee_link.txt` is a link as this version writes it; it
//! must keep decoding to the same ticket.

use lightning_proto::{CloudSource, LightningTicket, TicketError};
use uuid::Uuid;

const FIXTURE: &str = include_str!("fixtures/cloud/v3_e2ee_link.txt");

fn ticket() -> LightningTicket {
    LightningTicket::Cloud {
        share_id: Uuid::from_u128(0x1234_5678_9abc_4def_8123_4567_89ab_cdef),
        file_name: "photos.zip".into(),
        is_zip: true,
        total_bytes: 3 << 30,
        source: CloudSource::Link {
            parts: vec![
                "https://files.example.com/d/lightning/12345678/part-00000?sign=abc".into(),
                "https://files.example.com/d/lightning/12345678/part-00001?sign=def".into(),
            ],
            expires_at: None,
            remote_path: Some("/lightning/12345678-9abc-4def-8123-456789abcdef.lna".into()),
        },
        key_b64: Some("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".into()),
    }
}

/// The base32 payload of a v3 link, as 0.1.0 reads it (lowercase RFC 4648, no padding).
fn payload_bytes(uri: &str) -> Vec<u8> {
    let payload = uri
        .trim()
        .strip_prefix("lightning://v3/")
        .expect("a v3 link");
    let mut out = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0);
    for c in payload.bytes() {
        let value = match c {
            b'a'..=b'z' => c - b'a',
            b'2'..=b'7' => c - b'2' + 26,
            _ => panic!("not base32: {c}"),
        };
        buffer = (buffer << 5) | u32::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    out
}

#[test]
fn a_cloud_link_is_a_v3_link_of_the_cloud_format() {
    let uri = ticket().encode_uri().unwrap();
    assert_eq!(uri, FIXTURE.trim());
    // 0.1.0 reads format 1 only and rejects every other first byte as "newer" before
    // looking further (`CompactShareTicket::decode_payload`).
    assert_eq!(payload_bytes(&uri)[0], 2);
    assert_eq!(LightningTicket::decode_uri(&uri).unwrap(), ticket());
    assert_eq!(
        LightningTicket::find_in_text(&format!("here: {uri} (big)")).unwrap(),
        ticket()
    );
}

#[test]
fn a_cloud_link_of_this_version_keeps_decoding() {
    assert_eq!(LightningTicket::decode_uri(FIXTURE).unwrap(), ticket());
}

#[test]
fn a_cut_cloud_link_is_damaged() {
    let uri = FIXTURE.trim();
    let cut = &uri[..uri.len() - 40];
    assert!(matches!(
        LightningTicket::decode_uri(cut),
        Err(TicketError::Malformed)
    ));
}

#[test]
fn a_cloud_ticket_a_later_version_extended_is_from_a_newer_version() {
    // A source this version does not know: the format is ours, the content newer.
    let json = br#"{"kind":"cloud","share_id":"12345678-9abc-4def-8123-456789abcdef","source":{"via":"relay_drop","id":"x"}}"#;
    let mut bytes = vec![2u8];
    bytes.extend_from_slice(json);
    let uri = format!("lightning://v3/{}", base32(&bytes));
    assert!(matches!(
        LightningTicket::decode_uri(&uri),
        Err(TicketError::UnsupportedVersion)
    ));
}

#[test]
fn a_cloud_ticket_written_as_v2_json_is_still_read() {
    // Development builds of 0.2.0 wrote cloud tickets as v2 JSON.
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    let uri = format!(
        "lightning://v2/{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&ticket()).unwrap())
    );
    assert_eq!(LightningTicket::decode_uri(&uri).unwrap(), ticket());
}

fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::new();
    let (mut buffer, mut bits) = (0u32, 0);
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}
