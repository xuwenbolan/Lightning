use super::*;
use crate::error::ErrorCode;
use lightning_proto::{
    ChannelKind, ControlMessage, DevicePlatform, IncomingState, OutgoingState, PairKind, ShareMode,
    SharePolicy,
};
use std::time::Duration;
use tempfile::tempdir;
use uuid::Uuid;

#[tokio::test]
async fn trusted_desktops_pair_push_files_and_report_presence() {
    let lookup = MemoryLookup::new();
    let (d1, d2, d3) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, d1.path(), "Mac").await;
    let pc = start_desktop(&lookup, d2.path(), "PC").await;
    let stranger = start_desktop(&lookup, d3.path(), "Stranger").await;

    // Mutual pairing through one invite; a device cannot pair with itself.
    let own = mac.create_invite(PairKind::Device).unwrap();
    assert!(mac.accept_invite(&own.uri).await.is_err());
    let (pc_on_mac, mac_on_pc) = pair_devices(&mac, &pc).await;
    assert_eq!(pc_on_mac.name, "PC");
    assert_eq!(mac_on_pc.name, "Mac");

    // Presence: the paired desktop answers a ping over a local path.
    let presence = mac.refresh_presence().await;
    assert_eq!(presence.len(), 1);
    assert!(presence[0].online);
    assert_eq!(presence[0].channel, ChannelKind::LanDirect);
    assert!(
        presence[0].on_lan,
        "clipboard sync is possible over loopback"
    );

    // Push: the PC downloads the offered share on its own.
    let src = d1.path().join("notes.txt");
    std::fs::write(&src, b"pushed to a trusted device").unwrap();
    mac.send_to_device(pc_on_mac.id, vec![src.clone()])
        .await
        .unwrap();
    let received = d2.path().join("dl").join("notes.txt");
    for _ in 0..100 {
        if received.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        std::fs::read(&received).unwrap(),
        b"pushed to a trusted device"
    );

    // An untrusted peer cannot push, even with a valid ticket of its own.
    let stray = d3.path().join("stray.txt");
    std::fs::write(&stray, b"x").unwrap();
    let stray_share = stranger
        .create_p2p_share(vec![stray], ShareMode::P2pInstant, SharePolicy::default())
        .await
        .unwrap();
    let offer = ControlMessage::OfferShare {
        ticket_uri: stray_share.share_uri.clone(),
        offer_id: Some(Uuid::new_v4()),
        sender: None,
        summary: None,
    };
    let reply = stranger
        .p2p()
        .send_control_to_node(&pc.node_id(), &offer)
        .await
        .unwrap();
    assert!(matches!(
        reply,
        ControlMessage::OfferResponse {
            accepted: false,
            ..
        }
    ));

    // A trusted peer cannot make us download from a third party.
    let reply = mac
        .p2p()
        .send_control_to_node(&pc.node_id(), &offer)
        .await
        .unwrap();
    assert!(matches!(
        reply,
        ControlMessage::OfferResponse {
            accepted: false,
            ..
        }
    ));

    // With auto-accept off, the push becomes a request on the PC instead of a refusal.
    assert!(pc.set_device_options(mac_on_pc.id, false, true).unwrap());
    let offer = mac.send_to_device(pc_on_mac.id, vec![src]).await.unwrap();
    assert_eq!(offer.state, OutgoingState::Waiting);
    let requests = pc.list_incoming_offers().unwrap();
    assert_eq!(requests[0].state, IncomingState::Pending);
    assert_eq!(requests[0].shown_name, "Mac");
    // Neither push is a link on the sender.
    assert!(mac.list_shares().unwrap().is_empty());

    for svc in [mac, pc, stranger] {
        svc.shutdown().await;
    }
}

