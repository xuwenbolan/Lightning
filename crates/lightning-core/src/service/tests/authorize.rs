//! Share authorisation against a whole service: the gate, the per-node accounting, leases,
//! password throttling, and what the sender sees of a remote download.

use super::*;
use crate::error::ErrorCode;
use lightning_proto::{
    ControlMessage, ShareMode, SharePolicy, ShareRecord, ShareStatus, TransferDirection,
    TransferState,
};
use std::time::Duration;
use tempfile::tempdir;
use uuid::Uuid;

fn is_allowed(reply: &ControlMessage) -> bool {
    matches!(
        reply,
        ControlMessage::AuthorizeResponse { allowed: true, .. }
    )
}

fn refusal_code(reply: &ControlMessage) -> Option<&str> {
    match reply {
        ControlMessage::AuthorizeResponse {
            allowed: false,
            code,
            ..
        } => code.as_deref(),
        _ => None,
    }
}

/// A share of one file of `bytes` bytes, made by `svc` in `dir`.
async fn share_file(
    svc: &LightningService,
    dir: &std::path::Path,
    bytes: usize,
    policy: SharePolicy,
) -> ShareRecord {
    let file = dir.join(format!("payload-{}.bin", Uuid::new_v4()));
    std::fs::write(&file, vec![0x6cu8; bytes]).unwrap();
    svc.create_p2p_share(vec![file], ShareMode::P2pSeeding, policy)
        .await
        .unwrap()
}

fn one_time() -> SharePolicy {
    SharePolicy {
        burn_after_read: true,
        ..Default::default()
    }
}

/// Node ids are only strings to the gate; these never connect anywhere.
fn nodes(count: usize) -> Vec<String> {
    (0..count)
        .map(|_| SecretKey::generate().public().to_string())
        .collect()
}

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

fn send_rows(svc: &LightningService) -> Vec<lightning_proto::TransferProgressEvent> {
    svc.list_transfers(100)
        .unwrap()
        .into_iter()
        .filter(|row| row.direction == TransferDirection::Send)
        .collect()
}

/// Two nodes ask for a one-time link at the same moment: one gets it. Before the gate both
/// often did, and the share recorded a single download.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodes_racing_for_a_one_time_link_get_it_exactly_once() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let sender = start_desktop(&lookup, dir.path(), "Sender").await;

    for password in [None, Some("pw")] {
        let policy = SharePolicy {
            password_hash: password.map(|pw| lightning_crypto::hash_password(pw).unwrap()),
            ..one_time()
        };
        // Argon2 is slow in a debug build and is what made the window wide: a few racers
        // and rounds are enough with a password, more without.
        let (racers, rounds) = match password {
            Some(_) => (nodes(3), 2),
            None => (nodes(16), 5),
        };
        for _round in 0..rounds {
            let share = share_file(&sender, dir.path(), 1, policy.clone()).await;
            let tasks: Vec<_> = racers
                .iter()
                .cloned()
                .map(|node| {
                    let sender = sender.clone();
                    tokio::spawn(async move {
                        let reply = sender
                            .state
                            .authorize_share(&node, share.id, password.map(String::from))
                            .await;
                        (node, reply)
                    })
                })
                .collect();
            let mut winners = Vec::new();
            for task in tasks {
                let (node, reply) = task.await.unwrap();
                if is_allowed(&reply) {
                    winners.push(node);
                } else {
                    assert_eq!(refusal_code(&reply), Some("download_limit_reached"));
                }
            }
            assert_eq!(winners.len(), 1, "password: {password:?}");
            let stored = sender.state.db.get_share(share.id).unwrap().unwrap();
            assert_eq!(stored.downloads, 1);
            assert_eq!(stored.status, ShareStatus::Completed);
            let grants = sender.state.db.list_share_grants(share.id).unwrap();
            assert_eq!(grants.len(), 1);
            assert_eq!(grants[0].node_id, winners[0]);
            for node in &racers {
                let leased = sender.state.authorizer.lease_deadline(share.id, node);
                assert_eq!(leased.is_some(), *node == winners[0]);
            }
        }
    }
    sender.shutdown().await;
}

