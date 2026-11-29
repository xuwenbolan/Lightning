use super::*;
use crate::error::ErrorCode;
use lightning_proto::{ShareMode, SharePolicy};
use tempfile::tempdir;

#[tokio::test]
async fn p2p_background_seeding_survives_full_node_restart() {
    let lookup = MemoryLookup::new();
    let d_sender = tempdir().unwrap();
    let d_recv = tempdir().unwrap();
    let src_file = d_sender.path().join("persistent.txt");
    std::fs::write(&src_file, b"survives restart!").unwrap();

    let key_path = d_sender.path().join("node.key");
    let db_path = d_sender.path().join("lightning.db");
    let blobs_dir = d_sender.path().join("blobs");

    // Boot 1: seed file and persist key + FsStore + SQLite
    let mut cfg = AppConfig::default();
    cfg.bridge.enabled = false;
    let key1 = load_or_create_secret_key(&key_path).unwrap();
    let svc1 = LightningService::start_with_options(
        d_sender.path().to_path_buf(),
        cfg.clone(),
        StateDb::open(&db_path).unwrap(),
        key1,
        StoreConfig::Persistent(blobs_dir.clone()),
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        false,
    )
    .await
    .unwrap();

    let share = svc1
        .create_p2p_share(
            vec![src_file],
            ShareMode::P2pSeeding,
            SharePolicy::default(),
        )
        .await
        .unwrap();
    let original_node_id = svc1.node_id();
    // Simulate app exit / update restart. The real app calls `shutdown()` on exit, which
    // closes the FsStore and releases its redb lock; a bare `drop` leaves the store actor
    // running and the in-process restart below races for that lock.
    svc1.shutdown().await;
    drop(svc1);

    // Boot 2: restart from SAME data_dir (same node.key, same SQLite, same FsStore)
    let key2 = load_or_create_secret_key(&key_path).unwrap();
    let svc1_restarted = LightningService::start_with_options(
        d_sender.path().to_path_buf(),
        cfg,
        StateDb::open(&db_path).unwrap(),
        key2,
        StoreConfig::Persistent(blobs_dir),
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        false,
    )
    .await
    .unwrap();
    assert_eq!(svc1_restarted.node_id(), original_node_id);

    let mut cfg_r = AppConfig::default();
    cfg_r.bridge.enabled = false;
    let svc_recv = LightningService::start_with_options(
        d_recv.path().to_path_buf(),
        cfg_r,
        StateDb::open_in_memory().unwrap(),
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        false,
    )
    .await
    .unwrap();

    // Update lookup with restarted sender's fresh loopback address
    lookup.add_endpoint_info(svc1_restarted.p2p().endpoint_addr());
    lookup.add_endpoint_info(svc_recv.p2p().endpoint_addr());

    // Receiver uses the share URI generated BEFORE the restart (rewriting endpoint addr via lookup)
    let out_dir = d_recv.path().join("out");
    let files = svc_recv
        .receive_ticket(&share.share_uri, None, Some(out_dir.clone()))
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(
        std::fs::read(out_dir.join("persistent.txt")).unwrap(),
        b"survives restart!"
    );
}

/// A receiver should learn why a link no longer works, not just that it does not.
#[tokio::test]
async fn a_share_that_ended_tells_the_receiver_how() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let file = d1.path().join("a.txt");
    std::fs::write(&file, b"a").unwrap();
    let share = |policy: SharePolicy| {
        let (sender, file) = (sender.clone(), file.clone());
        async move {
            sender
                .create_p2p_share(vec![file], ShareMode::P2pInstant, policy)
                .await
                .unwrap()
        }
    };
    let receive = |uri: String, password: Option<&'static str>| {
        let receiver = receiver.clone();
        async move {
            receiver
                .receive_ticket(&uri, password.map(String::from), None)
                .await
                .map_err(|err| ErrorCode::of(&err))
        }
    };

    // One-time link, used: every later attempt hears that the limit is reached.
    let once = share(SharePolicy {
        burn_after_read: true,
        ..Default::default()
    })
    .await;
    assert!(receive(once.share_uri.clone(), None).await.is_ok());
    // Until the sender has heard that the files arrived, the node that was counted may
    // still come back for them (to resume); after that the link is spent for it too.
    for _ in 0..500 {
        if sender
            .state
            .db
            .list_share_grants(once.id)
            .unwrap()
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    for _ in 0..2 {
        assert_eq!(
            receive(once.share_uri.clone(), None).await.unwrap_err(),
            ErrorCode::DownloadLimitReached
        );
    }

    // Expired: the same answer on the request that notices it and on the ones after.
    let expiring = share(SharePolicy::default()).await;
    sender
        .state
        .db
        .update_share(expiring.id, |s| {
            s.policy.expires_at = Some(Utc::now() - chrono::TimeDelta::seconds(1));
        })
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            receive(expiring.share_uri.clone(), None).await.unwrap_err(),
            ErrorCode::ShareExpired
        );
    }

    let revoked = share(SharePolicy::default()).await;
    assert!(sender.revoke_share(revoked.id).await.unwrap());
    assert_eq!(
        receive(revoked.share_uri.clone(), None).await.unwrap_err(),
        ErrorCode::ShareRevoked
    );

    // Password: asked for when missing or left blank, rejected when wrong.
    let locked = share(SharePolicy {
        password_hash: Some(lightning_crypto::hash_password("pw123").unwrap()),
        ..Default::default()
    })
    .await;
    assert_eq!(
        receive(locked.share_uri.clone(), None).await.unwrap_err(),
        ErrorCode::PasswordRequired
    );
    assert_eq!(
        receive(locked.share_uri.clone(), Some(""))
            .await
            .unwrap_err(),
        ErrorCode::PasswordRequired
    );
    assert_eq!(
        receive(locked.share_uri.clone(), Some("guess"))
            .await
            .unwrap_err(),
        ErrorCode::WrongPassword
    );
    assert!(receive(locked.share_uri.clone(), Some("pw123"))
        .await
        .is_ok());

    for svc in [sender, receiver] {
        svc.shutdown().await;
    }
}

/// The slow parts a UI calls run off the async workers (BC-28): the password hash and the
/// diagnostics bundle.
#[tokio::test]
async fn hashing_a_password_and_exporting_diagnostics_do_not_block_the_runtime() {
    let hash = LightningService::hash_share_password("correct horse".into())
        .await
        .unwrap();
    assert!(lightning_crypto::verify_password("correct horse", &hash));
    assert!(!lightning_crypto::verify_password("wrong", &hash));

    let lookup = MemoryLookup::new();
    let dir = tempfile::tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let dest = dir.path().join("out/diagnostics.zip");
    let size = svc.export_diagnostics_async(dest.clone()).await.unwrap();
    assert_eq!(size, std::fs::metadata(&dest).unwrap().len());
    svc.shutdown().await;
}
