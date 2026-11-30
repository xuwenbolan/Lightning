//! What the UI shows about the other side of a transfer and about People: the offer a
//! transfer row carries (`offer_id`), the route it ran on (`channel`), and whether each
//! accepted contact is online (`contact_presence`).

use super::*;
use lightning_proto::{
    ChannelKind, Contact, IncomingState, OutgoingState, PairKind, PairedPeer, ShareMode,
    SharePolicy, TransferDirection, TransferProgressEvent, TransferState,
};
use std::time::Duration;
use tempfile::tempdir;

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

fn completed(
    svc: &LightningService,
    direction: TransferDirection,
) -> Option<TransferProgressEvent> {
    svc.list_transfers(20)
        .unwrap()
        .into_iter()
        .find(|row| row.direction == direction && row.state == TransferState::Completed)
}

fn set_share_presence(svc: &LightningService, on: bool) {
    let mut cfg = svc.config();
    cfg.privacy.share_presence = on;
    svc.update_config(cfg).unwrap();
}

/// A direct send's two rows each name the offer by their own side's id, every event of them
/// from the first one the UI sees; a link carries none. Both rows say which way the bytes went.
#[tokio::test]
async fn transfer_rows_name_their_offer_and_their_route() {
    let lookup = MemoryLookup::new();
    let (da, db) = (tempdir().unwrap(), tempdir().unwrap());
    let anna = start_desktop(&lookup, da.path(), "Anna").await;
    let ben = start_desktop(&lookup, db.path(), "Ben").await;
    let (ben_on_anna, _) = pair_people(&anna, &ben).await;
    let mut anna_events = anna.subscribe();
    let mut ben_events = ben.subscribe();

    let file = da.path().join("plan.txt");
    std::fs::write(&file, b"the plan").unwrap();
    let sent = anna
        .send_to_contact(ben_on_anna.id, vec![file])
        .await
        .unwrap();
    let request = eventually("Ben has the request", || {
        ben.list_incoming_offers()
            .unwrap()
            .into_iter()
            .find(|o| o.state == IncomingState::Pending)
    })
    .await;
    assert_ne!(
        request.id, sent.id,
        "each side has its own id for the offer"
    );
    ben.accept_offer(request.id).unwrap();

    let received = eventually("Ben's row is completed", || {
        completed(&ben, TransferDirection::Receive)
    })
    .await;
    assert_eq!(received.offer_id, Some(request.id));
    assert_eq!(received.channel, ChannelKind::LanDirect, "over loopback");
    let send_row = eventually("Anna's row is completed", || {
        completed(&anna, TransferDirection::Send)
    })
    .await;
    assert_eq!(send_row.offer_id, Some(sent.id));
    assert_eq!(send_row.channel, ChannelKind::LanDirect);
    eventually("Anna sees the send delivered", || {
        anna.list_outgoing_offers()
            .unwrap()
            .into_iter()
            .find(|o| o.id == sent.id && o.state == OutgoingState::Delivered)
    })
    .await;

    // Every event of each row carries the offer, so the request bar can follow it.
    let rows_of = |events: &mut tokio::sync::broadcast::Receiver<AppEvent>, task_id| {
        let mut offers = Vec::new();
        loop {
            match events.try_recv() {
                Ok(AppEvent::TransferProgress(row)) if row.task_id == task_id => {
                    offers.push(row.offer_id);
                }
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        offers
    };
    let ben_rows = rows_of(&mut ben_events, received.task_id);
    assert!(ben_rows.len() >= 2, "{ben_rows:?}");
    // The very first event is the row opening, before the offer is named on it.
    assert!(
        ben_rows[1..].iter().all(|o| *o == Some(request.id)),
        "{ben_rows:?}"
    );
    let anna_rows = rows_of(&mut anna_events, send_row.task_id);
    assert!(!anna_rows.is_empty());
    assert!(
        anna_rows.iter().skip(1).all(|o| *o == Some(sent.id)),
        "{anna_rows:?}"
    );

    // A link names no offer, on either side.
    let link_file = da.path().join("link.txt");
    std::fs::write(&link_file, b"by link").unwrap();
    let share = anna
        .create_p2p_share(
            vec![link_file],
            ShareMode::P2pSeeding,
            SharePolicy::default(),
        )
        .await
        .unwrap();
    ben.receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    let link_row = ben
        .list_transfers(20)
        .unwrap()
        .into_iter()
        .find(|row| row.direction == TransferDirection::Receive && row.name == "link.txt")
        .unwrap();
    assert_eq!(link_row.offer_id, None);
    assert_eq!(link_row.channel, ChannelKind::LanDirect);

    anna.shutdown().await;
    ben.shutdown().await;
}

/// People are online when they answer, with the way their answer came; the round is told to
/// the UI as one event. Hiding presence works both ways, and a blocked contact has none.
#[tokio::test]
async fn people_show_online_while_they_share_their_presence() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let anna = start_desktop(&lookup, d1.path(), "Anna").await;
    let bob = start_desktop(&lookup, d2.path(), "Bob").await;
    let (_, anna_on_bob) = pair_people(&anna, &bob).await;
    let mut bob_events = bob.subscribe();

    assert!(bob.contact_presence().is_empty(), "nothing measured yet");
    let online = bob.refresh_contact_presence().await;
    assert_eq!(online, [anna.node_id()].into_iter().collect());
    let presence = bob.contact_presence();
    assert_eq!(presence.len(), 1);
    assert_eq!(presence[0].contact_id, anna_on_bob.id);
    assert!(presence[0].online);
    assert_eq!(presence[0].channel, ChannelKind::LanDirect);
    let told = eventually("the round is told to the UI", || {
        std::iter::from_fn(|| bob_events.try_recv().ok()).find_map(|event| match event {
            AppEvent::ContactPresence { contacts } => Some(contacts),
            _ => None,
        })
    })
    .await;
    assert_eq!(told, presence);

    // Anna hides her presence: she answers Bob no more, so he sees her offline, and she
    // pings and reports nobody.
    set_share_presence(&anna, false);
    assert!(bob.refresh_contact_presence().await.is_empty());
    let presence = bob.contact_presence();
    assert!(!presence[0].online);
    assert_eq!(presence[0].channel, ChannelKind::Unknown);
    assert!(anna.refresh_contact_presence().await.is_empty());
    assert!(anna.contact_presence().is_empty());
    set_share_presence(&anna, true);
    assert!(!bob.refresh_contact_presence().await.is_empty());

    // Bob hides his: he reports nobody, and what he knew is dropped. The UI hears of it
    // at once, not at the next round.
    while bob_events.try_recv().is_ok() {}
    set_share_presence(&bob, false);
    let told = std::iter::from_fn(|| bob_events.try_recv().ok()).find_map(|event| match event {
        AppEvent::ContactPresence { contacts } => Some(contacts),
        _ => None,
    });
    assert_eq!(told, Some(vec![]), "an empty list right away");
    assert!(bob.contact_presence().is_empty());
    assert!(bob.refresh_contact_presence().await.is_empty());
    set_share_presence(&bob, true);
    assert!(
        bob.contact_presence().is_empty(),
        "forgotten, not kept aside"
    );
    assert!(!bob.refresh_contact_presence().await.is_empty());

    // Blocked: no presence, and not pinged.
    bob.block_contact(anna_on_bob.id).unwrap();
    assert!(bob.contact_presence().is_empty());
    assert!(bob.refresh_contact_presence().await.is_empty());
    assert!(bob.contact_presence().is_empty());

    // Back in People, and Anna gone: offline.
    bob.add_contact(anna_on_bob.id).unwrap();
    anna.shutdown().await;
    assert!(bob.refresh_contact_presence().await.is_empty());
    let presence = bob.contact_presence();
    assert_eq!(presence.len(), 1);
    assert!(!presence[0].online);
    bob.shutdown().await;
}

/// The background loop runs more often than People are pinged: a round that is not due
/// pings nobody.
#[tokio::test]
async fn the_background_round_for_people_is_spaced_out() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let anna = start_desktop(&lookup, d1.path(), "Anna").await;
    let bob = start_desktop(&lookup, d2.path(), "Bob").await;
    pair_people(&anna, &bob).await;

    // The service's own loop may have run its first round already; either way the next
    // explicit round sees Anna, and a background round right after it is not due.
    assert!(!bob.refresh_contact_presence().await.is_empty());
    let checked = bob.contact_presence()[0].checked_at;
    assert!(bob.refresh_contact_presence_if_due().await.is_empty());
    assert_eq!(bob.contact_presence()[0].checked_at, checked, "not pinged");

    anna.shutdown().await;
    bob.shutdown().await;
}