/// A revoke that lands while authorisations are under way sticks, and leaves nobody a lease.
/// Before, the stale row an authorisation wrote back made the share active again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_racing_authorisations_always_wins() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let sender = start_desktop(&lookup, dir.path(), "Sender").await;
    let askers = nodes(8);

    for round in 0..5 {
        let share = share_file(&sender, dir.path(), 1, SharePolicy::default()).await;
        let loops: Vec<_> = askers
            .iter()
            .cloned()
            .map(|node| {
                let sender = sender.clone();
                tokio::spawn(async move {
                    for _ in 0..40 {
                        sender.state.authorize_share(&node, share.id, None).await;
                        tokio::task::yield_now().await;
                    }
                })
            })
            .collect();
        // Somewhere in the middle of them, varying from round to round.
        for _ in 0..round * 3 {
            tokio::task::yield_now().await;
        }
        assert!(sender.revoke_share(share.id).await.unwrap());
        for task in loops {
            task.await.unwrap();
        }

        let stored = sender.state.db.get_share(share.id).unwrap().unwrap();
        assert_eq!(stored.status, ShareStatus::Revoked, "round {round}");
        assert!(sender
            .state
            .db
            .list_share_grants(share.id)
            .unwrap()
            .is_empty());
        for node in &askers {
            assert_eq!(sender.state.authorizer.lease_deadline(share.id, node), None);
            assert!(!sender.state.authorizer.is_peer_allowed_connect(node));
        }
        let late = sender
            .state
            .authorize_share(&askers[0], share.id, None)
            .await;
        assert_eq!(refusal_code(&late), Some("share_revoked"));
    }

    // The wide window: authorisations that are inside the password check when the revoke
    // comes. Each of them looked at the share while it was still active.
    let policy = SharePolicy {
        password_hash: Some(lightning_crypto::hash_password("pw").unwrap()),
        ..Default::default()
    };
    let share = share_file(&sender, dir.path(), 1, policy).await;
    let in_flight: Vec<_> = askers[..2]
        .iter()
        .cloned()
        .map(|node| {
            let sender = sender.clone();
            tokio::spawn(async move {
                sender
                    .state
                    .authorize_share(&node, share.id, Some("pw".into()))
                    .await
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(sender.revoke_share(share.id).await.unwrap());
    // One that got its yes before the revoke lost its lease with it; none gets one after.
    for task in in_flight {
        task.await.unwrap();
    }
    let stored = sender.state.db.get_share(share.id).unwrap().unwrap();
    assert_eq!(stored.status, ShareStatus::Revoked);
    for node in &askers {
        assert_eq!(sender.state.authorizer.lease_deadline(share.id, node), None);
    }
    sender.shutdown().await;
}

/// A one-time download that broke off can be retried by the node that was counted, without
/// using the link up a second time and without the retry buying more time.
#[tokio::test]
async fn the_counted_node_may_ask_again_without_being_counted_or_extended() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let sender = start_desktop(&lookup, dir.path(), "Sender").await;
    let share = share_file(&sender, dir.path(), 1, one_time()).await;
    let [alice, bob]: [String; 2] = nodes(2).try_into().unwrap();

    let first = sender.state.authorize_share(&alice, share.id, None).await;
    assert!(matches!(
        first,
        ControlMessage::AuthorizeResponse {
            allowed: true,
            remaining_downloads: Some(0),
            total_bytes: Some(1),
            file_count: Some(1),
            ..
        }
    ));
    let granted = sender
        .state
        .db
        .get_share_grant(share.id, &alice)
        .unwrap()
        .unwrap();
    let leased = sender
        .state
        .authorizer
        .lease_deadline(share.id, &alice)
        .unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;
    let again = sender.state.authorize_share(&alice, share.id, None).await;
    assert!(is_allowed(&again));
    let stored = sender.state.db.get_share(share.id).unwrap().unwrap();
    assert_eq!(stored.downloads, 1);
    assert_eq!(
        sender.state.db.get_share_grant(share.id, &alice).unwrap(),
        Some(granted)
    );
    // The data layer counts in `Instant`s converted from the stored deadline: equal up to
    // the conversion, and certainly not 50 ms later.
    let released = sender
        .state
        .authorizer
        .lease_deadline(share.id, &alice)
        .unwrap();
    let drift = released
        .saturating_duration_since(leased)
        .max(leased.saturating_duration_since(released));
    assert!(drift < Duration::from_millis(20), "{drift:?}");

    let other = sender.state.authorize_share(&bob, share.id, None).await;
    assert_eq!(refusal_code(&other), Some("download_limit_reached"));
    sender.shutdown().await;
}

/// The sender restarts between a one-time link's authorisation and its download: the count
/// and the grant were kept, so the node that was counted still gets its files and nobody
/// else does.
#[tokio::test]
async fn a_restart_keeps_who_was_counted() {
    let lookup = MemoryLookup::new();
    let (d_sender, d_recv) = (tempdir().unwrap(), tempdir().unwrap());
    let key_path = d_sender.path().join("node.key");
    let db_path = d_sender.path().join("lightning.db");
    let blobs = d_sender.path().join("blobs");
    let boot = || async {
        let mut cfg = AppConfig::default();
        cfg.bridge.enabled = false;
        let svc = LightningService::start_with_options(
            d_sender.path().to_path_buf(),
            cfg,
            StateDb::open(&db_path).unwrap(),
            load_or_create_secret_key(&key_path).unwrap(),
            StoreConfig::Persistent(blobs.clone()),
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            false,
        )
        .await
        .unwrap();
        lookup.add_endpoint_info(svc.p2p().endpoint_addr());
        svc
    };

    let sender = boot().await;
    let receiver = start_desktop(&lookup, d_recv.path(), "Receiver").await;
    let share = share_file(&sender, d_sender.path(), 4096, one_time()).await;
    // The receiver was let in and its download never happened.
    let first = sender
        .state
        .authorize_share(&receiver.node_id(), share.id, None)
        .await;
    assert!(is_allowed(&first));
    sender.shutdown().await;
    drop(sender);

    let sender = boot().await;
    let stranger = nodes(1).remove(0);
    let refused = sender
        .state
        .authorize_share(&stranger, share.id, None)
        .await;
    assert_eq!(refusal_code(&refused), Some("download_limit_reached"));

    let out = d_recv.path().join("out");
    let files = receiver
        .receive_ticket(&share.share_uri, None, Some(out.clone()))
        .await
        .expect("the counted node resumes after the sender restarted");
    assert_eq!(std::fs::read(&files[0]).unwrap(), vec![0x6cu8; 4096]);
    assert_eq!(
        sender
            .state
            .db
            .get_share(share.id)
            .unwrap()
            .unwrap()
            .downloads,
        1
    );

    // Delivered: the link is used up for its one node as well.
    eventually("the sender has closed the share", || {
        sender
            .state
            .db
            .list_share_grants(share.id)
            .unwrap()
            .is_empty()
    })
    .await;
    let after = sender
        .state
        .authorize_share(&receiver.node_id(), share.id, None)
        .await;
    assert_eq!(refusal_code(&after), Some("download_limit_reached"));

    for svc in [sender, receiver] {
        svc.shutdown().await;
    }
}

/// A lease ends with the share: at its expiry at the latest, and gone when the sweep ends it.
#[tokio::test]
async fn a_lease_never_outlives_its_share() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let sender = start_desktop(&lookup, dir.path(), "Sender").await;
    let expiry = Utc::now() + chrono::TimeDelta::seconds(90);
    let policy = SharePolicy {
        expires_at: Some(expiry),
        ..Default::default()
    };
    // Large enough that the lease would otherwise run for hours.
    let share = share_file(&sender, dir.path(), 1, policy).await;
    sender
        .state
        .db
        .update_share(share.id, |s| s.total_bytes = 1 << 40)
        .unwrap();
    let node = nodes(1).remove(0);

    assert!(is_allowed(
        &sender.state.authorize_share(&node, share.id, None).await
    ));
    let grant = sender
        .state
        .db
        .get_share_grant(share.id, &node)
        .unwrap()
        .unwrap();
    assert_eq!(grant.lease_expires_at, expiry);
    let leased = sender
        .state
        .authorizer
        .lease_deadline(share.id, &node)
        .unwrap();
    assert!(leased <= std::time::Instant::now() + Duration::from_secs(91));

    // The share's time runs out.
    sender
        .state
        .db
        .update_share(share.id, |s| {
            s.policy.expires_at = Some(Utc::now() - chrono::TimeDelta::seconds(1));
        })
        .unwrap();
    sender.run_ttl_cleanup_once().await.unwrap();
    let stored = sender.state.db.get_share(share.id).unwrap().unwrap();
    assert_eq!(stored.status, ShareStatus::Expired);
    assert_eq!(
        sender.state.authorizer.lease_deadline(share.id, &node),
        None
    );
    assert!(sender
        .state
        .db
        .list_share_grants(share.id)
        .unwrap()
        .is_empty());
    sender.shutdown().await;
}

/// Wrong passwords from one receiver are let through a few times; after that the sender
/// does not look at its attempts for a while, right or wrong, and the receiver is told so.
#[tokio::test]
async fn password_guessing_is_throttled_with_a_code_the_receiver_can_show() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let policy = SharePolicy {
        password_hash: Some(lightning_crypto::hash_password("right").unwrap()),
        ..Default::default()
    };
    let share = share_file(&sender, d1.path(), 16, policy).await;
    let receive = |password: &'static str| {
        let (receiver, uri) = (receiver.clone(), share.share_uri.clone());
        async move {
            receiver
                .receive_ticket(&uri, Some(password.into()), None)
                .await
                .map_err(|err| ErrorCode::of(&err))
        }
    };

    for _ in 0..3 {
        assert_eq!(
            receive("wrong").await.unwrap_err(),
            ErrorCode::WrongPassword
        );
    }
    assert_eq!(
        receive("wrong").await.unwrap_err(),
        ErrorCode::TooManyAttempts
    );
    // Not even the right one is looked at now: a guesser learns nothing from the wait.
    assert_eq!(
        receive("right").await.unwrap_err(),
        ErrorCode::TooManyAttempts
    );
    // Others are not held back by this receiver's mistakes.
    let other = nodes(1).remove(0);
    let reply = sender
        .state
        .authorize_share(&other, share.id, Some("right".into()))
        .await;
    assert!(is_allowed(&reply));

    for svc in [sender, receiver] {
        svc.shutdown().await;
    }
}

