//! Direct sends against whole services: who may send what, requests and their limits,
//! accept / ignore / cancel, queued sends, restarts, and the lease rule for audience-bound
//! shares.

use super::*;
use crate::config::RequestPolicy;
use crate::error::ErrorCode;
use lightning_net::{load_or_create_secret_key, ShareOffer};
use lightning_proto::{
    refusal, Contact, ContactOrigin, ContactState, ControlMessage, DevicePlatform, IncomingOffer,
    IncomingState, LightningTicket, OfferSummary, OutgoingState, PairKind, PairedPeer, ShareMode,
    SharePolicy, ShareStatus, TransferDirection, TransferState,
};
use std::path::Path;
use std::time::Duration;
use tempfile::tempdir;
use uuid::Uuid;

/// Poll until `probe` gives a value, for at most ten seconds.
async fn eventually<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    for _ in 0..1000 {
        if let Some(value) = probe() {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting until {what}");
}

/// `a` invites `b` as a person. Returns `b` as `a` stores it and `a` as `b` stores it.
async fn pair_people(a: &LightningService, b: &LightningService) -> (Contact, Contact) {
    let invite = a.create_invite(PairKind::Person).unwrap();
    let PairedPeer::Person(a_on_b) = b.accept_invite(&invite.uri).await.unwrap() else {
        panic!("a person invite makes a contact");
    };
    let b_on_a = a
        .state
        .db
        .find_contact_by_node_id(&b.node_id())
        .unwrap()
        .expect("the inviter stored the joiner");
    (b_on_a, a_on_b)
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// A link ticket of `svc`'s, for offers that `svc` makes in a test.
async fn ticket_of(svc: &LightningService, dir: &Path) -> String {
    let file = write_file(dir, "ticket-source.txt", b"ticket");
    svc.create_p2p_share(vec![file], ShareMode::P2pSeeding, SharePolicy::default())
        .await
        .unwrap()
        .share_uri
}

/// The same content under a new share id: a different offer as far as the receiver knows.
fn reissued(ticket_uri: &str) -> String {
    match LightningTicket::decode_uri(ticket_uri).unwrap() {
        LightningTicket::P2p {
            blob_ticket,
            name,
            is_dir,
            requires_password,
            ..
        } => LightningTicket::P2p {
            share_id: Uuid::new_v4(),
            blob_ticket,
            name,
            is_dir,
            requires_password,
        },
        LightningTicket::P2pCompact(mut link) => {
            link.share_id = Uuid::new_v4();
            LightningTicket::P2pCompact(link)
        }
        _ => panic!("a P2P ticket"),
    }
    .encode_uri()
    .unwrap()
}

fn offer(ticket_uri: &str, total_bytes: u64) -> ShareOffer {
    ShareOffer {
        ticket_uri: reissued(ticket_uri),
        offer_id: Some(Uuid::new_v4()),
        sender: None,
        summary: Some(OfferSummary {
            name: "report.pdf".into(),
            file_count: 1,
            total_bytes,
            is_dir: false,
            top_names: vec!["report.pdf".into()],
        }),
    }
}

fn contact(node: &str, state: ContactState, origin: ContactOrigin, auto: bool) -> Contact {
    Contact {
        id: Uuid::new_v4(),
        node_id: node.into(),
        name: format!("person {}", &node[..6]),
        asserted_name: None,
        platform: DevicePlatform::Linux,
        state,
        origin,
        auto_accept: auto,
        created_at: Utc::now(),
        last_transfer_at: None,
        last_seen_at: None,
    }
}

enum Reply {
    Accepted,
    Pending,
    Refused(String),
}

fn reply(message: ControlMessage) -> Reply {
    match message {
        ControlMessage::OfferResponse { pending: true, .. } => Reply::Pending,
        ControlMessage::OfferResponse { accepted: true, .. } => Reply::Accepted,
        ControlMessage::OfferResponse { code, .. } => Reply::Refused(code.unwrap_or_default()),
        other => Reply::Refused(format!("unexpected {}", other.kind())),
    }
}

fn is_pending(message: ControlMessage) -> bool {
    matches!(reply(message), Reply::Pending)
}

fn refused_with(message: ControlMessage) -> Option<String> {
    match reply(message) {
        Reply::Refused(code) => Some(code),
        _ => None,
    }
}

fn requests(svc: &LightningService) -> Vec<IncomingOffer> {
    svc.list_incoming_offers().unwrap()
}

fn files_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |entries| entries.count())
}

fn set_policy(svc: &LightningService, policy: RequestPolicy) {
    svc.state.config.write().unwrap().receive.requests_from = policy;
}

