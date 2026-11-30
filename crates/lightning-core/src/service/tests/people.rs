//! People and invites against whole services: pairing through one-time invites, contacts
//! suggested by link transfers, and the wall between contacts and trusted devices.

use super::*;
use crate::error::ErrorCode;
use lightning_net::{ControlError, NetError};
use lightning_proto::{
    refusal, ClipboardItem, ClipboardKind, ContactOrigin, ContactState, ControlMessage, DeviceCode,
    DevicePlatform, InviteCode, PairKind, PairedPeer, PeerInfo, ShareMode, SharePolicy,
};
use std::time::Duration;
use tempfile::tempdir;
use uuid::Uuid;

/// Poll until `done` holds, for at most a few seconds.
async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting until {what}");
}

/// Wait until `sender` has seen `count` of its downloads through to delivery. A delivery is
/// recorded (and any suggestion made from it) before its row says completed.
async fn delivered(sender: &LightningService, count: usize) {
    eventually("the sender has seen the downloads delivered", || {
        sender
            .list_transfers(100)
            .unwrap()
            .iter()
            .filter(|row| {
                row.direction == lightning_proto::TransferDirection::Send
                    && row.state == lightning_proto::TransferState::Completed
            })
            .count()
            >= count
    })
    .await;
}

fn code(err: &anyhow::Error) -> ErrorCode {
    ErrorCode::of(err)
}

/// Whether `from` gets a `Pong` from `to`.
async fn ping(from: &LightningService, to: &LightningService) -> Result<(), NetError> {
    from.p2p()
        .ping_node(&to.node_id(), Duration::from_secs(5))
        .await
        .map(|_| ())
}

fn not_paired(result: Result<(), NetError>) -> bool {
    matches!(result, Err(NetError::Other(err))
        if matches!(err.downcast_ref::<ControlError>(), Some(ControlError::NotPaired)))
}

fn pair_request(invite_id: Uuid, secret: &str, kind: PairKind) -> ControlMessage {
    ControlMessage::PairRequest {
        invite_id,
        secret: secret.into(),
        kind,
        peer: Some(PeerInfo {
            name: "Mallory".into(),
            platform: DevicePlatform::Linux,
        }),
    }
}

fn pair_refusal_code(reply: &ControlMessage) -> Option<&str> {
    match reply {
        ControlMessage::PairResponse {
            ok: false, code, ..
        } => code.as_deref(),
        _ => None,
    }
}

async fn share_text(svc: &LightningService, dir: &std::path::Path, text: &str) -> String {
    let file = dir.join(format!("note-{}.txt", Uuid::new_v4()));
    std::fs::write(&file, text).unwrap();
    svc.create_p2p_share(vec![file], ShareMode::P2pSeeding, SharePolicy::default())
        .await
        .unwrap()
        .share_uri
}

fn set_identity(svc: &LightningService, display_name: Option<&str>, share: bool) {
    let mut cfg = svc.config();
    cfg.display_name = display_name.map(String::from);
    cfg.privacy.share_identity = share;
    svc.update_config(cfg).unwrap();
}

