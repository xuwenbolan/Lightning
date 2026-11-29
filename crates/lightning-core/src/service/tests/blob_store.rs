//! What the blob store keeps for shares, seen from the service: content is held while its
//! share is active and let go when the share ends, however it ends, without touching
//! another share of the same files.

use super::*;
use lightning_proto::{LightningTicket, ShareMode, SharePolicy, ShareRecord, ShareStatus};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;
use uuid::Uuid;
use walkdir::WalkDir;

const FAST_GC: Duration = Duration::from_millis(150);

/// A desktop whose blob store is on disk and collects every [`FAST_GC`], under a fixed key
/// and database so that it can be restarted as the same device.
async fn start_on_disk(
    lookup: &MemoryLookup,
    dir: &Path,
    key: &SecretKey,
) -> anyhow::Result<Arc<LightningService>> {
    let mut cfg = AppConfig::default();
    cfg.bridge.enabled = false;
    cfg.download_dir = dir.join("dl");
    let svc = LightningService::start_with_options(
        dir.to_path_buf(),
        cfg,
        StateDb::open(dir.join("lightning.db"))?,
        key.clone(),
        StoreConfig::PersistentWithGc {
            dir: dir.join("blobs"),
            gc_interval: FAST_GC,
        },
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        false,
    )
    .await?;
    lookup.add_endpoint_info(svc.p2p().endpoint_addr());
    Ok(svc)
}

/// Larger than the store keeps inline, so it occupies a file under `blobs/data`.
fn write_payload(path: &Path, seed: u8, len: usize) -> PathBuf {
    let data: Vec<u8> = (0..len)
        .map(|i| seed.wrapping_add((i % 251) as u8))
        .collect();
    std::fs::write(path, data).unwrap();
    path.to_path_buf()
}

fn store_bytes(dir: &Path) -> u64 {
    WalkDir::new(dir.join("blobs").join("data"))
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !holds() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn pinned(svc: &LightningService) -> Vec<Uuid> {
    let mut ids = svc.p2p().pinned_share_ids().await.unwrap();
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort();
    ids
}

async fn share(svc: &LightningService, file: &Path, policy: SharePolicy) -> ShareRecord {
    svc.create_p2p_share(vec![file.to_path_buf()], ShareMode::P2pSeeding, policy)
        .await
        .unwrap()
}

/// Revoking frees the share's data, and a second share of the same file keeps serving.
#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_share_frees_its_content_but_not_a_twin_shares() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_on_disk(&lookup, d1.path(), &SecretKey::generate())
        .await
        .unwrap();
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;

    let file = write_payload(&d1.path().join("video.bin"), 4, 2 * 1024 * 1024);
    let first = share(&sender, &file, SharePolicy::default()).await;
    let twin = share(&sender, &file, SharePolicy::default()).await;
    assert_eq!(first.blob_hash, twin.blob_hash);
    assert_eq!(pinned(&sender).await, sorted(vec![first.id, twin.id]));

    assert!(sender.revoke_share(first.id).await.unwrap());
    assert_eq!(pinned(&sender).await, [twin.id]);
    // Several collections later the twin's data is all there, and a guest (no trust, so
    // through the lease) can download it.
    tokio::time::sleep(FAST_GC * 6).await;
    assert!(store_bytes(d1.path()) >= 2 * 1024 * 1024);
    let paths = receiver
        .receive_ticket(&twin.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(&paths[0]).unwrap(),
        std::fs::read(&file).unwrap()
    );

    assert!(sender.revoke_share(twin.id).await.unwrap());
    eventually("the last share's data is deleted", || {
        store_bytes(d1.path()) < 64 * 1024
    })
    .await;
    // The user's file is never the store's to delete.
    assert!(file.exists());
    sender.shutdown().await;
    receiver.shutdown().await;
}

