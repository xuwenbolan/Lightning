//! Frozen samples of what 0.1.0 wrote: SQLite `payload_json` rows, tickets, device codes and
//! control messages. They must keep decoding, and for the types the frontend and other peers
//! read back, keep encoding to the same JSON.
//!
//! The files under `fixtures/baseline/` were produced by the 0.1.0 code and are never edited.
//! When a type gains a field, give it `#[serde(default)]` (and `skip_serializing_if` when the
//! default is "absent"), and these tests keep passing untouched.

use lightning_proto::{
    ChannelKind, ClipboardItem, ClipboardKind, ControlMessage, DeviceCode, DevicePlatform,
    LightningTicket, OutboxItem, ShareMode, ShareRecord, ShareStatus, TransferDirection,
    TransferProgressEvent, TransferState, TrustedDevice,
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/baseline/", $name))
    };
}

/// Decode a stored row and check that writing it back produces the same JSON.
fn roundtrip<T: DeserializeOwned + Serialize>(json: &str) -> T {
    let value: T = serde_json::from_str(json).expect("baseline row decodes");
    let written = serde_json::to_value(&value).unwrap();
    let original: Value = serde_json::from_str(json).unwrap();
    assert_eq!(written, original, "the stored shape changed");
    value
}

#[test]
fn trusted_device_rows() {
    let desktop: TrustedDevice = roundtrip(fixture!("trusted_device_desktop.json"));
    assert_eq!(desktop.name, "MacBook Pro");
    assert_eq!(desktop.platform, DevicePlatform::MacOs);
    assert!(desktop.iroh_node_id.is_some());
    assert!(desktop.auto_accept_files && !desktop.sync_clipboard);
    assert!(desktop.last_seen_at.is_some());

    // The bridge credentials are never part of the JSON; they live in their own columns.
    let phone: TrustedDevice = roundtrip(fixture!("trusted_device_phone.json"));
    assert_eq!(phone.platform, DevicePlatform::Android);
    assert!(phone.bridge_token_hash.is_none() && phone.bridge_key_hex.is_none());
    assert!(phone.sync_clipboard);
}

#[test]
fn share_rows() {
    let p2p: ShareRecord = roundtrip(fixture!("share_record_p2p.json"));
    assert_eq!(p2p.mode, ShareMode::P2pSeeding);
    assert_eq!(p2p.status, ShareStatus::Active);
    assert_eq!(p2p.policy.max_downloads, Some(3));
    assert!(p2p.policy.requires_password());
    assert_eq!(p2p.downloads, 1);

    // 0.1.0 left `password_hash` out of the JSON when there was none.
    let archive: ShareRecord = roundtrip(fixture!("share_record_openlist.json"));
    assert_eq!(archive.mode, ShareMode::OpenListArchive);
    assert_eq!(archive.status, ShareStatus::Expired);
    assert!(!archive.policy.requires_password());
    assert!(archive.remote_path.is_some());
}

#[test]
fn transfer_rows() {
    let done: TransferProgressEvent = roundtrip(fixture!("transfer_completed.json"));
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(done.channel, ChannelKind::LanDirect);
    assert!(done.local_path.is_some());

    let failed: TransferProgressEvent = roundtrip(fixture!("transfer_failed.json"));
    assert_eq!(failed.state, TransferState::Failed);
    assert!(failed.error.is_some());
    // Rows from before error codes existed have none.
    assert_eq!(failed.error_code, None);

    let connecting: TransferProgressEvent = roundtrip(fixture!("transfer_connecting.json"));
    assert_eq!(connecting.direction, TransferDirection::Receive);
    assert!(!connecting.state.is_terminal());
}

#[test]
fn clipboard_and_outbox_rows() {
    let clip: ClipboardItem = roundtrip(fixture!("clipboard_item.json"));
    assert_eq!(clip.kind, ClipboardKind::Text);
    assert_eq!(clip.text.as_deref(), Some("hello from the mac"));
    assert!(clip.pinned);

    let item: OutboxItem = roundtrip(fixture!("outbox_item.json"));
    assert_eq!(item.name, "album.zip");
    assert!(item.is_temp_archive);
    assert_eq!(item.downloads, 2);
}

#[test]
fn tickets_and_device_codes() {
    let uris: Vec<String> = serde_json::from_str(fixture!("ticket_uris.json")).unwrap();
    let expected: Vec<LightningTicket> = serde_json::from_str(fixture!("tickets.json")).unwrap();
    assert_eq!(uris.len(), 3);
    for (uri, ticket) in uris.iter().zip(&expected) {
        assert_eq!(&LightningTicket::decode_uri(uri).unwrap(), ticket);
        // Links this version hands out must stay readable by 0.1.0 receivers.
        assert_eq!(&ticket.encode_uri().unwrap(), uri);
    }
    assert!(matches!(expected[0], LightningTicket::P2p { .. }));
    assert!(matches!(expected[1], LightningTicket::OpenListE2ee { .. }));
    assert!(matches!(
        expected[2],
        LightningTicket::OpenListDirect { .. }
    ));

    let uri = fixture!("device_code_uri.txt").trim();
    let code = DeviceCode::decode_uri(uri).unwrap();
    assert_eq!(code.name, "MacBook Pro");
    assert_eq!(code.platform, DevicePlatform::MacOs);
    assert_eq!(code.encode_uri().unwrap(), uri);
}