/// Every row of the receiver's table (people.md section 6), decided by who sends.
#[tokio::test]
async fn who_sends_decides_what_an_offer_becomes() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..9).map(|_| tempdir().unwrap()).collect();
    let me = start_desktop(&lookup, dirs[0].path(), "Me").await;
    let mut senders = Vec::new();
    for (i, dir) in dirs[1..].iter().enumerate() {
        let svc = start_desktop(&lookup, dir.path(), &format!("Sender {i}")).await;
        let ticket = ticket_of(&svc, dir.path()).await;
        senders.push((svc, ticket));
    }
    let [(dev_auto, t_dev_auto), (dev_ask, t_dev_ask), (anna, t_anna), (bob, t_bob), (sam, t_sam), (rec, t_rec), (stranger, t_stranger), (blocked, t_blocked)] =
        <[_; 8]>::try_from(senders).ok().unwrap();
    let db = &me.state.db;
    insert_desktop(&me, "Desk", &dev_auto.node_id());
    let ask = insert_desktop(&me, "Laptop", &dev_ask.node_id());
    me.update_device_options(ask.id, false, false).unwrap();
    let accepted = ContactState::Accepted;
    db.insert_contact(&contact(
        &anna.node_id(),
        accepted,
        ContactOrigin::Invite,
        true,
    ))
    .unwrap();
    db.insert_contact(&contact(
        &bob.node_id(),
        accepted,
        ContactOrigin::Invite,
        false,
    ))
    .unwrap();
    let suggested = ContactState::Suggested;
    db.insert_contact(&contact(
        &sam.node_id(),
        suggested,
        ContactOrigin::ReceivedFrom,
        false,
    ))
    .unwrap();
    db.insert_contact(&contact(
        &rec.node_id(),
        suggested,
        ContactOrigin::SentTo,
        false,
    ))
    .unwrap();
    let blocked_row = contact(
        &blocked.node_id(),
        ContactState::Blocked,
        ContactOrigin::Invite,
        true,
    );
    db.insert_contact(&blocked_row).unwrap();
    let state = &me.state;

    // Trusted device, auto-accept on: taken now.
    let r = state.receive_offer(&dev_auto.node_id(), offer(&t_dev_auto, 10));
    assert!(matches!(reply(r), Reply::Accepted));
    // Trusted device, auto-accept off: a request, not a refusal (UX-08).
    assert!(is_pending(
        state.receive_offer(&dev_ask.node_id(), offer(&t_dev_ask, 10))
    ));
    // Accepted contact set to always accept: taken now within the limit, else asked.
    let r = state.receive_offer(&anna.node_id(), offer(&t_anna, 10));
    assert!(matches!(reply(r), Reply::Accepted));
    me.state
        .config
        .write()
        .unwrap()
        .receive
        .auto_accept_max_bytes = 100;
    assert!(is_pending(
        state.receive_offer(&anna.node_id(), offer(&t_anna, 101))
    ));
    // Accepted contact: a request.
    assert!(is_pending(
        state.receive_offer(&bob.node_id(), offer(&t_bob, 10))
    ));
    // A suggestion I downloaded from, under the default policy: a request, marked.
    assert!(is_pending(
        state.receive_offer(&sam.node_id(), offer(&t_sam, 10))
    ));
    // A suggestion that downloaded from me: not under the default policy ...
    let r = state.receive_offer(&rec.node_id(), offer(&t_rec, 10));
    assert_eq!(refused_with(r).as_deref(), Some(refusal::NOT_ALLOWED));
    // ... but under "people and recent".
    set_policy(&me, RequestPolicy::PeopleAndRecent);
    assert!(is_pending(
        state.receive_offer(&rec.node_id(), offer(&t_rec, 10))
    ));
    // Strangers and blocked people: the one refusal.
    for (who, ticket) in [(&stranger, &t_stranger), (&blocked, &t_blocked)] {
        let r = state.receive_offer(&who.node_id(), offer(ticket, 10));
        assert_eq!(refused_with(r).as_deref(), Some(refusal::NOT_ALLOWED));
    }
    // Policy "people": suggestions are refused. Policy "nobody": contacts too, devices never.
    set_policy(&me, RequestPolicy::People);
    let r = state.receive_offer(&sam.node_id(), offer(&t_sam, 10));
    assert_eq!(refused_with(r).as_deref(), Some(refusal::NOT_ALLOWED));
    set_policy(&me, RequestPolicy::Nobody);
    let r = state.receive_offer(&bob.node_id(), offer(&t_bob, 10));
    assert_eq!(refused_with(r).as_deref(), Some(refusal::NOT_ALLOWED));
    assert!(is_pending(
        state.receive_offer(&dev_ask.node_id(), offer(&t_dev_ask, 10))
    ));
    set_policy(&me, RequestPolicy::PeopleAndSenders);

    // A ticket that does not point back at its sender is refused before anything else.
    let r = state.receive_offer(&bob.node_id(), offer(&t_anna, 10));
    assert_eq!(refused_with(r).as_deref(), Some(refusal::PEER_REFUSED));
    // A sender from before requests cannot wait for one: it is told no, not "pending".
    let legacy = ShareOffer {
        offer_id: None,
        ..offer(&t_bob, 10)
    };
    let r = state.receive_offer(&bob.node_id(), legacy);
    assert_eq!(refused_with(r).as_deref(), Some(refusal::PEER_REFUSED));
    // Nor is a request that does not say what it holds: it would be accepted unchecked.
    let blank = ShareOffer {
        summary: None,
        ..offer(&t_bob, 10)
    };
    let r = state.receive_offer(&bob.node_id(), blank);
    assert_eq!(refused_with(r).as_deref(), Some(refusal::PEER_REFUSED));

    // What was stored: one row per allowed offer, named from my records, never a stranger.
    let rows = requests(&me);
    let from = |svc: &LightningService| -> Vec<IncomingOffer> {
        rows.iter()
            .filter(|row| row.node_id == svc.node_id())
            .cloned()
            .collect()
    };
    assert!(from(&stranger).is_empty() && from(&blocked).is_empty());
    let sam_rows = from(&sam);
    assert_eq!(sam_rows.len(), 1);
    assert!(sam_rows[0].not_in_people);
    assert_eq!(
        sam_rows[0].shown_name,
        format!("person {}", &sam.node_id()[..6])
    );
    assert!(from(&bob).iter().all(|row| !row.not_in_people));
    assert!(from(&dev_auto)[0].auto_accepted);
    assert_eq!(from(&anna).len(), 2);
    assert_eq!(from(&dev_ask).len(), 2);
    assert_eq!(rows.len(), 8);

    me.shutdown().await;
    for svc in [dev_auto, dev_ask, anna, bob, sam, rec, stranger, blocked] {
        svc.shutdown().await;
    }
}

/// Anna sends to Ben, who is asked; accepting fetches the files and Anna sees them
/// delivered. Ignoring fetches nothing and tells Anna nothing.
#[tokio::test]
async fn accept_delivers_and_ignore_downloads_nothing() {
    let lookup = MemoryLookup::new();
    let (da, db) = (tempdir().unwrap(), tempdir().unwrap());
    let anna = start_desktop(&lookup, da.path(), "Anna").await;
    let ben = start_desktop(&lookup, db.path(), "Ben").await;
    let (ben_on_anna, _) = pair_people(&anna, &ben).await;

    let report = write_file(da.path(), "report.txt", b"quarterly numbers");
    let sent = anna
        .send_to_contact(ben_on_anna.id, vec![report])
        .await
        .unwrap();
    assert_eq!(sent.state, OutgoingState::Waiting);
    let request = requests(&ben).remove(0);
    assert_eq!(request.state, IncomingState::Pending);
    assert_eq!(request.shown_name, "Anna");
    assert_eq!(request.summary.total_bytes, 17);
    assert_eq!(request.summary.file_count, 1);

    ben.accept_offer(request.id).unwrap();
    let done = eventually("Ben has the files", || {
        requests(&ben)
            .into_iter()
            .find(|row| row.id == request.id && row.state == IncomingState::Completed)
    })
    .await;
    let saved = done.local_path.unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), b"quarterly numbers");
    let delivered = eventually("Anna sees the send delivered", || {
        anna.list_outgoing_offers()
            .unwrap()
            .into_iter()
            .find(|offer| offer.id == sent.id && offer.state == OutgoingState::Delivered)
    })
    .await;
    assert_eq!(delivered.peer_name, "Ben");
    // The direct share ends with its delivery.
    let share = anna.state.db.get_share(sent.share_id).unwrap().unwrap();
    assert_eq!(share.status, ShareStatus::Completed);
    // Both rows of the transfer name the other side.
    let peer_of = |svc: &LightningService, direction| {
        svc.list_transfers(10)
            .unwrap()
            .into_iter()
            .find(|row| row.direction == direction && row.state == TransferState::Completed)
            .and_then(|row| row.peer)
    };
    assert_eq!(
        peer_of(&ben, TransferDirection::Receive).unwrap().name,
        "Anna"
    );
    let to = eventually("Anna's send row is completed", || {
        peer_of(&anna, TransferDirection::Send)
    })
    .await;
    assert_eq!((to.kind, to.id), (PairKind::Person, ben_on_anna.id));

    // Ignored: nothing moves, and Anna still waits.
    let notes = write_file(da.path(), "notes.txt", b"draft");
    let second = anna
        .send_to_contact(ben_on_anna.id, vec![notes])
        .await
        .unwrap();
    let request = requests(&ben)
        .into_iter()
        .find(|row| row.state == IncomingState::Pending)
        .unwrap();
    let ignored = ben.ignore_offer(request.id).unwrap();
    assert_eq!(ignored.state, IncomingState::Ignored);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let share = anna.state.db.get_share(second.share_id).unwrap().unwrap();
    assert_eq!(share.downloads, 0);
    assert!(!db.path().join("dl").join("notes.txt").exists());
    let still = anna
        .state
        .db
        .get_outgoing_offer(second.id)
        .unwrap()
        .unwrap();
    assert_eq!(still.state, OutgoingState::Waiting);
    // And an ignored request can still be accepted.
    ben.accept_offer(request.id).unwrap();
    eventually("the ignored request was fetched after all", || {
        db.path()
            .join("dl")
            .join("notes.txt")
            .exists()
            .then_some(())
    })
    .await;

    anna.shutdown().await;
    ben.shutdown().await;
}