#[tokio::test]
async fn a_device_invite_pairs_both_sides_once() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..3).map(|_| tempdir().unwrap()).collect();
    let mac = start_desktop(&lookup, dirs[0].path(), "Mac").await;
    let pc = start_desktop(&lookup, dirs[1].path(), "PC").await;
    let laptop = start_desktop(&lookup, dirs[2].path(), "Laptop").await;
    let mut mac_events = mac.subscribe();

    // Before an invite, nobody can get in: there is nothing to present a secret for.
    let reply = pc
        .p2p()
        .send_control_to_node(
            &mac.node_id(),
            &pair_request(Uuid::new_v4(), "00", PairKind::Device),
        )
        .await
        .unwrap();
    assert_eq!(pair_refusal_code(&reply), Some(refusal::INVITE_EXPIRED));
    assert!(mac.list_devices().unwrap().is_empty());
    // And without being paired, a ping tells nothing.
    assert!(not_paired(ping(&pc, &mac).await));

    let invite = mac.create_invite(PairKind::Device).unwrap();
    assert!(invite.qr_svg.contains("<svg"));
    let details = pc.inspect_invite(&invite.uri).unwrap();
    assert_eq!(details.kind, PairKind::Device);
    assert_eq!(details.name.as_deref(), Some("Mac"));
    assert_eq!(details.node_id, mac.node_id());
    assert!(!details.expired && details.known_as.is_none());
    // Looking at an invite does nothing.
    assert!(mac.list_devices().unwrap().is_empty());

    // Pasted with the message it was sent in, broken over two lines by a chat app.
    let (head, tail) = invite.uri.split_at(40);
    let pasted = format!("Here is my invite:\n{head}\n{tail}\n(valid 10 min)");
    assert_eq!(pc.inspect_invite(&pasted).unwrap().node_id, mac.node_id());
    let PairedPeer::Device(mac_on_pc) = pc.accept_invite(&pasted).await.unwrap() else {
        panic!("a device invite pairs a device");
    };
    assert_eq!(mac_on_pc.name, "Mac");
    assert_eq!(
        mac_on_pc.iroh_node_id.as_deref(),
        Some(mac.node_id().as_str())
    );
    let pc_on_mac = mac.list_devices().unwrap();
    assert_eq!(pc_on_mac.len(), 1);
    assert_eq!(pc_on_mac[0].name, "PC");
    assert_eq!(
        pc_on_mac[0].iroh_node_id.as_deref(),
        Some(pc.node_id().as_str())
    );
    let accepted = loop {
        if let AppEvent::InviteAccepted { invite_id, peer } = mac_events.recv().await.unwrap() {
            break (invite_id, peer);
        }
    };
    assert_eq!(accepted.0, invite.id);
    assert!(matches!(accepted.1, PairedPeer::Device(ref d) if d.id == pc_on_mac[0].id));

    // Mutual: each answers the other's pings, and each shows the other online.
    ping(&pc, &mac).await.unwrap();
    ping(&mac, &pc).await.unwrap();
    assert!(mac.refresh_presence().await[0].online);
    assert!(pc.refresh_presence().await[0].online);
    assert!(matches!(
        pc.inspect_invite(&invite.uri).unwrap().known_as,
        Some(PairedPeer::Device(_))
    ));

    // The joiner may ask again (its answer could have been lost); nothing is duplicated.
    pc.accept_invite(&invite.uri).await.unwrap();
    assert_eq!(mac.list_devices().unwrap().len(), 1);
    assert_eq!(pc.list_devices().unwrap().len(), 1);

    // Anyone else who got hold of the code is too late, and nothing is stored on either side.
    let err = laptop.accept_invite(&invite.uri).await.unwrap_err();
    assert_eq!(code(&err), ErrorCode::InviteExpired);
    assert!(laptop.list_devices().unwrap().is_empty());
    assert_eq!(mac.list_devices().unwrap().len(), 1);

    // A withdrawn invite is dead too.
    let withdrawn = mac.create_invite(PairKind::Device).unwrap();
    assert!(mac.cancel_invite(withdrawn.id));
    let err = laptop.accept_invite(&withdrawn.uri).await.unwrap_err();
    assert_eq!(code(&err), ErrorCode::InviteExpired);

    // Removed on one side: the other sees it answer, and that it is no longer trusted back.
    pc.remove_device(mac_on_pc.id).unwrap();
    let presence = mac.refresh_presence().await;
    assert!(!presence[0].online && presence[0].not_trusted_back);

    for svc in [mac, pc, laptop] {
        svc.shutdown().await;
    }
}

#[tokio::test]
async fn five_wrong_secrets_kill_the_invite_and_store_nothing() {
    let lookup = MemoryLookup::new();
    let (d1, d2, d3) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, d1.path(), "Mac").await;
    let pc = start_desktop(&lookup, d2.path(), "PC").await;
    let guesser = start_desktop(&lookup, d3.path(), "Guesser").await;

    let invite = mac.create_invite(PairKind::Device).unwrap();
    let other = mac.create_invite(PairKind::Person).unwrap();
    let real = InviteCode::decode_uri(&invite.uri).unwrap();
    assert_eq!(real.invite_id, invite.id);
    assert_eq!(real.secret.len(), 32, "128 bits, hex");
    let mut wrong = real.secret.clone().into_bytes();
    wrong[0] = if wrong[0] == b'0' { b'1' } else { b'0' };
    let wrong = String::from_utf8(wrong).unwrap();
    let guess = |invite_id| {
        let request = pair_request(invite_id, &wrong, PairKind::Device);
        let (guesser, mac) = (&guesser, &mac);
        async move {
            let reply = guesser
                .p2p()
                .send_control_to_node(&mac.node_id(), &request)
                .await
                .unwrap();
            assert_eq!(pair_refusal_code(&reply), Some(refusal::INVITE_EXPIRED));
        }
    };
    // Someone who knows this node id but has no code wears down nothing.
    for _ in 0..10 {
        guess(Uuid::new_v4()).await;
    }
    for _ in 0..5 {
        guess(invite.id).await;
    }
    assert!(mac.list_devices().unwrap().is_empty());
    assert!(mac.list_contacts().unwrap().is_empty());

    let err = pc.accept_invite(&invite.uri).await.unwrap_err();
    assert_eq!(code(&err), ErrorCode::InviteExpired);
    assert!(mac.list_devices().unwrap().is_empty());
    assert!(pc.list_devices().unwrap().is_empty());
    // The guesses at one invite left the other alone.
    assert!(matches!(
        pc.accept_invite(&other.uri).await.unwrap(),
        PairedPeer::Person(_)
    ));

    for svc in [mac, pc, guesser] {
        svc.shutdown().await;
    }
}