/// The presence round snapshots the device list, waits for every ping (seconds when one desktop
/// is unreachable) and then records who answered. Options changed and devices removed during
/// that wait used to be written back from the snapshot.
#[tokio::test(flavor = "multi_thread")]
async fn device_changes_during_a_presence_refresh_are_not_undone() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..4).map(|_| tempdir().unwrap()).collect();
    let mac = start_desktop(&lookup, dirs[0].path(), "Mac").await;
    let pc = start_desktop(&lookup, dirs[1].path(), "PC").await;
    let laptop = start_desktop(&lookup, dirs[2].path(), "Laptop").await;
    let ghost = start_desktop(&lookup, dirs[3].path(), "Ghost").await;

    let (pc_on_mac, _) = pair_devices(&mac, &pc).await;
    let (laptop_on_mac, mac_on_laptop) = pair_devices(&mac, &laptop).await;
    let (ghost_on_mac, _) = pair_devices(&mac, &ghost).await;
    // Paired, then switched off: its address is still known, so a ping waits out the timeout.
    ghost.shutdown().await;

    let refresh = tokio::spawn({
        let mac = mac.clone();
        async move { mac.refresh_presence().await }
    });
    // Long enough for the two live desktops to answer, far short of the ghost's ping timeout.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        !refresh.is_finished(),
        "the refresh must still be waiting on the unreachable desktop for this test to mean anything"
    );

    let stored = mac
        .update_device_options(pc_on_mac.id, false, false)
        .unwrap();
    assert!(!stored.auto_accept_files && !stored.sync_clipboard);
    assert!(mac.remove_device(laptop_on_mac.id).unwrap());

    let presence = refresh.await.unwrap();

    let devices = mac.list_devices().unwrap();
    let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
    assert!(
        !names.contains(&"Laptop"),
        "removed device came back: {names:?}"
    );
    assert_eq!(devices.len(), 2);
    let pc_row = devices.iter().find(|d| d.id == pc_on_mac.id).unwrap();
    assert!(
        !pc_row.auto_accept_files && !pc_row.sync_clipboard,
        "options were reverted by the refresh"
    );
    // The refresh did do its job for the device that is still there.
    assert!(pc_row.last_seen_at.is_some());

    // Presence covers exactly the devices that still exist.
    assert_eq!(presence.len(), 2);
    assert!(presence.iter().all(|p| p.device_id != laptop_on_mac.id));
    let online = |id| presence.iter().find(|p| p.device_id == id).unwrap().online;
    assert!(online(pc_on_mac.id));
    assert!(!online(ghost_on_mac.id));
    assert!(mac
        .device_presence()
        .iter()
        .all(|p| p.device_id != laptop_on_mac.id));

    // And the removed device is really untrusted: it can no longer push files.
    let file = dirs[2].path().join("late.txt");
    std::fs::write(&file, b"too late").unwrap();
    let err = laptop
        .send_to_device(mac_on_laptop.id, vec![file])
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::DeviceNotTrusted);

    for svc in [mac, pc, laptop] {
        svc.shutdown().await;
    }
}

#[tokio::test]
async fn device_options_report_the_stored_row_or_that_the_device_is_gone() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let device = insert_desktop(&svc, "Mac", "node");

    let stored = svc.update_device_options(device.id, false, true).unwrap();
    assert_eq!(stored.id, device.id);
    assert!(!stored.auto_accept_files && stored.sync_clipboard);
    assert_eq!(svc.list_devices().unwrap(), vec![stored]);
    assert!(svc.set_device_options(device.id, true, true).unwrap());

    svc.remove_device(device.id).unwrap();
    let err = svc
        .update_device_options(device.id, true, true)
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::DeviceNotFound);
    assert!(!svc.set_device_options(device.id, true, true).unwrap());
    // Changing options never creates a device.
    assert!(svc.list_devices().unwrap().is_empty());
}