/// A direct send is for its audience alone. Anyone else holding its ticket, a contact
/// included, gets the answer a share that does not exist gets, and no lease: the raw ticket
/// on the blobs ALPN fails for them.
#[tokio::test]
async fn only_the_audience_may_fetch_a_direct_send() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..3).map(|_| tempdir().unwrap()).collect();
    let anna = start_desktop(&lookup, dirs[0].path(), "Anna").await;
    let ben = start_desktop(&lookup, dirs[1].path(), "Ben").await;
    let carl = start_desktop(&lookup, dirs[2].path(), "Carl").await;
    let (ben_on_anna, _) = pair_people(&anna, &ben).await;
    // Carl is one of Anna's People too, and holds the ticket (forwarded, say).
    pair_people(&anna, &carl).await;

    let file = write_file(dirs[0].path(), "secret.txt", b"for Ben only");
    let sent = anna
        .send_to_contact(ben_on_anna.id, vec![file])
        .await
        .unwrap();
    let share = anna.state.db.get_share(sent.share_id).unwrap().unwrap();
    assert_eq!(
        share.audience_node_id.as_deref(),
        Some(ben.node_id().as_str())
    );
    // The share's own link has no blob ticket in it; the addressed form for devices has.
    let LightningTicket::P2p { blob_ticket, .. } =
        LightningTicket::decode_uri(&anna.device_offer_uri(&share).await.unwrap()).unwrap()
    else {
        panic!("a P2P share");
    };

    let authorize = |share_id| ControlMessage::AuthorizeShare {
        share_id,
        password: None,
        requester: None,
    };
    let as_json = |message: ControlMessage| serde_json::to_value(message).unwrap();
    let not_found = as_json(
        carl.p2p()
            .send_control_to_node(&anna.node_id(), &authorize(Uuid::new_v4()))
            .await
            .unwrap(),
    );
    let for_carl = as_json(
        carl.p2p()
            .send_control_to_node(&anna.node_id(), &authorize(share.id))
            .await
            .unwrap(),
    );
    assert_eq!(for_carl, not_found);
    assert_eq!(for_carl["code"], "share_not_found");
    // Nothing was counted or granted for him, and the blobs ALPN turns him away.
    assert!(!anna
        .state
        .authorizer
        .is_peer_allowed_connect(&carl.node_id()));
    assert!(raw_fetch_fails(&carl, &blob_ticket).await);
    // A receive through the front door fails the same way.
    let err = carl
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::ShareNotFound);

    // Ben is the audience and a contact, and still gets nothing on the blobs ALPN before
    // he has authorised: contacts are never trusted at the blob layer.
    assert!(raw_fetch_fails(&ben, &blob_ticket).await);

    // Ben accepts and fetches; Carl still cannot, even with Ben's lease out.
    let request = requests(&ben).remove(0);
    ben.accept_offer(request.id).unwrap();
    eventually("Ben has the file", || {
        requests(&ben)
            .into_iter()
            .find(|row| row.state == IncomingState::Completed)
    })
    .await;
    assert!(raw_fetch_fails(&carl, &blob_ticket).await);
    let share = anna.state.db.get_share(sent.share_id).unwrap().unwrap();
    assert_eq!(share.downloads, 1);

    for svc in [anna, ben, carl] {
        svc.shutdown().await;
    }
}

/// Dial the blobs ALPN with a raw ticket, skipping the control channel, and ask for the
/// collection's sizes (a GET like any other).
async fn raw_fetch_fails(svc: &LightningService, blob_ticket: &str) -> bool {
    let ticket: iroh_blobs::ticket::BlobTicket = blob_ticket.parse().unwrap();
    let Ok(conn) = svc
        .p2p()
        .endpoint()
        .connect(ticket.addr().clone(), iroh_blobs::ALPN)
        .await
    else {
        return true;
    };
    iroh_blobs::get::request::get_hash_seq_and_sizes(&conn, &ticket.hash(), 1 << 20, None)
        .await
        .is_err()
}

/// A stranger's or a blocked person's offer is refused, and leaves nothing behind: no row,
/// no event, nothing for the user to see.
#[tokio::test]
async fn offers_from_strangers_and_blocked_people_leave_no_trace() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..3).map(|_| tempdir().unwrap()).collect();
    let me = start_desktop(&lookup, dirs[0].path(), "Me").await;
    let stranger = start_desktop(&lookup, dirs[1].path(), "Stranger").await;
    let ex = start_desktop(&lookup, dirs[2].path(), "Ex").await;
    let (ex_on_me, _) = pair_people(&me, &ex).await;
    me.block_contact(ex_on_me.id).unwrap();

    let mut events = me.subscribe();
    for svc in [&stranger, &ex] {
        let ticket = ticket_of(svc, dirs[1].path()).await;
        let offer = offer(&ticket, 10);
        let message = ControlMessage::OfferShare {
            ticket_uri: offer.ticket_uri,
            offer_id: offer.offer_id,
            sender: None,
            summary: offer.summary,
        };
        let answer = svc
            .p2p()
            .send_control_to_node(&me.node_id(), &message)
            .await
            .unwrap();
        assert_eq!(refused_with(answer).as_deref(), Some(refusal::NOT_ALLOWED));
    }
    assert!(requests(&me).is_empty());
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(event, AppEvent::OffersUpdated { .. }),
            "a refused offer must not reach the UI"
        );
    }
    // Their sends fail on their side as "not allowed" and leave no link behind.
    let me_on_stranger = insert_contact_for(&stranger, &me);
    let file = write_file(dirs[1].path(), "spam.txt", b"buy now");
    let refused = stranger
        .send_to_contact(me_on_stranger.id, vec![file])
        .await
        .unwrap();
    assert_eq!(refused.state, OutgoingState::Refused);
    assert_eq!(refused.error_code.as_deref(), Some("not_allowed"));
    let share = stranger
        .state
        .db
        .get_share(refused.share_id)
        .unwrap()
        .unwrap();
    assert_eq!(share.status, ShareStatus::Revoked);

    for svc in [me, stranger, ex] {
        svc.shutdown().await;
    }
}

/// A request row on `svc` as if `from` had made it, to be adjusted and inserted.
fn requests_row(svc: &LightningService, from: &LightningService) -> IncomingOffer {
    let now = Utc::now();
    let peer = svc
        .state
        .db
        .find_contact_by_node_id(&from.node_id())
        .unwrap()
        .map_or_else(Uuid::new_v4, |contact| contact.id);
    IncomingOffer {
        id: Uuid::new_v4(),
        remote_offer_id: Some(Uuid::new_v4()),
        node_id: from.node_id(),
        peer_kind: PairKind::Person,
        peer_id: peer,
        shown_name: "someone".into(),
        not_in_people: false,
        name_conflict: false,
        share_id: Uuid::new_v4(),
        ticket_uri: "lightning://v2/x".into(),
        summary: OfferSummary::default(),
        auto_accepted: false,
        state: IncomingState::Pending,
        ignored_at: None,
        error_code: None,
        local_path: None,
        created_at: now,
        updated_at: now,
        expires_at: now + chrono::TimeDelta::hours(24),
    }
}

