//! Archiving to OpenList and receiving from it, against the in-process mock server.

use super::*;
use crate::error::ErrorCode;
use crate::service::cloud::ALLOW_LOCAL_FETCH;
use chrono::Duration as ChronoDuration;
use lightning_proto::{
    ArchiveEncryption, CloudSource, LightningTicket, RemoteCleanupState, ShareControlScope,
    ShareMode, SharePolicy, ShareRecord, ShareStatus, TransferDirection, TransferState,
};
use lightning_storage::testing::MockOpenList;
use lightning_storage::OpenListConfig;
use std::path::Path;
use std::time::Duration;
use tempfile::tempdir;
use uuid::Uuid;

async fn desktop_with_storage(
    lookup: &MemoryLookup,
    dir: &Path,
    name: &str,
    openlist: Option<OpenListConfig>,
) -> Arc<LightningService> {
    let svc = start_desktop(lookup, dir, name).await;
    if let Some(openlist) = openlist {
        set_storage(&svc, openlist);
    }
    svc
}

fn set_storage(svc: &LightningService, openlist: OpenListConfig) {
    svc.state.use_storage_for_test(&openlist);
}

fn file_in(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path
}

fn names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn with_file_name(share_uri: &str, name: &str) -> String {
    let mut ticket = LightningTicket::decode_uri(share_uri).unwrap();
    let LightningTicket::Cloud { file_name, .. } = &mut ticket else {
        panic!("not a cloud link: {ticket:?}");
    };
    *file_name = name.into();
    ticket.encode_uri().unwrap()
}

/// The same archive as 0.1.0 linked it: without a download address, so only the sender's
/// account can fetch it.
fn without_fetch_url(share_uri: &str) -> String {
    match LightningTicket::decode_uri(share_uri).unwrap() {
        LightningTicket::Cloud {
            share_id,
            file_name,
            is_zip,
            total_bytes,
            source:
                lightning_proto::CloudSource::Link {
                    remote_path: Some(remote_path),
                    ..
                },
            key_b64: Some(key_b64),
        } => LightningTicket::OpenListE2ee {
            share_id,
            remote_path,
            key_b64,
            file_name,
            is_zip,
            total_bytes,
            fetch_url: None,
            fetch_parts: Vec::new(),
        },
        other => panic!("not an E2EE link: {other:?}"),
    }
    .encode_uri()
    .unwrap()
}

fn cleanup_of(svc: &LightningService, id: Uuid) -> Option<lightning_proto::RemoteCleanup> {
    svc.state
        .db
        .get_share(id)
        .unwrap()
        .unwrap()
        .cloud
        .and_then(|o| o.cleanup)
}

/// The usual case D4 is about: someone with nothing but the link receives it, through the
/// address the server signed, without any OpenList account of their own.
#[tokio::test]
async fn a_receiver_without_an_openlist_account_receives_an_encrypted_link() {
    ALLOW_LOCAL_FETCH.set(true);
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = desktop_with_storage(&lookup, d1.path(), "Sender", Some(mock.config())).await;
    let receiver = desktop_with_storage(&lookup, d2.path(), "Receiver", None).await;

    let src = file_in(
        &d1.path().join("src"),
        "notes.txt",
        b"for anyone with the link",
    );
    let share = sender
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    assert!(share.cloud.as_ref().unwrap().public_link);
    mock.forget_requests();

    let paths = receiver
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(paths, [d2.path().join("dl/notes.txt")]);
    assert_eq!(
        std::fs::read(&paths[0]).unwrap(),
        b"for anyone with the link"
    );
    // Nothing that went to the server carried credentials: the receiver has none to send.
    assert!(mock.requests().iter().all(|r| r.authorization.is_none()));

    let row = &receiver.list_transfers(10).unwrap()[0];
    assert_eq!(row.state, TransferState::Completed);
    assert_eq!(row.bytes_done, 24);
    assert_eq!(receiver.state.transfers.active.count(), 0);
}