#[tokio::test]
async fn device_errors_carry_codes() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, d1.path(), "Mac").await;
    let pc = start_desktop(&lookup, d2.path(), "PC").await;
    let code = |err: anyhow::Error| ErrorCode::of(&err);

    // A share link in the invite field is not reported as a bad share link.
    let file = d1.path().join("a.txt");
    std::fs::write(&file, b"a").unwrap();
    let share = mac
        .create_p2p_share(
            vec![file.clone()],
            ShareMode::P2pInstant,
            SharePolicy::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        code(mac.accept_invite(&share.share_uri).await.unwrap_err()),
        ErrorCode::InvalidInvite
    );
    assert_eq!(
        code(mac.accept_invite("hello").await.unwrap_err()),
        ErrorCode::InvalidInvite
    );
    let own = mac.create_invite(PairKind::Device).unwrap();
    assert_eq!(
        code(mac.accept_invite(&own.uri).await.unwrap_err()),
        ErrorCode::OwnDeviceCode
    );
    assert_eq!(
        code(mac.inspect_invite(&own.uri).unwrap_err()),
        ErrorCode::OwnDeviceCode
    );

    // Sending: unknown device, a phone, a desktop that does not trust us, one that refuses.
    let unknown = mac.send_to_device(Uuid::new_v4(), vec![file.clone()]).await;
    assert_eq!(code(unknown.unwrap_err()), ErrorCode::DeviceNotFound);

    let phone = pair_phone(&mac, "Phone", DevicePlatform::Android).await;
    let to_phone = mac
        .send_to_device(phone.device.id, vec![file.clone()])
        .await;
    assert_eq!(code(to_phone.unwrap_err()), ErrorCode::DeviceKindMismatch);
    let to_desktop_queue = mac
        .queue_for_phone(Uuid::new_v4(), vec![file.clone()])
        .await;
    assert_eq!(
        code(to_desktop_queue.unwrap_err()),
        ErrorCode::DeviceNotFound
    );

    // Invites never leave a pairing one-sided; a removal on the other side does.
    let pc_on_mac = insert_desktop(&mac, "PC", &pc.node_id());
    let one_way = mac.send_to_device(pc_on_mac.id, vec![file.clone()]).await;
    assert_eq!(code(one_way.unwrap_err()), ErrorCode::DeviceNotTrusted);

    // A desktop nobody can find an address for: the send waits for it.
    let nowhere = insert_desktop(&mac, "Nowhere", &SecretKey::generate().public().to_string());
    let offline = mac.send_to_device(nowhere.id, vec![file]).await.unwrap();
    assert_eq!(offline.state, OutgoingState::Queued);
    assert_eq!(offline.attempts, 1);

    for svc in [mac, pc] {
        svc.shutdown().await;
    }
}

/// A sign of life is only a timestamp. When it cannot be written (a full disk, a read-only
/// volume) the device is still paired: a phone must not be turned away as unknown, and a
/// trusted desktop must not vanish from presence.
#[tokio::test]
async fn a_database_that_cannot_be_written_does_not_unpair_devices() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let db_path = d1.path().join("lightning.db");
    let mac = start_desktop_with(
        &lookup,
        d1.path(),
        "Mac",
        StateDb::open(&db_path).unwrap(),
        StoreConfig::InMemory,
    )
    .await
    .unwrap();
    let pc = start_desktop(&lookup, d2.path(), "PC").await;
    let (pc_on_mac, _) = pair_devices(&mac, &pc).await;
    let phone = pair_phone(&mac, "Phone", DevicePlatform::Android).await;

    // From here on every update of a device row fails; reading still works.
    rusqlite::Connection::open(&db_path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_device_updates BEFORE UPDATE ON trusted_devices
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
    assert!(
        mac.update_device_options(phone.device.id, false, false)
            .is_err(),
        "device rows must be unwritable for this test to mean anything"
    );

    let signed_in = mac
        .state
        .authenticate_bridge_token(&phone.token)
        .expect("the phone is still paired");
    assert_eq!(signed_in.id, phone.device.id);
    // The row is returned as stored, bridge key included: signed requests keep working.
    assert!(signed_in.bridge_key_hex.is_some());
    assert_eq!(signed_in.last_seen_at, phone.device.last_seen_at);

    let presence = mac.refresh_presence().await;
    let pc_presence = presence.iter().find(|p| p.device_id == pc_on_mac.id);
    assert!(pc_presence.is_some_and(|p| p.online));

    // Removal is still final: the token dies with the pairing.
    assert!(mac.remove_device(phone.device.id).unwrap());
    assert!(mac.state.authenticate_bridge_token(&phone.token).is_none());
    assert!(mac
        .state
        .mark_device_seen(phone.device.id, chrono::Utc::now())
        .is_none());

    for svc in [mac, pc] {
        svc.shutdown().await;
    }
}