/// `svc` remembers `other` as an accepted contact, without `other` knowing `svc`.
fn insert_contact_for(svc: &LightningService, other: &LightningService) -> Contact {
    let row = contact(
        &other.node_id(),
        ContactState::Accepted,
        ContactOrigin::Invite,
        false,
    );
    svc.state.db.insert_contact(&row).unwrap();
    row
}

/// Fill `svc`'s request queue with `count` pending rows from made-up senders.
fn fill_requests(svc: &LightningService, count: usize) {
    let now = Utc::now();
    for _ in 0..count {
        svc.state
            .db
            .insert_incoming_offer(&IncomingOffer {
                id: Uuid::new_v4(),
                remote_offer_id: Some(Uuid::new_v4()),
                node_id: SecretKey::generate().public().to_string(),
                peer_kind: PairKind::Person,
                peer_id: Uuid::new_v4(),
                shown_name: "someone".into(),
                not_in_people: false,
                name_conflict: false,
                share_id: Uuid::new_v4(),
                ticket_uri: "lightning://v2/x".into(),
                summary: OfferSummary::default(),
                auto_accepted: false,
                state: IncomingState::Pending,
                ignored_at: None,
                error_code: None,
                local_path: None,
                created_at: now,
                updated_at: now,
                expires_at: now + chrono::TimeDelta::hours(24),
            })
            .unwrap();
    }
}

#[tokio::test]
async fn requests_are_limited_per_sender_and_strangers_cannot_fill_the_queue() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..6).map(|_| tempdir().unwrap()).collect();
    let me = start_desktop(&lookup, dirs[0].path(), "Me").await;
    let ann = start_desktop(&lookup, dirs[5].path(), "Ann").await;
    let t_ann = ticket_of(&ann, dirs[5].path()).await;
    let bob = start_desktop(&lookup, dirs[1].path(), "Bob").await;
    let sam = start_desktop(&lookup, dirs[2].path(), "Sam").await;
    let tom = start_desktop(&lookup, dirs[3].path(), "Tom").await;
    let kim = start_desktop(&lookup, dirs[4].path(), "Kim").await;
    let t_bob = ticket_of(&bob, dirs[1].path()).await;
    let t_sam = ticket_of(&sam, dirs[2].path()).await;
    let t_tom = ticket_of(&tom, dirs[3].path()).await;
    let t_kim = ticket_of(&kim, dirs[4].path()).await;
    insert_contact_for(&me, &bob);
    insert_contact_for(&me, &kim);
    for svc in [&sam, &tom, &ann] {
        let row = contact(
            &svc.node_id(),
            ContactState::Suggested,
            ContactOrigin::ReceivedFrom,
            false,
        );
        me.state.db.insert_contact(&row).unwrap();
    }
    let state = &me.state;
    let busy = Some(refusal::BUSY.to_owned());
    let not_allowed = Some(refusal::NOT_ALLOWED.to_owned());

    // A known sender: three waiting at most; the fourth is "busy", which its sender retries.
    for _ in 0..3 {
        assert!(is_pending(
            state.receive_offer(&bob.node_id(), offer(&t_bob, 1))
        ));
    }
    assert_eq!(
        refused_with(state.receive_offer(&bob.node_id(), offer(&t_bob, 1))),
        busy
    );
    // Asking again for an offer it already made gets the same answer, not a new row.
    let first = requests(&me).pop().unwrap();
    let again = ShareOffer {
        ticket_uri: first.ticket_uri.clone(),
        offer_id: first.remote_offer_id,
        sender: None,
        summary: None,
    };
    assert!(is_pending(state.receive_offer(&bob.node_id(), again)));
    // Six offers a minute, whatever became of them.
    for row in requests(&me) {
        me.ignore_offer(row.id).unwrap();
    }
    for _ in 0..3 {
        assert!(is_pending(
            state.receive_offer(&bob.node_id(), offer(&t_bob, 1))
        ));
        let waiting = requests(&me)
            .into_iter()
            .find(|row| row.state == IncomingState::Pending)
            .unwrap();
        me.ignore_offer(waiting.id).unwrap();
    }
    assert_eq!(
        refused_with(state.receive_offer(&bob.node_id(), offer(&t_bob, 1))),
        busy
    );

    // A suggestion: one waiting, three a day, and three ignores in a row mute it.
    assert!(is_pending(
        state.receive_offer(&sam.node_id(), offer(&t_sam, 1))
    ));
    assert_eq!(
        refused_with(state.receive_offer(&sam.node_id(), offer(&t_sam, 1))),
        not_allowed
    );
    let from_sam = |me: &LightningService| {
        requests(me)
            .into_iter()
            .filter(|row| row.node_id == sam.node_id())
            .collect::<Vec<_>>()
    };
    for _ in 0..2 {
        let waiting = from_sam(&me)
            .into_iter()
            .find(|row| row.state == IncomingState::Pending)
            .unwrap();
        me.ignore_offer(waiting.id).unwrap();
        assert!(is_pending(
            state.receive_offer(&sam.node_id(), offer(&t_sam, 1))
        ));
    }
    assert_eq!(from_sam(&me).len(), 3);
    let last = from_sam(&me)
        .into_iter()
        .find(|row| row.state == IncomingState::Pending)
        .unwrap();
    me.ignore_offer(last.id).unwrap();
    assert!(state.is_muted(&sam.node_id(), Utc::now()).unwrap());
    assert_eq!(
        refused_with(state.receive_offer(&sam.node_id(), offer(&t_sam, 1))),
        not_allowed
    );
    assert_eq!(from_sam(&me).len(), 3, "a refused offer stores nothing");
    // Three a day even when none was ignored.
    let now = Utc::now();
    for _ in 0..3 {
        let mut row = requests(&me).remove(0);
        row.id = Uuid::new_v4();
        row.remote_offer_id = Some(Uuid::new_v4());
        row.share_id = Uuid::new_v4();
        row.node_id = ann.node_id();
        row.state = IncomingState::Completed;
        row.ignored_at = None;
        row.created_at = now - chrono::TimeDelta::hours(2);
        me.state.db.insert_incoming_offer(&row).unwrap();
    }
    assert!(!state.is_muted(&ann.node_id(), now).unwrap());
    assert_eq!(
        refused_with(state.receive_offer(&ann.node_id(), offer(&t_ann, 1))),
        not_allowed
    );

    // The whole queue: 20, of which suggestions never take the last 5.
    let pending = |me: &LightningService| {
        requests(me)
            .iter()
            .filter(|row| row.state == IncomingState::Pending)
            .count()
    };
    fill_requests(&me, 15 - pending(&me));
    assert_eq!(pending(&me), 15);
    assert_eq!(
        refused_with(state.receive_offer(&tom.node_id(), offer(&t_tom, 1))),
        not_allowed
    );
    // An accepted contact still gets in, up to the very last place.
    assert!(is_pending(
        state.receive_offer(&kim.node_id(), offer(&t_kim, 1))
    ));
    fill_requests(&me, 20 - pending(&me));
    assert_eq!(
        refused_with(state.receive_offer(&kim.node_id(), offer(&t_kim, 1))),
        busy
    );

    for svc in [me, bob, sam, tom, kim, ann] {
        svc.shutdown().await;
    }
}