/// The TTL sweep ends expired shares; their content goes with them.
#[tokio::test(flavor = "multi_thread")]
async fn an_expired_share_lets_go_of_its_content() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_on_disk(&lookup, dir.path(), &SecretKey::generate())
        .await
        .unwrap();
    let file = write_payload(&dir.path().join("a.bin"), 1, 1024 * 1024);
    let expiring = share(&svc, &file, SharePolicy::default()).await;
    let lasting = share(&svc, &file, SharePolicy::default()).await;

    svc.state
        .db
        .update_share(expiring.id, |share| {
            share.policy.expires_at = Some(Utc::now() - chrono::TimeDelta::minutes(1));
        })
        .unwrap();
    assert_eq!(svc.run_ttl_cleanup_once().await.unwrap(), 1);
    assert_eq!(pinned(&svc).await, [lasting.id]);
    assert!(
        svc.p2p()
            .has_collection(lasting.blob_hash.as_deref().unwrap())
            .await
    );
    svc.shutdown().await;
}

/// A share that reached its download limit has ended, but the download that used it up may
/// still be running: its content stays while a lease on it is held or a connection that
/// fetched it is open. (A download that is delivered ends its lease at once, so the lease
/// here comes from an authorisation that has not fetched yet.)
#[tokio::test(flavor = "multi_thread")]
async fn a_used_up_share_keeps_its_content_while_a_download_may_run() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_on_disk(&lookup, d1.path(), &SecretKey::generate())
        .await
        .unwrap();
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let file = write_payload(&d1.path().join("once.bin"), 2, 1024 * 1024);
    let once = share(
        &sender,
        &file,
        SharePolicy {
            max_downloads: Some(1),
            ..SharePolicy::default()
        },
    )
    .await;

    let answer = receiver
        .p2p()
        .send_control_to_node(
            &sender.node_id(),
            &lightning_proto::ControlMessage::AuthorizeShare {
                share_id: once.id,
                password: None,
                requester: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        answer,
        lightning_proto::ControlMessage::AuthorizeResponse { allowed: true, .. }
    ));
    let stored = sender.state.db.get_share(once.id).unwrap().unwrap();
    assert_ne!(stored.status, ShareStatus::Active);

    sender.run_ttl_cleanup_once().await.unwrap();
    assert_eq!(pinned(&sender).await, [once.id], "a lease is still out");

    // The lease ends (here: it runs out; the stored grant and the lease in memory end
    // together): the next round lets go.
    let now = Utc::now();
    sender
        .state
        .db
        .update_share_and_grant(once.id, &receiver.node_id(), |_, grant| {
            if let Some(grant) = grant {
                grant.lease_expires_at = now;
            }
        })
        .unwrap();
    sender.state.authorizer.revoke_scope(once.id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        sender.run_ttl_cleanup_once().await.unwrap();
        if pinned(&sender).await.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the content was never released"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    sender.shutdown().await;
    receiver.shutdown().await;
}

/// What the last run could not release (a share ended behind its back, a crash between
/// seeding and recording a share) is dropped at the next start; active shares keep theirs
/// and their links keep working.
#[tokio::test(flavor = "multi_thread")]
async fn startup_keeps_the_active_shares_content_and_nothing_else() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let key = SecretKey::generate();
    let file = write_payload(&d1.path().join("keep.bin"), 7, 1024 * 1024);
    let other = write_payload(&d1.path().join("other.bin"), 8, 1024 * 1024);

    let first_run = start_on_disk(&lookup, d1.path(), &key).await.unwrap();
    let active = share(&first_run, &file, SharePolicy::default()).await;
    // Same content, ended without the service hearing of it.
    let ended = share(&first_run, &file, SharePolicy::default()).await;
    first_run
        .state
        .db
        .update_share(ended.id, |share| share.status = ShareStatus::Revoked)
        .unwrap();
    // Seeded, never recorded.
    let orphan = first_run.p2p().seed_paths(&[other]).await.unwrap();
    assert_eq!(
        pinned(&first_run).await,
        sorted(vec![active.id, ended.id, orphan.share_id])
    );
    first_run.shutdown().await;
    drop(first_run);

    let second_run = start_on_disk(&lookup, d1.path(), &key).await.unwrap();
    assert_eq!(pinned(&second_run).await, [active.id]);
    eventually("the orphan's data is deleted", || {
        store_bytes(d1.path()) < 2 * 1024 * 1024
    })
    .await;

    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let paths = receiver
        .receive_ticket(&active.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(&paths[0]).unwrap(),
        std::fs::read(&file).unwrap()
    );
    second_run.shutdown().await;
    receiver.shutdown().await;
}