/// Links made by 0.1.0 have no download address. They still work for a device with the
/// sender's account, and fail with a code that says what is missing for anyone else.
#[tokio::test]
async fn a_link_without_a_download_address_needs_the_senders_account() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = desktop_with_storage(&lookup, d1.path(), "Sender", Some(mock.config())).await;
    let receiver = desktop_with_storage(&lookup, d2.path(), "Receiver", None).await;

    let src = file_in(&d1.path().join("src"), "old.txt", b"from an old link");
    let share = sender
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    let old_style = without_fetch_url(&share.share_uri);

    let err = receiver
        .receive_ticket(&old_style, None, None)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::LinkNeedsAccount, "{err:#}");
    assert_eq!(
        receiver.list_transfers(1).unwrap()[0].error_code.as_deref(),
        Some("link_needs_account")
    );

    // Another account on the same server does not have the object.
    let mut other_account = mock.config();
    other_account.base_dir = "someone-else".into();
    set_storage(&receiver, other_account);
    let err = receiver
        .receive_ticket(&old_style, None, None)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::ShareNotFound, "{err:#}");

    // The sender's own account does.
    set_storage(&receiver, mock.config());
    let paths = receiver
        .receive_ticket(&old_style, None, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"from an old link");
}

/// The name in a link is the author's choice. It can neither leave the download folder
/// nor replace a file that is already there.
#[tokio::test]
async fn a_hostile_file_name_in_a_link_stays_in_the_download_folder() {
    ALLOW_LOCAL_FETCH.set(true);
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = desktop_with_storage(&lookup, d1.path(), "Sender", Some(mock.config())).await;
    let receiver = desktop_with_storage(&lookup, d2.path(), "Receiver", None).await;
    let dl = d2.path().join("dl");
    file_in(&dl, "escaped.txt", b"mine");
    let outside = d2.path().join("escaped.txt");

    let src = file_in(&d1.path().join("src"), "payload.txt", b"attacker content");
    let share = sender
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();

    let absolute = outside.to_string_lossy().into_owned();
    for hostile in ["../escaped.txt", absolute.as_str(), "..\\escaped.txt"] {
        let ticket = with_file_name(&share.share_uri, hostile);
        let paths = receiver.receive_ticket(&ticket, None, None).await.unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].parent(), Some(dl.as_path()), "{hostile}");
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"attacker content");
    }
    assert!(!outside.exists());
    assert_eq!(std::fs::read(dl.join("escaped.txt")).unwrap(), b"mine");
    assert_eq!(
        names(&dl),
        [
            "escaped (2).txt",
            "escaped (3).txt",
            "escaped (4).txt",
            "escaped.txt"
        ]
    );

    // A link whose key does not fit leaves nothing behind, not even an empty file.
    let mut wrong_key = LightningTicket::decode_uri(&share.share_uri).unwrap();
    let LightningTicket::Cloud { key_b64, .. } = &mut wrong_key else {
        panic!("{wrong_key:?}");
    };
    *key_b64 = Some(lightning_crypto::encode_key(
        &lightning_crypto::generate_key(),
    ));
    let wrong_key = wrong_key.encode_uri().unwrap();
    let err = receiver
        .receive_ticket(&wrong_key, None, None)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::DecryptFailed, "{err:#}");
    assert_eq!(names(&dl).len(), 4);
}