#[tokio::test]
async fn a_cancelled_send_cannot_be_accepted() {
    let lookup = MemoryLookup::new();
    let (da, db) = (tempdir().unwrap(), tempdir().unwrap());
    let anna = start_desktop(&lookup, da.path(), "Anna").await;
    let ben = start_desktop(&lookup, db.path(), "Ben").await;
    let (ben_on_anna, _) = pair_people(&anna, &ben).await;
    let file = write_file(da.path(), "oops.txt", b"wrong file");
    let sent = anna
        .send_to_contact(ben_on_anna.id, vec![file])
        .await
        .unwrap();
    let request = requests(&ben).remove(0);

    let cancelled = anna.cancel_offer(sent.id).await.unwrap();
    assert_eq!(cancelled.state, OutgoingState::Cancelled);
    let share = anna.state.db.get_share(sent.share_id).unwrap().unwrap();
    assert_eq!(share.status, ShareStatus::Revoked);
    let gone = eventually("Ben's request is withdrawn", || {
        requests(&ben)
            .into_iter()
            .find(|row| row.id == request.id && row.state == IncomingState::Cancelled)
    })
    .await;
    assert_eq!(gone.state, IncomingState::Cancelled);
    let err = ben.accept_offer(request.id).unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::OfferNotFound);
    assert_eq!(files_in(&db.path().join("dl")), 0);
    // Cancelling twice is fine; cancelling a delivered send is not possible.
    assert_eq!(
        anna.cancel_offer(sent.id).await.unwrap().state,
        OutgoingState::Cancelled
    );

    anna.shutdown().await;
    ben.shutdown().await;
}

/// Cancels and results are honoured only from the node the offer was between.
#[tokio::test]
async fn offer_notes_count_only_from_their_peer() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..3).map(|_| tempdir().unwrap()).collect();
    let anna = start_desktop(&lookup, dirs[0].path(), "Anna").await;
    let ben = start_desktop(&lookup, dirs[1].path(), "Ben").await;
    let eve = start_desktop(&lookup, dirs[2].path(), "Eve").await;
    let (ben_on_anna, _) = pair_people(&anna, &ben).await;
    let file = write_file(dirs[0].path(), "a.txt", b"a");
    let sent = anna
        .send_to_contact(ben_on_anna.id, vec![file])
        .await
        .unwrap();

    // Eve knows the offer id (it is no secret) and tries to withdraw it, or to fail it.
    let cancel = ControlMessage::OfferCancel { offer_id: sent.id };
    let answer = eve
        .p2p()
        .send_control_to_node(&ben.node_id(), &cancel)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(answer).unwrap(),
        serde_json::to_value(ControlMessage::offer_noted()).unwrap()
    );
    assert_eq!(requests(&ben)[0].state, IncomingState::Pending);
    anna.state
        .db
        .update_outgoing_offer(sent.id, |offer| {
            offer.state = OutgoingState::Accepted;
            true
        })
        .unwrap();
    let result = ControlMessage::OfferResult {
        offer_id: sent.id,
        ok: false,
    };
    eve.p2p()
        .send_control_to_node(&anna.node_id(), &result)
        .await
        .unwrap();
    let offer = anna.state.db.get_outgoing_offer(sent.id).unwrap().unwrap();
    assert_eq!(offer.state, OutgoingState::Accepted);
    // From Ben, the result counts (as a hint: failed, not delivered).
    ben.p2p()
        .send_control_to_node(&anna.node_id(), &result)
        .await
        .unwrap();
    let offer = anna.state.db.get_outgoing_offer(sent.id).unwrap().unwrap();
    assert_eq!(offer.state, OutgoingState::Failed);
    let ok = ControlMessage::OfferResult {
        offer_id: sent.id,
        ok: true,
    };
    ben.p2p()
        .send_control_to_node(&anna.node_id(), &ok)
        .await
        .unwrap();
    assert_ne!(
        anna.state
            .db
            .get_outgoing_offer(sent.id)
            .unwrap()
            .unwrap()
            .state,
        OutgoingState::Delivered,
        "the receiver's word does not make a delivery"
    );

    for svc in [anna, ben, eve] {
        svc.shutdown().await;
    }
}

/// A send to a desktop that is offline waits, and goes out once the desktop is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_queued_send_goes_out_when_the_device_comes_online() {
    let lookup = MemoryLookup::new();
    let (dm, dp) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, dm.path(), "Mac").await;
    let pc = start_unlisted(
        &lookup,
        dp.path(),
        "PC",
        StateDb::open_in_memory().unwrap(),
        None,
    )
    .await;
    // The PC gets to know the Mac only when it comes back: a PC that has the Mac as a
    // device pings it (its presence round runs at start, whenever the runtime gets to it),
    // and the Mac's node then knows where the PC is from that connection. It would not be
    // offline at all.
    let pc_on_mac = insert_desktop(&mac, "PC", &pc.node_id());

    let file = write_file(dm.path(), "later.txt", b"when you are back");
    let queued = mac.send_to_device(pc_on_mac.id, vec![file]).await.unwrap();
    assert_eq!(queued.state, OutgoingState::Queued);
    assert_eq!(queued.attempts, 1);
    let next = queued.next_attempt_at.unwrap();
    assert!(next - Utc::now() > chrono::TimeDelta::seconds(25));
    // Not due yet: nothing happens.
    mac.offer_due(Utc::now(), false).await;
    assert_eq!(
        mac.state
            .db
            .get_outgoing_offer(queued.id)
            .unwrap()
            .unwrap()
            .attempts,
        1
    );
    // Still away when it is due: the next wait is longer.
    mac.offer_due(next, false).await;
    let retried = mac.state.db.get_outgoing_offer(queued.id).unwrap().unwrap();
    assert_eq!(
        (retried.state, retried.attempts),
        (OutgoingState::Queued, 2)
    );

    // Back online (its address is known again), and the presence round notices.
    insert_desktop(&pc, "Mac", &mac.node_id());
    lookup.add_endpoint_info(pc.p2p().endpoint_addr());
    let presence = mac.refresh_presence().await;
    let online = mac.online_device_nodes(&presence);
    assert!(online.contains(&pc.node_id()));
    mac.offer_to(&online).await;
    eventually("the PC has the file", || {
        dp.path()
            .join("dl")
            .join("later.txt")
            .exists()
            .then_some(())
    })
    .await;
    eventually("the Mac sees it delivered", || {
        (mac.state
            .db
            .get_outgoing_offer(queued.id)
            .unwrap()
            .unwrap()
            .state
            == OutgoingState::Delivered)
            .then_some(())
    })
    .await;

    mac.shutdown().await;
    pc.shutdown().await;
}

/// A desktop on `db` whose address is not in `lookup` (it looks offline until added). With
/// a `key_path`, it keeps its identity across restarts.
async fn start_unlisted(
    lookup: &MemoryLookup,
    dir: &Path,
    name: &str,
    db: StateDb,
    key_path: Option<&Path>,
) -> Arc<LightningService> {
    let mut cfg = AppConfig::default();
    cfg.bridge.enabled = false;
    cfg.device_name = name.into();
    cfg.download_dir = dir.join("dl");
    let key = match key_path {
        Some(path) => load_or_create_secret_key(path).unwrap(),
        None => SecretKey::generate(),
    };
    let store = match key_path {
        Some(_) => StoreConfig::Persistent(dir.join("blobs")),
        None => StoreConfig::InMemory,
    };
    LightningService::start_with_options(
        dir.to_path_buf(),
        cfg,
        db,
        key,
        store,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        false,
    )
    .await
    .unwrap()
}