#[tokio::test]
async fn invites_that_cannot_work_say_why() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let pc = start_desktop(&lookup, dir.path(), "PC").await;
    let someone = SecretKey::generate().public().to_string();
    let invite = |expires_at| InviteCode {
        node_id: someone.clone(),
        invite_id: Uuid::new_v4(),
        name: Some("Mac".into()),
        platform: DevicePlatform::MacOs,
        kind: PairKind::Device,
        secret: "00".repeat(16),
        expires_at,
    };

    // The 0.1.0 way of pairing: not accepted, and the error says what to do instead.
    let old = DeviceCode {
        node_id: someone.clone(),
        name: "Mac".into(),
        platform: DevicePlatform::MacOs,
    }
    .encode_uri()
    .unwrap();
    let err = pc.accept_invite(&old).await.unwrap_err();
    assert_eq!(code(&err), ErrorCode::OldDeviceCode);
    assert_eq!(
        code(
            &pc.inspect_invite(&format!("my code: {old} thanks"))
                .unwrap_err()
        ),
        ErrorCode::OldDeviceCode
    );
    assert!(err.to_string().contains("invite"), "{err}");
    assert_eq!(
        code(&pc.inspect_invite(&old).unwrap_err()),
        ErrorCode::OldDeviceCode
    );
    assert!(pc.list_devices().unwrap().is_empty());

    // Expired by the clock: known before dialling anyone.
    let stale = invite(chrono::Utc::now() - chrono::TimeDelta::hours(1))
        .encode_uri()
        .unwrap();
    assert!(pc.inspect_invite(&stale).unwrap().expired);
    assert_eq!(
        code(&pc.accept_invite(&stale).await.unwrap_err()),
        ErrorCode::InviteExpired
    );

    // The inviter is not running.
    let fresh = invite(chrono::Utc::now() + chrono::TimeDelta::minutes(10))
        .encode_uri()
        .unwrap();
    let err = pc.accept_invite(&fresh).await.unwrap_err();
    assert_eq!(code(&err), ErrorCode::PeerUnreachable);
    assert!(err.to_string().contains("open Lightning"), "{err}");

    // Damaged, or not a node id at all.
    let damaged = InviteCode {
        node_id: "not a key".into(),
        ..invite(chrono::Utc::now())
    }
    .encode_uri()
    .unwrap();
    assert_eq!(
        code(&pc.accept_invite(&damaged).await.unwrap_err()),
        ErrorCode::InvalidInvite
    );
    assert!(pc.list_devices().unwrap().is_empty());
    assert!(pc.list_contacts().unwrap().is_empty());

    pc.shutdown().await;
}