/// The sender's Activity shows each remote download with its progress, and the row is done
/// only once the receiver has everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sender_sees_each_download_through_to_delivery() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let bytes = 2 * 1024 * 1024;
    let share = share_file(&sender, d1.path(), bytes, SharePolicy::default()).await;
    let mut events = sender.subscribe();

    receiver
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();

    let mut seen = Vec::new();
    let completed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(AppEvent::TransferProgress(row)) = events.recv().await {
                if row.direction == TransferDirection::Send {
                    seen.push(row.state);
                    if row.state.is_terminal() {
                        return row;
                    }
                }
            }
        }
    })
    .await
    .expect("the sender's row is closed");
    assert_eq!(completed.state, TransferState::Completed);
    assert_eq!(completed.bytes_done, bytes as u64);
    assert_eq!(completed.name, share.name);
    // It was a running transfer before it was a finished one.
    assert!(seen.contains(&TransferState::Transferring), "{seen:?}");
    // The row's last event goes out just before the transfer stops counting as active.
    eventually("the download no longer counts as active", || {
        !sender.has_active_transfers()
    })
    .await;

    let rows = send_rows(&sender);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].task_id, completed.task_id);
    for svc in [sender, receiver] {
        svc.shutdown().await;
    }
}

/// Revoking a share stops a download that is already running, and the sender's row says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoking_a_share_stops_a_running_download() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let bytes = 64 * 1024 * 1024;
    let share = share_file(&sender, d1.path(), bytes, SharePolicy::default()).await;
    let mut events = sender.subscribe();

    let download = {
        let (receiver, uri) = (receiver.clone(), share.share_uri.clone());
        tokio::spawn(async move { receiver.receive_ticket(&uri, None, None).await })
    };
    // As soon as file bytes are on their way, the owner revokes.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(AppEvent::TransferProgress(row)) = events.recv().await {
                if row.direction == TransferDirection::Send && row.bytes_done > 0 {
                    return;
                }
            }
        }
    })
    .await
    .expect("the download got under way");
    assert!(sender.has_active_transfers());
    assert!(sender.revoke_share(share.id).await.unwrap());

    let received = download.await.unwrap();
    assert!(
        received.is_err(),
        "the download ran to its end after the revoke"
    );
    eventually("the sender's row is closed", || {
        send_rows(&sender)
            .first()
            .is_some_and(|row| row.state.is_terminal())
    })
    .await;
    let row = send_rows(&sender).remove(0);
    assert_eq!(row.state, TransferState::Failed);
    assert_eq!(row.error_code.as_deref(), Some("share_revoked"));
    assert!(row.bytes_done < bytes as u64);
    eventually("the download no longer counts as active", || {
        !sender.has_active_transfers()
    })
    .await;

    for svc in [sender, receiver] {
        svc.shutdown().await;
    }
}