/// A queued send survives the sender's restart and goes out at start; a request survives
/// the receiver's restart and can be accepted after it.
#[tokio::test(flavor = "multi_thread")]
async fn queued_sends_and_requests_survive_a_restart() {
    let lookup = MemoryLookup::new();
    let (dm, dp) = (tempdir().unwrap(), tempdir().unwrap());
    let mac_db = dm.path().join("lightning.db");
    let pc_db = dp.path().join("lightning.db");
    let mac_key = dm.path().join("node.key");
    let pc_key = dp.path().join("node.key");
    let boot = |dir: &Path, name: &'static str, db: &Path, key: &Path, listed: bool| {
        let (lookup, dir, db, key) = (
            lookup.clone(),
            dir.to_path_buf(),
            db.to_path_buf(),
            key.to_path_buf(),
        );
        async move {
            let svc =
                start_unlisted(&lookup, &dir, name, StateDb::open(&db).unwrap(), Some(&key)).await;
            if listed {
                lookup.add_endpoint_info(svc.p2p().endpoint_addr());
            }
            svc
        }
    };
    let mac = boot(dm.path(), "Mac", &mac_db, &mac_key, true).await;
    let mac_node = mac.node_id();
    let pc = boot(dp.path(), "PC", &pc_db, &pc_key, false).await;
    let pc_on_mac = insert_desktop(&mac, "PC", &pc.node_id());

    let file = write_file(dm.path(), "kept.txt", b"still here");
    let queued = mac.send_to_device(pc_on_mac.id, vec![file]).await.unwrap();
    assert_eq!(queued.state, OutgoingState::Queued);
    mac.shutdown().await;
    drop(mac);
    // Only now does the PC know the Mac: one that had it as a device all along would ping
    // it, and the Mac would know where the PC is from that connection (see
    // `a_queued_send_goes_out_when_the_device_comes_online`).
    let mac_on_pc = insert_desktop(&pc, "Mac", &mac_node);
    pc.update_device_options(mac_on_pc.id, false, false)
        .unwrap();

    // The PC is back first; the Mac offers at its start, whatever the schedule says.
    lookup.add_endpoint_info(pc.p2p().endpoint_addr());
    let mac = boot(dm.path(), "Mac", &mac_db, &mac_key, true).await;
    let waiting = eventually("the restarted Mac offered the queued send", || {
        let offer = mac.state.db.get_outgoing_offer(queued.id).unwrap().unwrap();
        (offer.state == OutgoingState::Waiting).then_some(offer)
    })
    .await;
    assert_eq!(waiting.share_id, queued.share_id);
    let request = requests(&pc).remove(0);
    assert_eq!(request.state, IncomingState::Pending);

    // The PC restarts with the request open, and accepts it afterwards.
    pc.shutdown().await;
    drop(pc);
    let pc = boot(dp.path(), "PC", &pc_db, &pc_key, true).await;
    let kept = requests(&pc).remove(0);
    assert_eq!((kept.id, kept.state), (request.id, IncomingState::Pending));
    pc.accept_offer(kept.id).unwrap();
    eventually("the PC has the file", || {
        dp.path().join("dl").join("kept.txt").exists().then_some(())
    })
    .await;

    // Offering at start must not leave a connection that keeps the node from shutting down.
    for svc in [mac, pc] {
        let closed = tokio::time::timeout(Duration::from_secs(10), svc.shutdown()).await;
        assert!(closed.is_ok(), "shutdown hung");
    }
}

/// An offer that lies about its content is not saved: the sizes are checked against the
/// content itself before anything is fetched.
#[tokio::test]
async fn content_that_is_not_what_was_offered_is_not_saved() {
    let lookup = MemoryLookup::new();
    let (da, db) = (tempdir().unwrap(), tempdir().unwrap());
    let anna = start_desktop(&lookup, da.path(), "Anna").await;
    let ben = start_desktop(&lookup, db.path(), "Ben").await;
    pair_people(&anna, &ben).await;

    let big = write_file(da.path(), "setup.bin", &vec![7u8; 200_000]);
    let share = anna
        .create_p2p_share(vec![big], ShareMode::P2pInstant, SharePolicy::default())
        .await
        .unwrap();
    // "A tiny PDF".
    let message = ControlMessage::OfferShare {
        ticket_uri: share.share_uri.clone(),
        offer_id: Some(Uuid::new_v4()),
        sender: None,
        summary: Some(OfferSummary {
            name: "invoice.pdf".into(),
            file_count: 1,
            total_bytes: 900,
            is_dir: false,
            top_names: vec![],
        }),
    };
    let answer = anna
        .p2p()
        .send_control_to_node(&ben.node_id(), &message)
        .await
        .unwrap();
    assert!(is_pending(answer));
    let request = requests(&ben).remove(0);
    ben.accept_offer(request.id).unwrap();
    let failed = eventually("the download is refused", || {
        requests(&ben)
            .into_iter()
            .find(|row| row.state == IncomingState::Failed)
    })
    .await;
    assert_eq!(failed.error_code.as_deref(), Some("offer_mismatch"));
    assert_eq!(files_in(&db.path().join("dl")), 0);

    // "Nothing at all" is a claim too, and is checked like any other.
    let again = write_file(da.path(), "setup2.bin", &vec![8u8; 50_000]);
    let share = anna
        .create_p2p_share(vec![again], ShareMode::P2pInstant, SharePolicy::default())
        .await
        .unwrap();
    let message = ControlMessage::OfferShare {
        ticket_uri: share.share_uri.clone(),
        offer_id: Some(Uuid::new_v4()),
        sender: None,
        summary: Some(OfferSummary::default()),
    };
    let answer = anna
        .p2p()
        .send_control_to_node(&ben.node_id(), &message)
        .await
        .unwrap();
    assert!(is_pending(answer));
    let request = requests(&ben)
        .into_iter()
        .find(|row| row.state == IncomingState::Pending)
        .unwrap();
    ben.accept_offer(request.id).unwrap();
    let failed = eventually("the empty-looking download is refused", || {
        requests(&ben)
            .into_iter()
            .find(|row| row.id == request.id && row.state == IncomingState::Failed)
    })
    .await;
    assert_eq!(failed.error_code.as_deref(), Some("offer_mismatch"));
    assert_eq!(files_in(&db.path().join("dl")), 0);

    anna.shutdown().await;
    ben.shutdown().await;
}

