//! The `Cloud` link and `ShareRecord.storage_id`: what a link carries for each kind of
//! backend, who can receive it, and that a copy is deleted on the backend it went to.

use super::*;
use crate::config::{StorageBackendConfig, StorageKind};
use crate::error::ErrorCode;
use crate::service::cloud::ALLOW_LOCAL_FETCH;
use lightning_proto::{
    ArchiveEncryption, CloudSource, LightningTicket, RemoteCleanupState, SharePolicy,
};
use lightning_storage::testing::MockOpenList;
use std::path::Path;
use tempfile::tempdir;
use uuid::Uuid;

/// Add `mock` as a backend of `kind` (made the default) the way Settings does.
async fn add_backend(svc: &LightningService, mock: &MockOpenList, kind: StorageKind) -> Uuid {
    let settings = mock.config();
    let saved = svc
        .save_storage_backend(
            StorageBackendConfig {
                kind,
                endpoint_url: settings.endpoint_url,
                username: settings.username,
                ..Default::default()
            },
            Some(settings.password),
            true,
        )
        .await
        .unwrap();
    saved.default.unwrap()
}

fn file_in(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path
}

fn no_credentials_in(uri: &str, mock: &MockOpenList) {
    let ticket = LightningTicket::decode_uri(uri).unwrap();
    let json = serde_json::to_string(&ticket).unwrap();
    let settings = mock.config();
    assert!(
        !json.contains(&format!("\"{}\"", settings.password)),
        "{json}"
    );
    // No user name or password in an address either (`user:pw@host`).
    assert!(!json.contains('@'), "{json}");
}

#[tokio::test(flavor = "current_thread")]
async fn an_openlist_archive_is_a_cloud_link_anyone_can_receive() {
    ALLOW_LOCAL_FETCH.set(true);
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let id = add_backend(&sender, &mock, StorageKind::Openlist).await;

    let src = file_in(&d1.path().join("src"), "a.txt", b"hello cloud");
    let share = sender
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    assert_eq!(share.storage_id, Some(id));
    let LightningTicket::Cloud {
        source: CloudSource::Link { parts, .. },
        key_b64: Some(_),
        ..
    } = LightningTicket::decode_uri(&share.share_uri).unwrap()
    else {
        panic!("{}", share.share_uri)
    };
    assert_eq!(parts.len(), 1);
    no_credentials_in(&share.share_uri, &mock);

    // No backend at all on the receiving side.
    let paths = receiver
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"hello cloud");
}

#[tokio::test]
async fn a_webdav_archive_is_for_devices_with_the_same_account_only() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let (d1, d2, d3) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let own_device = start_desktop(&lookup, d2.path(), "Laptop").await;
    let stranger = start_desktop(&lookup, d3.path(), "Stranger").await;
    add_backend(&sender, &mock, StorageKind::Webdav).await;
    add_backend(&own_device, &mock, StorageKind::Webdav).await;

    // Plain WebDAV cannot issue links, so there is no plain archive to hand out.
    let src = file_in(&d1.path().join("src"), "a.txt", b"own devices");
    let err = sender
        .create_cloud_archive(
            vec![src.clone()],
            ArchiveEncryption::PlainDirect,
            SharePolicy::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidInput);

    let share = sender
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    let LightningTicket::Cloud {
        source: CloudSource::OwnBackend { backend_fp, .. },
        ..
    } = LightningTicket::decode_uri(&share.share_uri).unwrap()
    else {
        panic!("{}", share.share_uri)
    };
    assert!(!backend_fp.is_empty());
    no_credentials_in(&share.share_uri, &mock);
    assert!(!share.cloud.as_ref().unwrap().public_link);

    let paths = own_device
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"own devices");

    let err = stranger
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::LinkNeedsAccount);
}

/// Changing the default backend after sharing does not send the delete elsewhere (P3).
#[tokio::test]
async fn a_copy_is_deleted_on_the_backend_it_was_uploaded_to() {
    let first = MockOpenList::start().await;
    let second = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Sender").await;
    let first_id = add_backend(&svc, &first, StorageKind::Openlist).await;

    let src = file_in(&dir.path().join("src"), "a.txt", b"x");
    let share = svc
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    assert_eq!(share.storage_id, Some(first_id));
    assert_eq!(first.file_paths().len(), 1);

    let second_id = add_backend(&svc, &second, StorageKind::Openlist).await;
    assert_ne!(second_id, first_id);
    assert_eq!(svc.config().storage.default, Some(second_id));
    second.forget_requests();

    svc.revoke_share(share.id).await.unwrap();
    assert!(first.file_paths().is_empty(), "deleted where it was");
    assert_eq!(second.count("DELETE"), 0, "nothing sent to the new default");
    let row = svc.state.db.get_share(share.id).unwrap().unwrap();
    assert_eq!(row.cloud.and_then(|c| c.cleanup), None);
}

/// A share whose backend was deleted cannot be cleaned up, and says so; adding the same
/// account again lets the copy be deleted after all.
#[tokio::test]
async fn a_copy_whose_backend_was_removed_waits_for_that_account() {
    let mock = MockOpenList::start().await;
    let other = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Sender").await;
    let id = add_backend(&svc, &mock, StorageKind::Openlist).await;
    let src = file_in(&dir.path().join("src"), "a.txt", b"x");
    let share = svc
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();

    svc.delete_storage_backend(id).await.unwrap();
    add_backend(&svc, &other, StorageKind::Openlist).await;
    other.forget_requests();
    svc.revoke_share(share.id).await.unwrap();
    let cleanup = svc
        .state
        .db
        .get_share(share.id)
        .unwrap()
        .unwrap()
        .cloud
        .and_then(|c| c.cleanup)
        .unwrap();
    assert_eq!(cleanup.state, RemoteCleanupState::Abandoned);
    assert_eq!(other.count("DELETE"), 0, "never deleted on another account");
    assert_eq!(mock.file_paths().len(), 1);

    // The same account again, under a new id.
    add_backend(&svc, &mock, StorageKind::Openlist).await;
    assert_eq!(svc.run_cloud_cleanup_once().await, 1);
    assert!(mock.file_paths().is_empty());
}

#[test]
fn cloud_links_and_the_links_of_0_1_0_both_decode() {
    let share_id = Uuid::new_v4();
    for ticket in [
        LightningTicket::Cloud {
            share_id,
            file_name: "a.txt".into(),
            is_zip: false,
            total_bytes: 3,
            source: CloudSource::Link {
                parts: vec!["https://pan.example.com/d/x.lenc?sign=abc".into()],
                expires_at: None,
                remote_path: Some(format!("{share_id}.lenc")),
            },
            key_b64: Some("a2V5".into()),
        },
        LightningTicket::Cloud {
            share_id,
            file_name: "a.txt".into(),
            is_zip: false,
            total_bytes: 3,
            source: CloudSource::OwnBackend {
                backend_fp: "0123abcd".into(),
                remote_path: format!("{share_id}.lenc"),
            },
            key_b64: Some("a2V5".into()),
        },
        LightningTicket::OpenListE2ee {
            share_id,
            remote_path: format!("{share_id}.lenc"),
            key_b64: "a2V5".into(),
            file_name: "a.txt".into(),
            is_zip: false,
            total_bytes: 3,
            fetch_url: None,
            fetch_parts: Vec::new(),
        },
    ] {
        let uri = ticket.encode_uri().unwrap();
        assert_eq!(LightningTicket::decode_uri(&uri).unwrap(), ticket);
        assert_eq!(ticket.share_id(), share_id);
    }
}