/// A blob store that does not open used to stop the app on every start. It is moved aside,
/// the active shares are seeded again from their files, and the user is told.
#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_blob_store_is_replaced_and_active_shares_come_back() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let key = SecretKey::generate();
    let file = write_payload(&d1.path().join("doc.bin"), 3, 64 * 1024);

    let first_run = start_on_disk(&lookup, d1.path(), &key).await.unwrap();
    assert!(first_run.blob_store_notice().is_none());
    let active = share(&first_run, &file, SharePolicy::default()).await;
    first_run.shutdown().await;
    drop(first_run);

    std::fs::write(d1.path().join("blobs").join("blobs.db"), b"garbage").unwrap();
    let second_run = start_on_disk(&lookup, d1.path(), &key).await.unwrap();
    let Some(crate::events::StartupNotice::BlobStoreReset { backup_path }) =
        second_run.blob_store_notice()
    else {
        panic!("the reset is reported");
    };
    assert!(backup_path.exists());

    let restored = second_run.state.db.get_share(active.id).unwrap().unwrap();
    assert_eq!(restored.status, ShareStatus::Active);
    assert_eq!(pinned(&second_run).await, [active.id]);
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let paths = receiver
        .receive_ticket(&restored.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(&paths[0]).unwrap(),
        std::fs::read(&file).unwrap()
    );
    // The re-seeded share has a new ticket only if the content changed; same file, same hash.
    assert!(matches!(
        LightningTicket::decode_uri(&restored.share_uri).unwrap(),
        LightningTicket::P2pCompact(link) if link.share_id == active.id
    ));
    second_run.shutdown().await;
    receiver.shutdown().await;
}

/// A one-time link that was authorised just before the sender quit: the node that was
/// counted holds a stored grant, so after the restart the share's content is still there
/// (not reclaimed as an ended share's) and that node's download goes through. Anyone else
/// is still refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_used_up_share_with_a_live_grant_survives_a_restart() {
    let lookup = MemoryLookup::new();
    let (d1, d2, d3) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
    let key = SecretKey::generate();
    let file = write_payload(&d1.path().join("once.bin"), 5, 1024 * 1024);

    let first_run = start_on_disk(&lookup, d1.path(), &key).await.unwrap();
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let once = share(
        &first_run,
        &file,
        SharePolicy {
            max_downloads: Some(1),
            ..SharePolicy::default()
        },
    )
    .await;
    let answer = receiver
        .p2p()
        .send_control_to_node(
            &first_run.node_id(),
            &lightning_proto::ControlMessage::AuthorizeShare {
                share_id: once.id,
                password: None,
                requester: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        answer,
        lightning_proto::ControlMessage::AuthorizeResponse { allowed: true, .. }
    ));
    first_run.shutdown().await;
    drop(first_run);

    let second_run = start_on_disk(&lookup, d1.path(), &key).await.unwrap();
    let stored = second_run.state.db.get_share(once.id).unwrap().unwrap();
    assert_eq!(stored.status, ShareStatus::Completed);
    assert_eq!(pinned(&second_run).await, [once.id]);
    // A cleanup round does not take it away either: the grant is the reason to keep it.
    second_run.run_ttl_cleanup_once().await.unwrap();
    assert_eq!(pinned(&second_run).await, [once.id]);

    let stranger = start_desktop(&lookup, d3.path(), "Stranger").await;
    assert!(stranger
        .receive_ticket(&once.share_uri, None, None)
        .await
        .is_err());

    let paths = receiver
        .receive_ticket(&once.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(&paths[0]).unwrap(),
        std::fs::read(&file).unwrap()
    );
    // Delivered: the grant has done its job, and the content goes.
    eventually("the delivered share is closed", || {
        second_run
            .state
            .db
            .list_share_grants(once.id)
            .unwrap()
            .is_empty()
    })
    .await;
    second_run.run_ttl_cleanup_once().await.unwrap();
    assert!(pinned(&second_run).await.is_empty());

    second_run.shutdown().await;
    receiver.shutdown().await;
    stranger.shutdown().await;
}