/// What a device or person set to auto-accept may push is bounded: by size (checked on the
/// content when the offer gave none), by the number of such downloads open, and it never
/// overwrites. Over a bound, the offer becomes a request.
#[tokio::test]
async fn auto_accept_is_bounded() {
    let lookup = MemoryLookup::new();
    let (dm, dp) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, dm.path(), "Mac").await;
    let pc = start_desktop(&lookup, dp.path(), "PC").await;
    let (pc_on_mac, _) = pair_devices(&mac, &pc).await;
    let set_cap = |bytes| {
        pc.state
            .config
            .write()
            .unwrap()
            .receive
            .auto_accept_max_bytes = bytes
    };

    // An offer that does not say how large it is may be as large as the cap, and is not
    // taken without the room for that (no disk has an exbibyte free).
    set_cap(1 << 60);
    let ticket = ticket_of(&mac, dm.path()).await;
    let silent = ShareOffer {
        summary: None,
        ..offer(&ticket, 0)
    };
    let r = pc.state.receive_offer(&mac.node_id(), silent);
    assert!(!matches!(reply(r), Reply::Accepted));
    let r = pc.state.receive_offer(&mac.node_id(), offer(&ticket, 6));
    assert!(matches!(reply(r), Reply::Accepted));
    set_cap(1000);

    // An offer without a summary (an older sender) is checked on the content itself.
    let big = write_file(dm.path(), "big.bin", &vec![1u8; 5000]);
    let share = mac
        .create_p2p_share(vec![big], ShareMode::P2pInstant, SharePolicy::default())
        .await
        .unwrap();
    let message = ControlMessage::OfferShare {
        ticket_uri: share.share_uri.clone(),
        offer_id: Some(Uuid::new_v4()),
        sender: None,
        summary: None,
    };
    let answer = mac
        .p2p()
        .send_control_to_node(&pc.node_id(), &message)
        .await
        .unwrap();
    assert!(matches!(reply(answer), Reply::Accepted));
    let asked = eventually("the too-large push became a request", || {
        requests(&pc)
            .into_iter()
            .find(|row| row.state == IncomingState::Pending)
    })
    .await;
    assert!(!asked.auto_accepted);
    assert!(!dp.path().join("dl").join("big.bin").exists());
    // The request shows what the content proved to be, not the blank the offer gave.
    assert_eq!(
        (asked.summary.total_bytes, asked.summary.file_count),
        (5000, 1)
    );

    // A small one is taken, through the usual receive (its Activity row names the Mac).
    let small = write_file(dm.path(), "note.txt", b"small");
    let sent = mac.send_to_device(pc_on_mac.id, vec![small]).await.unwrap();
    eventually("the push was delivered", || {
        (mac.state
            .db
            .get_outgoing_offer(sent.id)
            .unwrap()
            .unwrap()
            .state
            == OutgoingState::Delivered)
            .then_some(())
    })
    .await;
    let row = pc
        .list_transfers(10)
        .unwrap()
        .into_iter()
        .find(|row| row.state == TransferState::Completed)
        .unwrap();
    assert_eq!(row.peer.unwrap().name, "Mac");

    // With as many unattended downloads open as allowed, the next push is a request.
    let now = Utc::now();
    for _ in 0..8 {
        pc.state
            .db
            .insert_incoming_offer(&IncomingOffer {
                id: Uuid::new_v4(),
                remote_offer_id: Some(Uuid::new_v4()),
                node_id: mac.node_id(),
                peer_kind: PairKind::Device,
                peer_id: Uuid::new_v4(),
                shown_name: "Mac".into(),
                not_in_people: false,
                name_conflict: false,
                share_id: Uuid::new_v4(),
                ticket_uri: share.share_uri.clone(),
                summary: OfferSummary::default(),
                auto_accepted: true,
                state: IncomingState::Accepted,
                ignored_at: None,
                error_code: None,
                local_path: None,
                created_at: now - chrono::TimeDelta::minutes(5),
                updated_at: now,
                expires_at: now + chrono::TimeDelta::hours(24),
            })
            .unwrap();
    }
    let small = write_file(dm.path(), "third.txt", b"small");
    let sent = mac.send_to_device(pc_on_mac.id, vec![small]).await.unwrap();
    assert_eq!(sent.state, OutgoingState::Waiting);

    mac.shutdown().await;
    pc.shutdown().await;
}

/// A summary that names no files is not a size the download is held to (an auto-accepted
/// download is then bounded by the cap alone), so it cannot stand in for the free-space
/// check: "0 files, 0 bytes" from a device set to auto-accept needs room for the whole cap,
/// and without it the offer is a request instead.
#[tokio::test]
async fn a_summary_naming_no_files_needs_room_for_the_whole_cap() {
    let lookup = MemoryLookup::new();
    let (dm, dp) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, dm.path(), "Mac").await;
    let pc = start_desktop(&lookup, dp.path(), "PC").await;
    pair_devices(&mac, &pc).await;
    // No disk has an exbibyte free.
    pc.state
        .config
        .write()
        .unwrap()
        .receive
        .auto_accept_max_bytes = 1 << 60;
    let ticket = ticket_of(&mac, dm.path()).await;

    let mut blank = offer(&ticket, 0);
    if let Some(summary) = blank.summary.as_mut() {
        summary.file_count = 0;
    }
    let r = pc.state.receive_offer(&mac.node_id(), blank);
    assert!(matches!(reply(r), Reply::Pending));
    let asked = requests(&pc);
    assert_eq!(asked.len(), 1);
    assert!(!asked[0].auto_accepted);
    assert_eq!(asked[0].state, IncomingState::Pending);

    // One that names its file is held to it, and needs room for what it names.
    let r = pc.state.receive_offer(&mac.node_id(), offer(&ticket, 6));
    assert!(matches!(reply(r), Reply::Accepted));

    mac.shutdown().await;
    pc.shutdown().await;
}

/// A direct send is not a link: it is not listed with the shares, no share event shows it,
/// and its offer is what the UI shows.
#[tokio::test]
async fn direct_sends_are_not_links() {
    let lookup = MemoryLookup::new();
    let (dm, dp) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, dm.path(), "Mac").await;
    let pc = start_desktop(&lookup, dp.path(), "PC").await;
    let (pc_on_mac, _) = pair_devices(&mac, &pc).await;
    let mut events = mac.subscribe();

    let file = write_file(dm.path(), "a.txt", b"a");
    let sent = mac
        .send_to_device(pc_on_mac.id, vec![file.clone()])
        .await
        .unwrap();
    assert!(mac.list_shares().unwrap().is_empty());
    let link = mac
        .create_p2p_share(vec![file], ShareMode::P2pSeeding, SharePolicy::default())
        .await
        .unwrap();
    let listed: Vec<_> = mac.list_shares().unwrap().iter().map(|s| s.id).collect();
    assert_eq!(listed, vec![link.id]);
    let outgoing = mac.list_outgoing_offers().unwrap();
    assert_eq!(outgoing[0].id, sent.id);
    assert_eq!(outgoing[0].peer_name, "PC");
    assert_eq!(outgoing[0].peer_kind, PairKind::Device);

    let mut saw_offers = false;
    while let Ok(event) = events.try_recv() {
        match event {
            AppEvent::ShareUpdated(share) => assert_ne!(share.id, sent.share_id),
            AppEvent::OffersUpdated { .. } => saw_offers = true,
            _ => {}
        }
    }
    assert!(saw_offers);

    mac.shutdown().await;
    pc.shutdown().await;
}

/// A device that no longer has this one is found out before anything is copied.
#[tokio::test]
async fn a_send_to_a_device_that_removed_us_fails_before_the_import() {
    let lookup = MemoryLookup::new();
    let (dm, dp) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, dm.path(), "Mac").await;
    let pc = start_desktop(&lookup, dp.path(), "PC").await;
    let pc_on_mac = insert_desktop(&mac, "PC", &pc.node_id());

    let file = write_file(dm.path(), "a.txt", b"a");
    let err = mac
        .send_to_device(pc_on_mac.id, vec![file])
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::DeviceNotTrusted);
    assert!(
        mac.state.db.list_shares().unwrap().is_empty(),
        "nothing was seeded"
    );
    assert!(mac.list_outgoing_offers().unwrap().is_empty());

    mac.shutdown().await;
    pc.shutdown().await;
}