/// Archiving shows up in Activity while it runs, and the share describes what was shared.
#[tokio::test]
async fn archiving_shows_progress_and_records_the_real_size() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = desktop_with_storage(&lookup, dir.path(), "Sender", Some(mock.config())).await;
    let folder = dir.path().join("src/photos");
    file_in(&folder, "a.txt", &[b'a'; 3000]);
    file_in(&folder.join("sub"), "b.txt", &[b'b'; 2000]);

    let mut events = svc.subscribe();
    let policy = SharePolicy {
        password_hash: Some("an argon2 hash nobody will ever check".into()),
        max_downloads: Some(1),
        ..Default::default()
    };
    let share = svc
        .create_cloud_archive(vec![folder.clone()], ArchiveEncryption::E2ee, policy)
        .await
        .unwrap();

    assert_eq!(share.name, "photos.zip");
    assert_eq!(share.total_bytes, 5000, "plain bytes, not the ciphertext");
    assert_eq!(share.file_count, 2, "files inside the folder");
    assert_eq!(share.control_scope, ShareControlScope::CloudNative);
    // Nothing would enforce these, so the share must not claim them.
    assert_eq!(share.policy.password_hash, None);
    assert_eq!(share.policy.max_downloads, None);

    let mut progress = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let AppEvent::TransferProgress(row) = event {
            assert_eq!(row.direction, TransferDirection::Send);
            progress.push(row);
        }
    }
    // The row is there from the start; how many progress rows a transfer this small gets
    // depends on timing (Activity samples a few times a second), but none of them says the
    // transfer ended before it did, and the upload (not the packing, which is "preparing")
    // is on the OpenList channel.
    let (last, running) = progress.split_last().unwrap();
    assert!(!running.is_empty(), "{progress:?}");
    assert!(
        running.iter().all(|row| !row.state.is_terminal()),
        "{progress:?}"
    );
    assert!(running
        .iter()
        .filter(|row| row.state == TransferState::Transferring && row.phase.is_none())
        .all(|row| row.channel == lightning_proto::ChannelKind::Cloud));
    assert_eq!(last.state, TransferState::Completed);
    assert_eq!(last.total_bytes, 5000);
    assert!(progress.iter().all(|row| row.task_id == last.task_id));
    assert_eq!(svc.state.transfers.active.count(), 0);
    // The plaintext ZIP is gone from the temp folder.
    assert!(names(&dir.path().join("tmp")).is_empty());
}

/// An upload whose share cannot be stored is removed again: otherwise it would sit on
/// OpenList with nothing that knows about it, and nothing would ever delete it.
#[tokio::test]
async fn an_archive_that_cannot_be_recorded_leaves_nothing_on_the_server() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    let svc = start_desktop_with(
        &lookup,
        dir.path(),
        "Sender",
        StateDb::open(&db_path).unwrap(),
        StoreConfig::InMemory,
    )
    .await
    .unwrap();
    set_storage(&svc, mock.config());
    rusqlite::Connection::open(&db_path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_new_shares BEFORE INSERT ON shares
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();

    for encryption in [ArchiveEncryption::E2ee, ArchiveEncryption::PlainDirect] {
        let src = file_in(&dir.path().join("src"), "a.txt", b"orphan?");
        svc.create_cloud_archive(vec![src], encryption, SharePolicy::default())
            .await
            .unwrap_err();
        let leftovers: Vec<_> = mock
            .file_paths()
            .into_iter()
            .chain(mock.dir_paths())
            .filter(|p| p != "lightning-drop")
            .collect();
        assert!(leftovers.is_empty(), "{encryption:?}: {leftovers:?}");
    }
    let row = &svc.list_transfers(1).unwrap()[0];
    assert_eq!(row.state, TransferState::Failed);
    assert_eq!(svc.state.transfers.active.count(), 0);
}