/// A trusted device that sees a share link knows its hash. It used to be let through at the
/// data layer for any hash, past the password, the limits and a revoke; now it holds a lease
/// only for what it authorised, like anyone else.
#[tokio::test]
async fn a_trusted_device_gets_no_lease_it_did_not_authorise_for() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let mac = start_desktop(&lookup, dir.path(), "Mac").await;
    let pc = start_desktop(&lookup, dir.path(), "PC").await;
    pair_devices(&mac, &pc).await;
    let pc_node = pc.p2p().node_id();
    assert!(mac.state.is_trusted_node(&pc_node));

    let policy = SharePolicy {
        password_hash: Some(lightning_crypto::hash_password("pw").unwrap()),
        ..one_time()
    };
    let share = share_file(&mac, dir.path(), 1, policy).await;
    let hash = share.blob_hash.clone().unwrap();
    assert!(!mac.state.authorizer.is_peer_allowed_connect(&pc_node));
    assert!(!mac.state.authorizer.is_hash_authorized_str(&pc_node, &hash));

    // Trust is no password either.
    let reply = mac.state.authorize_share(&pc_node, share.id, None).await;
    assert_eq!(refusal_code(&reply), Some("password_required"));
    assert!(!mac.state.authorizer.is_hash_authorized_str(&pc_node, &hash));

    let reply = mac
        .state
        .authorize_share(&pc_node, share.id, Some("pw".into()))
        .await;
    assert!(is_allowed(&reply));
    assert!(mac.state.authorizer.is_hash_authorized_str(&pc_node, &hash));
    // A revoke takes it away from a device as from anyone.
    assert!(mac.revoke_share(share.id).await.unwrap());
    assert!(!mac.state.authorizer.is_hash_authorized_str(&pc_node, &hash));
    assert!(!mac.state.authorizer.is_peer_allowed_connect(&pc_node));
    mac.shutdown().await;
    pc.shutdown().await;
}

