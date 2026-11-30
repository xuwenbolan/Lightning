//! Compact links (`lightning://v3/`) as the first version that wrote them (0.1.0) encoded
//! them, before relays had ids. They must keep decoding to the same ticket, whatever later
//! versions write, and what this version writes must still be readable by 0.1.0.

use lightning_proto::{CompactShareTicket, LightningTicket};
use uuid::Uuid;

/// A folder without a relay hint.
const NO_RELAY: &str = "lightning://v3/aearencwpcnlytppqerukz4jvpg67j5hu6t2pj5hu6t2pj5hu6t2pj5hu6t2pj5hu6t2pj5hu6t2pj5hhq6dypb4hq6dypb4hq6dypb4hq6dypb4hq6dypb4hq6dypb4hq6a";
/// A password-protected file, n0's EU relay by its region label.
const N0_LABEL: &str = "lightning://v3/aedbencwpcnlytppqerukz4jvpg67j5hu6t2pj5hu6t2pj5hu6t2pj5hu6t2pj5hu6t2pj5hu6t2pj5hhq6dypb4hq6dypb4hq6dypb4hq6dypb4hq6dypb4hq6dypb4hq6amzlvmmys2mi";
/// A folder with a relay of its own, spelled out.
const OWN_RELAY: &str = "lightning://v3/aeerencwpcnlytppqerukz4jvpg67j5hu6t2pj5hu6t2pj5hu6t2pj5hu6t2pj5hu6t2pj5hu6t2pj5hhq6dypb4hq6dypb4hq6dypb4hq6dypb4hq6dypb4hq6dypb4hq6bu2duoryhgorpf5zgk3dbpexgk6dbnvygyzjomnxw2ly";

fn ticket(relay_url: Option<&str>, is_dir: bool, requires_password: bool) -> CompactShareTicket {
    CompactShareTicket {
        share_id: Uuid::from_u128(0x1234_5678_9abc_4def_8123_4567_89ab_cdef),
        node_id: [0xa7; 32],
        root_hash: [0x3c; 32],
        relay_url: relay_url.map(String::from),
        is_dir,
        requires_password,
    }
}

#[test]
fn compact_links_of_the_first_format_still_decode() {
    for (uri, expected) in [
        (NO_RELAY, ticket(None, true, false)),
        (
            N0_LABEL,
            ticket(Some("https://euc1-1.relay.n0.iroh.link./"), false, true),
        ),
        (
            OWN_RELAY,
            ticket(Some("https://relay.example.com/"), true, false),
        ),
    ] {
        assert_eq!(
            LightningTicket::decode_uri(uri).unwrap(),
            LightningTicket::P2pCompact(expected),
            "{uri}"
        );
    }
}

#[test]
fn links_are_written_as_the_first_format_wrote_them() {
    // 0.1.0 refuses a relay id as malformed, so nothing it could read is written with one:
    // n0's relays, the hint on almost every link, keep their region label.
    assert_eq!(ticket(None, true, false).encode_uri().unwrap(), NO_RELAY);
    assert_eq!(
        ticket(Some("https://euc1-1.relay.n0.iroh.link./"), false, true)
            .encode_uri()
            .unwrap(),
        N0_LABEL
    );
    assert_eq!(
        ticket(Some("https://relay.example.com/"), true, false)
            .encode_uri()
            .unwrap(),
        OWN_RELAY
    );
}
