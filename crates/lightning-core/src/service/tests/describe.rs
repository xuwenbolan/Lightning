//! "What is this link?" before a download: `describe_link` asks the sender, which counts
//! nothing, leases nothing and tells a password share's files to nobody.

use super::*;
use lightning_proto::{LinkKind, ShareMode, SharePolicy, ShareRecord};
use tempfile::tempdir;

async fn share_file(
    svc: &LightningService,
    dir: &std::path::Path,
    policy: SharePolicy,
) -> ShareRecord {
    let file = dir.join("holiday.jpg");
    std::fs::write(&file, vec![7u8; 4096]).unwrap();
    svc.create_p2p_share(vec![file], ShareMode::P2pSeeding, policy)
        .await
        .unwrap()
}

fn code_of(err: &anyhow::Error) -> ErrorCode {
    ErrorCode::of(err)
}

#[tokio::test]
async fn a_link_is_described_by_its_sender_without_counting_a_download() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Anna's Mac").await;
    let receiver = start_desktop(&lookup, d2.path(), "PC").await;
    let once = share_file(
        &sender,
        d1.path(),
        SharePolicy {
            max_downloads: Some(1),
            ..SharePolicy::default()
        },
    )
    .await;

    // Pasted with the message it came in.
    let described = receiver
        .describe_link(&format!("for you: {} enjoy", once.share_uri))
        .await
        .unwrap();
    assert_eq!(described.share_id, once.id);
    assert_eq!(described.kind, LinkKind::P2p);
    assert_eq!(described.name.as_deref(), Some("holiday.jpg"));
    assert_eq!(described.total_bytes, Some(4096));
    assert_eq!(described.file_count, Some(1));
    assert_eq!(
        described.sender.map(|s| s.name).as_deref(),
        Some("Anna's Mac")
    );
    assert!(!described.own && !described.requires_password && !described.from_link_only);

    // Asking used up nothing: the one download is still there.
    let stored = sender.state.db.get_share(once.id).unwrap().unwrap();
    assert_eq!(stored.downloads, 0);
    assert!(sender
        .state
        .db
        .list_share_grants(once.id)
        .unwrap()
        .is_empty());
    let paths = receiver
        .receive_ticket(&once.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&paths[0]).unwrap().len(), 4096);

    // Now it is used up, for everybody else.
    let d3 = tempdir().unwrap();
    let late = start_desktop(&lookup, d3.path(), "Late").await;
    let err = late.describe_link(&once.share_uri).await.unwrap_err();
    assert_eq!(code_of(&err), ErrorCode::DownloadLimitReached);

    // On the sender itself, its own link, used up or not.
    let own = sender.describe_link(&once.share_uri).await.unwrap();
    assert!(own.own);
    assert_eq!(own.name.as_deref(), Some("holiday.jpg"));

    for svc in [sender, receiver, late] {
        svc.shutdown().await;
    }
}

#[tokio::test]
async fn a_password_share_tells_nothing_about_its_files_and_ended_ones_say_why() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Mac").await;
    let receiver = start_desktop(&lookup, d2.path(), "PC").await;
    let secret = share_file(
        &sender,
        d1.path(),
        SharePolicy {
            password_hash: Some(lightning_crypto::hash_password("open sesame").unwrap()),
            ..SharePolicy::default()
        },
    )
    .await;
    let described = receiver.describe_link(&secret.share_uri).await.unwrap();
    assert!(described.requires_password);
    assert_eq!(
        (described.name, described.total_bytes, described.file_count),
        (None, None, None)
    );

    let open = share_file(&sender, d1.path(), SharePolicy::default()).await;
    let own = sender.describe_link(&open.share_uri).await.unwrap();
    assert!(own.own);
    assert_eq!(own.name.as_deref(), Some("holiday.jpg"));

    assert!(sender.revoke_share(open.id).await.unwrap());
    let err = receiver.describe_link(&open.share_uri).await.unwrap_err();
    assert_eq!(code_of(&err), ErrorCode::ShareRevoked);

    // A direct send exists only for its audience.
    sender
        .state
        .db
        .update_share(secret.id, |share| {
            share.audience_node_id = Some("someone-else".into())
        })
        .unwrap();
    let err = receiver.describe_link(&secret.share_uri).await.unwrap_err();
    assert_eq!(code_of(&err), ErrorCode::ShareNotFound);

    let err = receiver.describe_link("no link in here").await.unwrap_err();
    assert_eq!(code_of(&err), ErrorCode::InvalidTicket);

    sender.shutdown().await;
    receiver.shutdown().await;
}