/// The expiry sweep racing authorisations: the share ends Expired and nobody is left holding a
/// lease, whichever got to the gate first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expiry_racing_authorisations_leaves_no_lease() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let sender = start_desktop(&lookup, dir.path(), "Sender").await;
    let askers = nodes(8);
    for round in 0..5 {
        let policy = SharePolicy {
            expires_at: Some(Utc::now() + chrono::TimeDelta::minutes(5)),
            max_downloads: Some(100),
            ..Default::default()
        };
        let share = share_file(&sender, dir.path(), 1, policy).await;
        let loops: Vec<_> = askers
            .iter()
            .cloned()
            .map(|node| {
                let sender = sender.clone();
                tokio::spawn(async move {
                    for _ in 0..40 {
                        sender.state.authorize_share(&node, share.id, None).await;
                        tokio::task::yield_now().await;
                    }
                })
            })
            .collect();
        for _ in 0..round * 3 {
            tokio::task::yield_now().await;
        }
        sender
            .state
            .db
            .update_share(share.id, |s| {
                s.policy.expires_at = Some(Utc::now() - chrono::TimeDelta::seconds(1));
            })
            .unwrap();
        sender.run_ttl_cleanup_once().await.unwrap();
        for task in loops {
            task.await.unwrap();
        }
        let stored = sender.state.db.get_share(share.id).unwrap().unwrap();
        assert_eq!(stored.status, ShareStatus::Expired, "round {round}");
        assert!(sender
            .state
            .db
            .list_share_grants(share.id)
            .unwrap()
            .is_empty());
        for node in &askers {
            assert_eq!(sender.state.authorizer.lease_deadline(share.id, node), None);
        }
    }
    sender.shutdown().await;
}