/// "Stop sharing" is truthful: while the server has not confirmed the delete, the share
/// says so, and the delete is retried until it works.
#[tokio::test]
async fn a_failed_delete_stays_pending_and_is_retried_until_the_copy_is_gone() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = desktop_with_storage(&lookup, dir.path(), "Sender", Some(mock.config())).await;
    let src = file_in(&dir.path().join("src"), "public.txt", b"a public link");
    let share = svc
        .create_cloud_archive(
            vec![src],
            ArchiveEncryption::PlainDirect,
            SharePolicy::default(),
        )
        .await
        .unwrap();
    let stored_at = format!("lightning-drop/{}", share.remote_path.clone().unwrap());
    assert!(mock.file(&stored_at).is_some());

    mock.set(|m| m.fail_deletes = 2);
    let mut events = svc.subscribe();
    assert!(svc.revoke_share(share.id).await.unwrap());

    let stored = svc.state.db.get_share(share.id).unwrap().unwrap();
    assert_eq!(stored.status, ShareStatus::Revoked);
    let cleanup = cleanup_of(&svc, share.id).expect("the copy is still there");
    assert_eq!(cleanup.state, RemoteCleanupState::Pending);
    assert_eq!(cleanup.attempts, 1);
    assert_eq!(cleanup.last_error.as_deref(), Some("openlist_error"));
    assert!(mock.file(&stored_at).is_some());
    // The UI hears about the pending state.
    let mut saw_pending = false;
    while let Ok(event) = events.try_recv() {
        if let AppEvent::ShareUpdated(row) = event {
            saw_pending |= row.cloud.and_then(|o| o.cleanup).is_some();
        }
    }
    assert!(saw_pending);

    // Not before its backoff is over ...
    assert_eq!(svc.run_cloud_cleanup_once().await, 0);
    assert_eq!(mock.count("DELETE"), 1);
    // ... then it fails once more, waiting longer ...
    let later = Utc::now() + ChronoDuration::minutes(2);
    assert_eq!(svc.state.run_cloud_cleanup_at(later).await, 0);
    let cleanup = cleanup_of(&svc, share.id).unwrap();
    assert_eq!(cleanup.attempts, 2);
    assert!(cleanup.next_attempt_at.unwrap() > later + ChronoDuration::minutes(1));
    // ... and succeeds.
    let much_later = Utc::now() + ChronoDuration::hours(1);
    assert_eq!(svc.state.run_cloud_cleanup_at(much_later).await, 1);
    assert_eq!(cleanup_of(&svc, share.id), None);
    // The whole folder the plain archive had is gone, not just the file.
    assert!(mock.file_paths().is_empty(), "{:?}", mock.file_paths());
    assert_eq!(mock.dir_paths(), ["lightning-drop"]);

    // Nothing is left to do, so nothing is sent.
    mock.forget_requests();
    assert_eq!(svc.state.run_cloud_cleanup_at(much_later).await, 0);
    assert!(mock.requests().is_empty());
}

/// Settings that no longer reach the account a copy is on: retrying is pointless, but the
/// share keeps saying the copy may remain, and the delete happens once they are put back.
#[tokio::test]
async fn a_copy_on_an_account_that_is_no_longer_configured_is_not_forgotten() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = desktop_with_storage(&lookup, dir.path(), "Sender", Some(mock.config())).await;
    let src = file_in(&dir.path().join("src"), "a.txt", b"x");
    let share = svc
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();

    set_storage(&svc, OpenListConfig::default());
    svc.revoke_share(share.id).await.unwrap();
    let cleanup = cleanup_of(&svc, share.id).unwrap();
    assert_eq!(cleanup.state, RemoteCleanupState::Abandoned);
    assert_eq!(
        cleanup.last_error.as_deref(),
        Some("openlist_not_configured")
    );

    // Another account answers "not found" for everything; that proves nothing.
    let mut other = mock.config();
    other.base_dir = "someone-else".into();
    set_storage(&svc, other);
    assert_eq!(svc.run_cloud_cleanup_once().await, 0);
    assert_eq!(mock.count("DELETE"), 0);
    assert!(cleanup_of(&svc, share.id).is_some());

    set_storage(&svc, mock.config());
    assert_eq!(svc.run_cloud_cleanup_once().await, 1);
    assert_eq!(cleanup_of(&svc, share.id), None);
    assert!(mock.file_paths().is_empty());
}