#[test]
fn control_messages() {
    let raw: Vec<Value> = serde_json::from_str(fixture!("control_messages.json")).unwrap();
    assert_eq!(raw.len(), 9);
    for value in raw {
        let msg: ControlMessage = serde_json::from_value(value.clone()).expect("decodes");
        // What we send must stay readable by 0.1.0 peers.
        assert_eq!(serde_json::to_value(&msg).unwrap(), value);
    }
}

#[test]
fn rows_missing_optional_fields_still_decode() {
    let device: TrustedDevice = serde_json::from_str(
        r#"{"id":"10000000-0000-4000-8000-000000000001","name":"PC",
            "created_at":"2026-11-01T10:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(device.platform, DevicePlatform::Unknown);
    // A row that lost its toggles must not start accepting files or the clipboard.
    assert!(!device.auto_accept_files && !device.sync_clipboard);

    let share: ShareRecord = serde_json::from_str(
        r#"{"id":"10000000-0000-4000-8000-000000000003","mode":"p2p_instant",
            "control_scope":"lightning_enforced","name":"a.txt","status":"active",
            "share_uri":"lightning://v2/x","created_at":"2026-11-10T12:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(share.downloads, 0);
    assert!(share.policy.effective_max_downloads().is_none());

    let transfer: TransferProgressEvent = serde_json::from_str(
        r#"{"task_id":"10000000-0000-4000-8000-000000000005","direction":"send",
            "name":"a.txt","state":"completed","updated_at":"2026-11-12T09:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(transfer.channel, ChannelKind::Unknown);
    assert_eq!(transfer.total_bytes, 0);

    let ticket: LightningTicket = serde_json::from_str(
        r#"{"kind":"p2p","share_id":"10000000-0000-4000-8000-000000000003","blob_ticket":"b"}"#,
    )
    .unwrap();
    assert!(matches!(
        ticket,
        LightningTicket::P2p {
            requires_password: false,
            ..
        }
    ));
}

#[test]
fn values_from_a_newer_version_degrade_instead_of_failing() {
    // Unknown fields are ignored; unknown platform and channel names become `Unknown`.
    let device: TrustedDevice = serde_json::from_str(
        r#"{"id":"10000000-0000-4000-8000-000000000001","name":"Watch","platform":"watch_os",
            "iroh_node_id":null,"auto_accept_files":true,"sync_clipboard":true,
            "last_seen_at":null,"created_at":"2026-11-01T10:00:00Z","nickname":"wrist"}"#,
    )
    .unwrap();
    assert_eq!(device.platform, DevicePlatform::Unknown);
    assert!(device.auto_accept_files);

    let channel: ChannelKind = serde_json::from_str(r#""satellite""#).unwrap();
    assert_eq!(channel, ChannelKind::Unknown);
}

#[test]
fn transfer_event_builder_covers_the_lifecycle() {
    let started = TransferProgressEvent::started(TransferDirection::Receive, "a.bin");
    assert_eq!(started.state, TransferState::Connecting);
    assert_eq!((started.bytes_done, started.total_bytes), (0, 0));
    assert_eq!(started.channel, ChannelKind::Unknown);

    let done = started
        .clone()
        .on_channel(ChannelKind::Relay, Some(40))
        .with_local_path(Some("/dl/a.bin".into()))
        .completed_in(4_000, std::time::Duration::from_secs(2));
    assert_eq!(done.task_id, started.task_id);
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!((done.bytes_done, done.total_bytes), (4_000, 4_000));
    assert_eq!(done.speed_bps, 2_000);
    assert_eq!(done.rtt_ms, Some(40));

    // Too fast to measure: report the size rather than divide by zero.
    let instant = started
        .clone()
        .completed_in(4_000, std::time::Duration::ZERO);
    assert_eq!(instant.speed_bps, 4_000);

    let failed = started.failed("peer_unreachable", "timed out");
    assert_eq!(failed.state, TransferState::Failed);
    assert_eq!(failed.error_code.as_deref(), Some("peer_unreachable"));
    assert_eq!(failed.error.as_deref(), Some("timed out"));
    let json = serde_json::to_value(&failed).unwrap();
    assert_eq!(json["error_code"], "peer_unreachable");
}