/// An ended link's record can be removed, an active one's cannot, and once it is gone the
/// share is, to anyone asking, a share that never existed.
#[tokio::test]
async fn an_ended_share_record_is_removed_and_then_unknown() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let sender = start_desktop(&lookup, dir.path(), "Sender").await;
    let [alice]: [String; 1] = nodes(1).try_into().unwrap();
    let pinned = || async { sender.p2p().pinned_share_ids().await.unwrap() };
    let listed = || -> Vec<Uuid> { sender.list_shares().unwrap().iter().map(|s| s.id).collect() };
    let answer = |reply: ControlMessage| serde_json::to_value(reply).unwrap();

    // Active: refused, kept, still serving.
    let active = share_file(&sender, dir.path(), 1, SharePolicy::default()).await;
    let err = sender.delete_share_record(active.id).await.unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::ShareActive);
    assert!(listed().contains(&active.id));
    assert!(pinned().await.contains(&active.id));

    // A one-time link whose download was counted: still being fetched, so refused too.
    let one_time_link = share_file(&sender, dir.path(), 1, one_time()).await;
    assert!(is_allowed(
        &sender
            .state
            .authorize_share(&alice, one_time_link.id, None)
            .await
    ));
    let err = sender
        .delete_share_record(one_time_link.id)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::ShareActive);
    assert!(sender
        .state
        .authorizer
        .lease_deadline(one_time_link.id, &alice)
        .is_some());

    // Stopped: its record goes, with its grant; nothing serves it, nobody can ask for it.
    assert!(sender.revoke_share(one_time_link.id).await.unwrap());
    assert!(sender.delete_share_record(one_time_link.id).await.unwrap());
    assert!(!listed().contains(&one_time_link.id));
    assert!(sender
        .state
        .db
        .get_share(one_time_link.id)
        .unwrap()
        .is_none());
    assert!(sender
        .state
        .db
        .list_share_grants(one_time_link.id)
        .unwrap()
        .is_empty());
    assert!(!pinned().await.contains(&one_time_link.id));
    let unknown = Uuid::new_v4();
    let forgotten = sender
        .state
        .authorize_share(&alice, one_time_link.id, None)
        .await;
    assert_eq!(refusal_code(&forgotten), Some("share_not_found"));
    assert_eq!(
        answer(forgotten),
        answer(sender.state.authorize_share(&alice, unknown, None).await)
    );
    assert_eq!(
        answer(sender.state.describe_share(&alice, one_time_link.id)),
        answer(sender.state.describe_share(&alice, unknown))
    );
    // Gone already: nothing to remove.
    assert!(!sender.delete_share_record(one_time_link.id).await.unwrap());
    assert!(!sender.delete_share_record(unknown).await.unwrap());

    // Past its expiry but not swept yet: ended as the sweep would end it, then removed.
    let lapsed = share_file(&sender, dir.path(), 1, SharePolicy::default()).await;
    sender
        .state
        .db
        .update_share(lapsed.id, |s| {
            s.policy.expires_at = Some(chrono::Utc::now() - chrono::TimeDelta::minutes(1))
        })
        .unwrap();
    assert!(sender.delete_share_record(lapsed.id).await.unwrap());
    assert!(!pinned().await.contains(&lapsed.id));

    // A direct send is not a link: never removed here, whatever its state.
    let mut direct = share_file(&sender, dir.path(), 1, SharePolicy::default()).await;
    sender.revoke_share(direct.id).await.unwrap();
    direct = sender
        .state
        .db
        .update_share(direct.id, |s| {
            s.origin = lightning_proto::ShareOrigin::DirectSend {
                peer_kind: lightning_proto::PairKind::Device,
                peer_id: Uuid::new_v4(),
            };
            s.audience_node_id = Some(alice.clone());
        })
        .unwrap()
        .unwrap();
    assert!(!sender.delete_share_record(direct.id).await.unwrap());

    // Clearing: every ended link goes, the active one and the direct send stay.
    let stopped = share_file(&sender, dir.path(), 1, SharePolicy::default()).await;
    sender.revoke_share(stopped.id).await.unwrap();
    assert_eq!(sender.clear_ended_shares().await.unwrap(), [stopped.id]);
    assert_eq!(listed(), [active.id]);
    assert!(sender.state.db.get_share(direct.id).unwrap().is_some());
    assert!(sender.clear_ended_shares().await.unwrap().is_empty());
    assert!(is_allowed(
        &sender.state.authorize_share(&alice, active.id, None).await
    ));
    sender.shutdown().await;
}