fn expired_archive(remote_path: &str) -> ShareRecord {
    let id = Uuid::new_v4();
    ShareRecord {
        id,
        mode: ShareMode::CloudArchive,
        control_scope: ShareControlScope::CloudNative,
        name: "a.txt".into(),
        source_paths: vec![],
        total_bytes: 1,
        file_count: 1,
        policy: SharePolicy {
            expires_at: Some(Utc::now() - ChronoDuration::hours(1)),
            ..Default::default()
        },
        downloads: 0,
        status: ShareStatus::Active,
        share_uri: String::new(),
        blob_hash: None,
        remote_path: Some(remote_path.replace("{id}", &id.to_string())),
        encryption: Some(ArchiveEncryption::E2ee),
        created_at: Utc::now() - ChronoDuration::hours(2),
        origin: Default::default(),
        audience_node_id: None,
        skipped_entries: 0,
        storage_id: None,
        cloud: None,
    }
}

/// A share that expired while the app was closed, on a server that no longer answers:
/// starting must not wait for it. The expiry itself is recorded right away; the delete
/// happens in the background.
#[tokio::test]
async fn startup_does_not_wait_for_a_server_that_stalls() {
    let mock = MockOpenList::start().await;
    mock.set(|m| m.stall = true);
    let dir = tempdir().unwrap();
    let db = StateDb::open_in_memory().unwrap();
    // Written by 0.1.0: no OpenList state in the row.
    let share = expired_archive("{id}.lenc");
    db.upsert_share(&share).unwrap();

    let mut cfg = AppConfig::default();
    cfg.bridge.enabled = false;
    cfg.download_dir = dir.path().join("dl");
    // As 0.1.0 wrote it: moved into [storage] and the secret store on the way up.
    cfg.legacy_openlist = Some(mock.config());
    let started = tokio::time::timeout(
        Duration::from_secs(5),
        LightningService::start_with_options(
            dir.path().to_path_buf(),
            cfg,
            db,
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(MemoryLookup::new()),
            false,
        ),
    )
    .await
    .expect("startup waited for the OpenList server")
    .unwrap();

    let stored = started.state.db.get_share(share.id).unwrap().unwrap();
    assert_eq!(stored.status, ShareStatus::Expired);
    assert_eq!(
        stored.cloud.and_then(|o| o.cleanup).map(|c| c.state),
        Some(RemoteCleanupState::Pending)
    );
    let cfg = started.config();
    assert_eq!(cfg.legacy_openlist, None);
    assert!(cfg.storage.is_configured());
}

/// An address that cannot work is refused when it is saved, not when it is first used.
#[tokio::test]
async fn an_unusable_storage_address_is_refused_when_saved() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Mac").await;
    let typo = crate::config::StorageBackendConfig {
        endpoint_url: "nas.local:5244/dav".into(),
        ..Default::default()
    };
    let err = svc
        .save_storage_backend(typo.clone(), None, true)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidConfig);
    assert!(svc.config().storage.backends.is_empty());

    let err = svc.test_storage(typo, None).await.unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidConfig);
}

/// A storage address saved by an earlier version that this one refuses (cleartext to the
/// internet) does not block saving the other settings: `update_config` leaves storage alone.
/// Changing the backend to another bad value is refused.
#[tokio::test]
async fn a_refused_storage_address_from_before_does_not_block_other_settings() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Mac").await;
    let legacy = "http://alist.example.com/dav";
    let backend = crate::config::StorageBackendConfig {
        id: Uuid::new_v4(),
        endpoint_url: legacy.into(),
        ..Default::default()
    };
    {
        let mut cfg = svc.state.config.write().unwrap();
        cfg.storage.backends.push(backend.clone());
        cfg.storage.default = Some(backend.id);
    }

    let mut cfg = svc.config();
    cfg.clipboard.enabled = !cfg.clipboard.enabled;
    // Whatever the payload says about storage does not count.
    cfg.storage = Default::default();
    svc.update_config(cfg.clone()).unwrap();
    assert_eq!(svc.config().clipboard.enabled, cfg.clipboard.enabled);
    assert_eq!(svc.config().storage.default, Some(backend.id));

    let other = crate::config::StorageBackendConfig {
        endpoint_url: "http://other.example.com/dav".into(),
        ..backend
    };
    let err = svc
        .save_storage_backend(other, None, true)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidConfig);
    assert_eq!(svc.config().storage.backends[0].endpoint_url, legacy);
}