#[tokio::test]
async fn a_person_invite_makes_a_contact_and_never_a_trusted_device() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..3).map(|_| tempdir().unwrap()).collect();
    let anna = start_desktop(&lookup, dirs[0].path(), "Anna-PC").await;
    let bob = start_desktop(&lookup, dirs[1].path(), "Bob-Mac").await;
    let stranger = start_desktop(&lookup, dirs[2].path(), "Stranger").await;
    set_identity(&anna, Some("Anna"), true);
    let mut anna_events = anna.subscribe();

    let invite = anna.create_invite(PairKind::Person).unwrap();
    let PairedPeer::Person(anna_on_bob) = bob.accept_invite(&invite.uri).await.unwrap() else {
        panic!("a person invite adds a person");
    };
    assert_eq!(anna_on_bob.name, "Anna");
    assert_eq!(anna_on_bob.state, ContactState::Accepted);
    assert_eq!(anna_on_bob.origin, ContactOrigin::Invite);
    assert!(!anna_on_bob.auto_accept);
    let bob_on_anna = anna.list_contacts().unwrap();
    assert_eq!(bob_on_anna.len(), 1);
    assert_eq!(bob_on_anna[0].name, "Bob-Mac");
    assert_eq!(bob_on_anna[0].state, ContactState::Accepted);
    let contacts = loop {
        if let AppEvent::ContactsUpdated { contacts } = anna_events.recv().await.unwrap() {
            break contacts;
        }
    };
    assert_eq!(contacts, bob_on_anna);
    // No devices came of it on either side.
    assert!(anna.list_devices().unwrap().is_empty());
    assert!(bob.list_devices().unwrap().is_empty());

    // Not trusted: not by the control channel, not at the data layer, not for any share.
    let bob_node = bob.node_id();
    assert!(!anna.state.is_trusted_node(&bob_node));
    let share = anna
        .create_p2p_share(
            vec![{
                let f = dirs[0].path().join("a.txt");
                std::fs::write(&f, b"a").unwrap();
                f
            }],
            ShareMode::P2pSeeding,
            SharePolicy::default(),
        )
        .await
        .unwrap();
    assert!(!anna.state.authorizer.is_peer_allowed_connect(&bob_node));
    assert!(!anna
        .state
        .authorizer
        .is_hash_authorized_str(&bob_node, share.blob_hash.as_deref().unwrap()));

    // No clipboard: a push from a contact is refused and lands nowhere, ephemeral or not.
    for ephemeral in [false, true] {
        let push = ControlMessage::ClipboardPush {
            item: ClipboardItem {
                id: Uuid::new_v4(),
                kind: ClipboardKind::Text,
                content_hash: "h".into(),
                text: Some("from a contact".into()),
                image_b64: None,
                file_name: None,
                size_bytes: 14,
                source_device_id: "bob".into(),
                source_device_name: "Bob".into(),
                pinned: false,
                created_at: chrono::Utc::now(),
            },
            ephemeral,
        };
        let reply = bob
            .p2p()
            .send_control_to_node(&anna.node_id(), &push)
            .await
            .unwrap();
        assert!(matches!(
            reply,
            ControlMessage::AuthorizeResponse { allowed: false, .. }
        ));
    }
    assert!(anna.list_clipboard(10).unwrap().is_empty());
    assert_eq!(anna.state.clipboard.system.detached_text(), None);

    // Accepted contacts answer each other's pings; a stranger still gets nothing.
    ping(&bob, &anna).await.unwrap();
    ping(&anna, &bob).await.unwrap();
    assert!(not_paired(ping(&stranger, &anna).await));

    // Paired as a device later on: the contact rows give way on both sides.
    let devices = anna.create_invite(PairKind::Device).unwrap();
    bob.accept_invite(&devices.uri).await.unwrap();
    assert!(anna.list_contacts().unwrap().is_empty());
    assert!(bob.list_contacts().unwrap().is_empty());
    assert!(anna.state.is_trusted_node(&bob_node));
    // A person invite between devices leaves them devices.
    let person = anna.create_invite(PairKind::Person).unwrap();
    assert!(matches!(
        bob.accept_invite(&person.uri).await.unwrap(),
        PairedPeer::Device(_)
    ));
    assert!(anna.list_contacts().unwrap().is_empty());
    assert_eq!(anna.list_devices().unwrap().len(), 1);

    for svc in [anna, bob, stranger] {
        svc.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_download_suggests_each_side_to_the_other() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let alice = start_desktop(&lookup, d1.path(), "Alice-PC").await;
    let bob = start_desktop(&lookup, d2.path(), "Bob-Mac").await;
    set_identity(&alice, Some("  Alice\u{202E}gpj.exe  "), true);

    let link = share_text(&alice, d1.path(), "hello").await;
    bob.receive_ticket(&link, None, None).await.unwrap();

    // The receiver remembers the sender, under the (cleaned) name it gave.
    let on_bob = bob.list_contacts().unwrap();
    assert_eq!(on_bob.len(), 1);
    let alice_on_bob = on_bob[0].clone();
    assert_eq!(alice_on_bob.node_id, alice.node_id());
    assert_eq!(alice_on_bob.name, "Alicegpj.exe");
    assert_eq!(alice_on_bob.state, ContactState::Suggested);
    assert_eq!(alice_on_bob.origin, ContactOrigin::ReceivedFrom);
    assert!(alice_on_bob.last_transfer_at.is_some());

    // The sender remembers the receiver once the download was delivered.
    eventually("the sender suggests the receiver", || {
        alice.list_contacts().unwrap().len() == 1
    })
    .await;
    let bob_on_alice = alice.list_contacts().unwrap()[0].clone();
    assert_eq!(bob_on_alice.node_id, bob.node_id());
    assert_eq!(bob_on_alice.name, "Bob-Mac");
    assert_eq!(bob_on_alice.origin, ContactOrigin::SentTo);

    // A suggestion is not someone the user added: no pongs for it yet.
    assert!(not_paired(ping(&bob, &alice).await));
    let added = alice.add_contact(bob_on_alice.id).unwrap();
    assert_eq!(added.state, ContactState::Accepted);
    ping(&bob, &alice).await.unwrap();

    // A rename sticks when the other side later calls itself something else.
    bob.rename_contact(alice_on_bob.id, "Ali\u{0007}ce")
        .unwrap();
    assert_eq!(
        code(
            &bob.rename_contact(alice_on_bob.id, " \u{200B} ")
                .unwrap_err()
        ),
        ErrorCode::InvalidInput
    );
    set_identity(&alice, Some("Alice L."), true);
    let link = share_text(&alice, d1.path(), "again").await;
    bob.receive_ticket(&link, None, None).await.unwrap();
    let again = bob.list_contacts().unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].name, "Alice");
    assert_eq!(again[0].asserted_name.as_deref(), Some("Alice L."));
    let stored = bob.set_contact_auto_accept(alice_on_bob.id, true).unwrap();
    assert!(stored.auto_accept);

    // The sender's side moved up with the second delivery.
    eventually("the second delivery is recorded", || {
        alice.list_contacts().unwrap()[0].last_transfer_at != added.last_transfer_at
    })
    .await;
    let before_block = alice.list_contacts().unwrap()[0].last_transfer_at;

    // Blocked: the next download is refused, pings go unanswered, and nothing is updated.
    alice.block_contact(bob_on_alice.id).unwrap();
    let link = share_text(&alice, d1.path(), "not for bob").await;
    assert!(bob.receive_ticket(&link, None, None).await.is_err());
    assert!(not_paired(ping(&bob, &alice).await));
    let blocked = alice.list_contacts().unwrap();
    assert_eq!(blocked[0].state, ContactState::Blocked);
    assert_eq!(blocked[0].last_transfer_at, before_block);

    // Removed: a stranger again.
    assert!(alice.remove_contact(bob_on_alice.id).unwrap());
    assert!(!alice.remove_contact(bob_on_alice.id).unwrap());
    assert!(alice.list_contacts().unwrap().is_empty());
    assert_eq!(
        code(&alice.add_contact(bob_on_alice.id).unwrap_err()),
        ErrorCode::ContactNotFound
    );

    for svc in [alice, bob] {
        svc.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn identity_stays_home_when_not_shared_and_devices_are_never_suggested() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..3).map(|_| tempdir().unwrap()).collect();
    let carol = start_desktop(&lookup, dirs[0].path(), "Carol-PC").await;
    let dave = start_desktop(&lookup, dirs[1].path(), "Dave-PC").await;
    let pc = start_desktop(&lookup, dirs[2].path(), "PC").await;
    set_identity(&carol, Some("Carol"), false);

    // Carol shares nothing about herself: her links carry no name, and her requests neither.
    let reply = carol
        .state
        .authorize_share_from(&dave.node_id(), Uuid::new_v4(), None, None)
        .await;
    assert!(matches!(
        reply,
        ControlMessage::AuthorizeResponse {
            allowed: false,
            sender: None,
            ..
        }
    ));
    let carols = share_text(&carol, dirs[0].path(), "from carol").await;
    dave.receive_ticket(&carols, None, None).await.unwrap();
    let daves = share_text(&dave, dirs[1].path(), "from dave").await;
    carol.receive_ticket(&daves, None, None).await.unwrap();

    // Dave cannot suggest her: he never learnt a name. She can suggest him.
    delivered(&dave, 1).await;
    assert!(dave.list_contacts().unwrap().is_empty());
    let on_carol = carol.list_contacts().unwrap();
    assert_eq!(on_carol.len(), 1);
    assert_eq!(on_carol[0].name, "Dave-PC");
    assert_eq!(carol.config().display_name.as_deref(), Some("Carol"));

    // Downloads between one's own devices make no contacts.
    pair_devices(&dave, &pc).await;
    let link = share_text(&dave, dirs[1].path(), "to my pc").await;
    pc.receive_ticket(&link, None, None).await.unwrap();
    delivered(&dave, 2).await;
    assert!(pc.list_contacts().unwrap().is_empty());
    assert!(dave.list_contacts().unwrap().is_empty());

    for svc in [carol, dave, pc] {
        svc.shutdown().await;
    }
}