/// Sends and requests end with their share's 24 h; a share revoked by hand cancels its send.
#[tokio::test]
async fn offers_end_with_their_share() {
    let lookup = MemoryLookup::new();
    let (da, db) = (tempdir().unwrap(), tempdir().unwrap());
    let anna = start_desktop(&lookup, da.path(), "Anna").await;
    let ben = start_desktop(&lookup, db.path(), "Ben").await;
    let (ben_on_anna, _) = pair_people(&anna, &ben).await;
    let first = write_file(da.path(), "a.txt", b"a");
    let expiring = anna
        .send_to_contact(ben_on_anna.id, vec![first])
        .await
        .unwrap();
    let second = write_file(da.path(), "b.txt", b"b");
    let revoked = anna
        .send_to_contact(ben_on_anna.id, vec![second])
        .await
        .unwrap();

    anna.revoke_share(revoked.share_id).await.unwrap();
    anna.sweep_offers(Utc::now());
    let offer = |id| anna.state.db.get_outgoing_offer(id).unwrap().unwrap();
    assert_eq!(offer(revoked.id).state, OutgoingState::Cancelled);
    assert_eq!(offer(expiring.id).state, OutgoingState::Waiting);

    let later = Utc::now() + chrono::TimeDelta::hours(25);
    anna.sweep_offers(later);
    assert_eq!(offer(expiring.id).state, OutgoingState::Expired);
    let share = anna.state.db.get_share(expiring.share_id).unwrap().unwrap();
    assert_eq!(share.status, ShareStatus::Expired);

    ben.sweep_offers(later);
    let open: Vec<_> = requests(&ben)
        .into_iter()
        .filter(|row| row.state != IncomingState::Expired)
        .collect();
    assert!(open.is_empty(), "every request expired: {open:?}");
    let err = ben.accept_offer(requests(&ben)[0].id).unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::OfferNotFound);
    // A week after that, they are forgotten.
    ben.sweep_offers(later + chrono::TimeDelta::days(8));
    assert!(requests(&ben).is_empty());

    // A download under way is not expired under itself: it records how it ends.
    let mut running = requests_row(&ben, &anna);
    running.state = IncomingState::Accepted;
    running.expires_at = Utc::now() - chrono::TimeDelta::minutes(1);
    ben.state.db.insert_incoming_offer(&running).unwrap();
    ben.sweep_offers(Utc::now());
    assert_eq!(requests(&ben)[0].state, IncomingState::Accepted);

    anna.shutdown().await;
    ben.shutdown().await;
}

/// Two clicks on Accept (the request bar and the tray, say) start one download, not two.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepting_twice_at_once_downloads_once() {
    let lookup = MemoryLookup::new();
    let (da, db) = (tempdir().unwrap(), tempdir().unwrap());
    let anna = start_desktop(&lookup, da.path(), "Anna").await;
    let ben = start_desktop(&lookup, db.path(), "Ben").await;
    // Anna is gone by the time Ben clicks: the download that starts takes its time to fail,
    // so a second one could only start through the race.
    let mut request = requests_row(&ben, &anna);
    request.ticket_uri = ticket_of(&anna, da.path()).await;
    ben.state.db.insert_incoming_offer(&request).unwrap();
    anna.shutdown().await;

    let accepted = std::thread::scope(|scope| {
        let clicks: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| ben.accept_offer(request.id).is_ok()))
            .collect();
        clicks
            .into_iter()
            .map(|click| click.join().unwrap())
            .filter(|ok| *ok)
            .count()
    });
    assert_eq!(accepted, 1);

    ben.shutdown().await;
}

/// Removing or blocking someone ends what is open between them: their requests go, and the
/// sends to them stop, so their share can no longer be fetched (a removed device that still
/// trusts this one would otherwise take a queued send without asking).
#[tokio::test]
async fn removing_or_blocking_a_peer_ends_what_was_between_them() {
    let lookup = MemoryLookup::new();
    let dirs: Vec<_> = (0..4).map(|_| tempdir().unwrap()).collect();
    let anna = start_desktop(&lookup, dirs[0].path(), "Anna").await;
    let ben = start_desktop(&lookup, dirs[1].path(), "Ben").await;
    let carl = start_desktop(&lookup, dirs[2].path(), "Carl").await;
    let pc = start_desktop(&lookup, dirs[3].path(), "PC").await;
    let (ben_on_anna, _) = pair_people(&anna, &ben).await;
    let (carl_on_anna, _) = pair_people(&anna, &carl).await;
    let (pc_on_anna, anna_on_pc) = pair_devices(&anna, &pc).await;
    pc.update_device_options(anna_on_pc.id, false, false)
        .unwrap();
    let file = write_file(dirs[0].path(), "a.txt", b"for you");
    let send = |id| {
        let file = file.clone();
        let anna = &anna;
        async move {
            if id == pc_on_anna.id {
                anna.send_to_device(id, vec![file]).await.unwrap()
            } else {
                anna.send_to_contact(id, vec![file]).await.unwrap()
            }
        }
    };

    // Anna removes Ben, and the PC: their sends end, and neither may fetch any more.
    let to_ben = send(ben_on_anna.id).await;
    let to_pc = send(pc_on_anna.id).await;
    assert_eq!(to_pc.state, OutgoingState::Waiting);
    assert!(anna.remove_contact(ben_on_anna.id).unwrap());
    assert!(anna.remove_device(pc_on_anna.id).unwrap());
    for (sent, svc) in [(&to_ben, &ben), (&to_pc, &pc)] {
        let offer = anna.state.db.get_outgoing_offer(sent.id).unwrap().unwrap();
        assert_eq!(offer.state, OutgoingState::Cancelled);
        let share = anna.state.db.get_share(sent.share_id).unwrap().unwrap();
        assert_eq!(share.status, ShareStatus::Revoked);
        assert!(!authorized(svc, &anna, sent.share_id).await);
    }

    // Carl blocks Anna from her request: it goes, and so does anything she asks later.
    send(carl_on_anna.id).await;
    let request = requests(&carl).remove(0);
    let blocked = carl.block_offer_sender(request.id).unwrap();
    assert_eq!(blocked.state, ContactState::Blocked);
    assert!(requests(&carl).is_empty());
    let refused = send(carl_on_anna.id).await;
    assert_eq!(refused.state, OutgoingState::Refused);
    assert!(requests(&carl).is_empty());

    // A device is removed, not blocked.
    let row = IncomingOffer {
        peer_kind: PairKind::Device,
        ..requests_row(&anna, &pc)
    };
    anna.state.db.insert_incoming_offer(&row).unwrap();
    let err = anna.block_offer_sender(row.id).unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::DeviceKindMismatch);

    for svc in [anna, ben, carl, pc] {
        svc.shutdown().await;
    }
}

/// Whether `owner` lets `svc` authorise for `share_id`.
async fn authorized(svc: &LightningService, owner: &LightningService, share_id: Uuid) -> bool {
    let message = ControlMessage::AuthorizeShare {
        share_id,
        password: None,
        requester: None,
    };
    let reply = svc
        .p2p()
        .send_control_to_node(&owner.node_id(), &message)
        .await
        .unwrap();
    matches!(
        reply,
        ControlMessage::AuthorizeResponse { allowed: true, .. }
    )
}