/// A share stopped while OpenList was not configured, archived before shares remembered
/// their account, is deleted once OpenList is configured again (as it would have been had
/// the settings been there when it stopped).
#[tokio::test]
async fn an_old_share_parked_without_settings_is_deleted_once_they_are_back() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = desktop_with_storage(&lookup, dir.path(), "Sender", Some(mock.config())).await;
    let src = file_in(&dir.path().join("src"), "a.txt", b"x");
    let share = svc
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    // As written by 0.1.0: no cloud state and no backend id in the row.
    let mut old = svc.state.db.get_share(share.id).unwrap().unwrap();
    old.cloud = None;
    old.storage_id = None;
    svc.state.db.upsert_share(&old).unwrap();

    set_storage(&svc, OpenListConfig::default());
    svc.revoke_share(share.id).await.unwrap();
    let cleanup = cleanup_of(&svc, share.id).unwrap();
    assert_eq!(cleanup.state, RemoteCleanupState::Abandoned);

    set_storage(&svc, mock.config());
    assert_eq!(svc.run_cloud_cleanup_once().await, 1);
    assert_eq!(cleanup_of(&svc, share.id), None);
    assert!(mock.file_paths().is_empty());
}

/// The connection check says whether links will work for other people.
#[tokio::test]
async fn the_connection_check_reports_whether_links_can_be_signed() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Mac").await;

    let settings = mock.config();
    let backend = crate::config::StorageBackendConfig {
        endpoint_url: settings.endpoint_url.clone(),
        username: settings.username.clone(),
        ..Default::default()
    };
    let check = svc
        .test_storage(backend.clone(), Some(settings.password.clone()))
        .await
        .unwrap();
    assert!(check.public_links);
    assert!(
        check.cleartext_http,
        "the mock speaks plain http on 127.0.0.1"
    );
    // Plain WebDAV cannot sign links, whatever the server is.
    let webdav = crate::config::StorageBackendConfig {
        kind: crate::config::StorageKind::Webdav,
        ..backend.clone()
    };
    let check = svc
        .test_storage(webdav, Some(settings.password.clone()))
        .await
        .unwrap();
    assert!(!check.public_links);

    mock.set(|m| m.refuse_api_login = true);
    let check = svc
        .test_storage(backend, Some(settings.password))
        .await
        .unwrap();
    assert!(!check.public_links);
}

/// An upload the user cancels stops, is shown as cancelled, records no share, and what
/// the server may have kept of it is deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_upload_leaves_nothing_behind() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = desktop_with_storage(&lookup, dir.path(), "Sender", Some(mock.config())).await;
    let file = dir.path().join("src/big.bin");
    file_in(&dir.path().join("src"), "big.bin", &[7u8; 64 * 1024]);
    mock.set(|m| m.stall_uploads = true);

    let mut events = svc.subscribe();
    let upload = tokio::spawn({
        let svc = svc.clone();
        async move {
            svc.create_cloud_archive(vec![file], ArchiveEncryption::E2ee, SharePolicy::default())
                .await
        }
    });
    let task_id = loop {
        if let AppEvent::TransferProgress(row) = events.recv().await.unwrap() {
            break row.task_id;
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while mock.count("PUT") == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the upload never began"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    mock.forget_requests();
    assert!(svc.cancel_transfer(task_id));

    let err = upload.await.unwrap().unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::Cancelled);
    assert!(svc.list_shares().unwrap().is_empty());
    assert!(
        mock.requests()
            .iter()
            .any(|r| r.method == "DELETE" && r.path.ends_with(".lenc")),
        "{:?}",
        mock.requests()
    );
    let last = loop {
        if let AppEvent::TransferProgress(row) = events.recv().await.unwrap() {
            if row.state.is_terminal() {
                break row;
            }
        }
    };
    assert_eq!(last.state, TransferState::Cancelled);
    assert_eq!(svc.state.transfers.active.count(), 0);
}