/// A joiner whose first request is slow may ask again before the first is stored. Both must
/// come out paired, once, and the invite must stay used: a repeat that lost the race to store
/// the row used to hand the invite back to anyone else holding the code.
#[tokio::test(flavor = "multi_thread")]
async fn a_joiner_asking_twice_at_once_is_paired_once_and_the_invite_stays_used() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, d1.path(), "Mac").await;
    let laptop = start_desktop(&lookup, d2.path(), "Laptop").await;

    for _ in 0..20 {
        let invite = mac.create_invite(PairKind::Device).unwrap();
        let parsed = InviteCode::decode_uri(&invite.uri).unwrap();
        let joiner = SecretKey::generate().public().to_string();
        let start = Arc::new(std::sync::Barrier::new(2));
        let racers: Vec<_> = (0..2)
            .map(|_| {
                let (state, start, joiner) = (mac.state.clone(), start.clone(), joiner.clone());
                let (id, secret) = (parsed.invite_id, parsed.secret.clone());
                std::thread::spawn(move || {
                    start.wait();
                    state.answer_pair_request(&joiner, id, &secret, PairKind::Device, None)
                })
            })
            .collect();
        for racer in racers {
            assert!(matches!(
                racer.join().unwrap(),
                ControlMessage::PairResponse { ok: true, .. }
            ));
        }
        let rows = mac
            .list_devices()
            .unwrap()
            .into_iter()
            .filter(|d| d.iroh_node_id.as_deref() == Some(joiner.as_str()))
            .count();
        assert_eq!(rows, 1);
        let err = laptop.accept_invite(&invite.uri).await.unwrap_err();
        assert_eq!(code(&err), ErrorCode::InviteExpired);
    }
    assert!(laptop.list_devices().unwrap().is_empty());

    for svc in [mac, laptop] {
        svc.shutdown().await;
    }
}