/// Parts small enough for a test (see `lightning_storage::UploadTuning`).
fn small_parts() -> lightning_storage::UploadTuning {
    lightning_storage::UploadTuning {
        single_object_max: 64 * 1024,
        min_part: 64 * 1024,
        max_parts: 8,
        concurrency: 3,
        attempts: 2,
        first_retry: Duration::from_millis(10),
        max_retry: Duration::from_millis(10),
    }
}

/// A large archive goes up in parts and someone with only the link receives it, through
/// the server-signed address of every part.
#[tokio::test]
async fn a_large_archive_in_parts_reaches_a_receiver_without_an_account() {
    ALLOW_LOCAL_FETCH.set(true);
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = desktop_with_storage(&lookup, d1.path(), "Sender", Some(mock.config())).await;
    sender.state.cloud.set_upload_tuning(small_parts());
    let receiver = desktop_with_storage(&lookup, d2.path(), "Receiver", None).await;
    let content: Vec<u8> = (0..400_000u32).map(|i| (i * 7 % 253) as u8).collect();
    let src = file_in(&d1.path().join("src"), "video.mp4", &content);

    let share = sender
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    assert!(share.cloud.as_ref().unwrap().public_link);
    let LightningTicket::Cloud {
        source: CloudSource::Link {
            parts: fetch_parts, ..
        },
        ..
    } = LightningTicket::decode_uri(&share.share_uri).unwrap()
    else {
        panic!("a cloud link with server-signed parts");
    };
    assert!(fetch_parts.len() >= 4, "{fetch_parts:?}");
    let folder = format!("lightning-drop/{}.lenc/", share.id);
    assert_eq!(
        mock.file_paths()
            .iter()
            .filter(|p| p.starts_with(&folder))
            .count(),
        fetch_parts.len()
    );
    mock.forget_requests();

    let paths = receiver
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&paths[0]).unwrap(), content);
    assert!(mock.requests().iter().all(|r| r.authorization.is_none()));

    // Stopping the share removes every part.
    sender.revoke_share(share.id).await.unwrap();
    assert!(mock.file_paths().is_empty(), "{:?}", mock.file_paths());
}

/// Cancelling an upload in parts stops it and removes the parts that were already up.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_upload_in_parts_leaves_nothing_behind() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = desktop_with_storage(&lookup, dir.path(), "Sender", Some(mock.config())).await;
    svc.state.cloud.set_upload_tuning(small_parts());
    let content: Vec<u8> = (0..600_000u32).map(|i| (i % 251) as u8).collect();
    let file = file_in(&dir.path().join("src"), "big.bin", &content);
    mock.set(|m| m.stall_uploads_after = Some(3));

    let mut events = svc.subscribe();
    let upload = tokio::spawn({
        let svc = svc.clone();
        async move {
            svc.create_cloud_archive(vec![file], ArchiveEncryption::E2ee, SharePolicy::default())
                .await
        }
    });
    let task_id = loop {
        if let AppEvent::TransferProgress(row) = events.recv().await.unwrap() {
            break row.task_id;
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while mock.file_paths().is_empty() {
        assert!(std::time::Instant::now() < deadline, "no part went up");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(svc.cancel_transfer(task_id));

    let err = upload.await.unwrap().unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::Cancelled);
    assert!(svc.list_shares().unwrap().is_empty());
    assert!(mock.file_paths().is_empty(), "{:?}", mock.file_paths());
    assert_eq!(mock.dir_paths(), ["lightning-drop"]);
}