/// Accepted contacts are pinged with the device presence round: one that answers is seen
/// now (and anything queued for it can go), one that is gone or blocked is not.
#[tokio::test]
async fn contacts_that_answer_are_seen_and_the_rest_are_not() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let anna = start_desktop(&lookup, d1.path(), "Anna-PC").await;
    let bob = start_desktop(&lookup, d2.path(), "Bob-Mac").await;
    let invite = anna.create_invite(PairKind::Person).unwrap();
    let PairedPeer::Person(anna_on_bob) = bob.accept_invite(&invite.uri).await.unwrap() else {
        panic!("a person invite adds a person");
    };
    bob.state
        .db
        .update_contact(anna_on_bob.id, |c| c.last_seen_at = None)
        .unwrap();

    let online = bob.refresh_contact_presence().await;
    assert_eq!(online, [anna.node_id()].into_iter().collect());
    let seen = bob.state.db.get_contact(anna_on_bob.id).unwrap().unwrap();
    assert!(seen.last_seen_at.is_some());

    // Blocked: not shown as seen, and nothing would be offered to them.
    bob.block_contact(anna_on_bob.id).unwrap();
    bob.state
        .db
        .update_contact(anna_on_bob.id, |c| c.last_seen_at = None)
        .unwrap();
    assert!(bob.refresh_contact_presence().await.is_empty());
    assert!(bob
        .state
        .db
        .get_contact(anna_on_bob.id)
        .unwrap()
        .unwrap()
        .last_seen_at
        .is_none());

    // Back in People, and Anna is gone: not seen.
    bob.add_contact(anna_on_bob.id).unwrap();
    anna.shutdown().await;
    assert!(bob.refresh_contact_presence().await.is_empty());
    bob.shutdown().await;
}
