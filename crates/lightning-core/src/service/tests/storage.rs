//! The storage backends in Settings: passwords in the secret store, never in the config, and
//! the 0.1.0 `[openlist]` section moved there on startup.

use super::*;
use crate::config::{StorageBackendConfig, StorageKind};
use crate::error::ErrorCode;
use lightning_proto::{ArchiveEncryption, SharePolicy};
use lightning_storage::testing::MockOpenList;
use tempfile::tempdir;

fn backend_for(mock: &MockOpenList) -> StorageBackendConfig {
    let settings = mock.config();
    StorageBackendConfig {
        kind: StorageKind::Openlist,
        label: "Home".into(),
        endpoint_url: settings.endpoint_url,
        username: settings.username,
        ..Default::default()
    }
}

fn config_file(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join("config.toml")).unwrap()
}

#[tokio::test]
async fn a_saved_backend_keeps_its_password_out_of_the_config() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Mac").await;
    let password = mock.config().password;

    let settings = svc
        .save_storage_backend(backend_for(&mock), Some(password.clone()), false)
        .await
        .unwrap();
    let [saved] = settings.backends.as_slice() else {
        panic!("{settings:?}")
    };
    assert!(!saved.config.id.is_nil());
    assert!(saved.has_password);
    // The first backend is the default.
    assert_eq!(settings.default, Some(saved.config.id));
    // Services started on a test directory keep passwords in a file, never the keychain.
    assert!(settings.fallback_in_use);
    assert_eq!(settings.secret_backend, SecretBackend::File);

    let file = config_file(dir.path());
    assert!(file.contains("[[storage.backends]]"), "{file}");
    assert!(!file.contains("password"), "{file}");
    // Nor is it in what a webview is sent.
    let view = serde_json::to_string(&settings).unwrap();
    assert!(!view.contains(&format!("\"{password}\"")), "{view}");

    // And it works: an archive goes to the server with it.
    let src = dir.path().join("a.txt");
    std::fs::write(&src, b"hello").unwrap();
    svc.create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    assert_eq!(mock.file_paths().len(), 1);
}

#[tokio::test]
async fn a_save_without_a_password_keeps_it_only_for_the_same_server_and_user() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Mac").await;
    let settings = svc
        .save_storage_backend(backend_for(&mock), Some(mock.config().password), true)
        .await
        .unwrap();
    let saved = settings.backends[0].config.clone();

    // Another folder and label: same destination, the password stays.
    let renamed = StorageBackendConfig {
        label: "Renamed".into(),
        base_dir: "elsewhere".into(),
        ..saved.clone()
    };
    let settings = svc
        .save_storage_backend(renamed.clone(), None, true)
        .await
        .unwrap();
    assert!(settings.backends[0].has_password);
    assert_eq!(settings.backends[0].config.base_dir, "elsewhere");
    // A test without a password uses the stored one for the same destination.
    svc.test_storage(renamed.clone(), None).await.unwrap();

    // Pointed elsewhere without a new password: the old one is not sent there, by a test or
    // by the saved settings.
    let moved = StorageBackendConfig {
        endpoint_url: "https://elsewhere.example.com/dav".into(),
        ..renamed
    };
    let still = svc.test_storage(saved.clone(), None).await;
    assert!(still.is_ok(), "the stored destination still works");
    let settings = svc.save_storage_backend(moved, None, true).await.unwrap();
    assert!(!settings.backends[0].has_password);
    assert!(svc.state.stored_password(saved.id).await.unwrap().is_none());
}

#[tokio::test]
async fn a_moved_destination_is_tested_without_the_stored_password() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Mac").await;
    let settings = svc
        .save_storage_backend(backend_for(&mock), Some(mock.config().password), true)
        .await
        .unwrap();
    let saved = settings.backends[0].config.clone();
    // Another user on the same server: the stored password must not be tried for it.
    let other_user = StorageBackendConfig {
        username: "someone-else".into(),
        ..saved
    };
    let err = svc.test_storage(other_user, None).await.unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::StorageAuthFailed);
}

#[tokio::test]
async fn passwords_can_be_replaced_forgotten_and_go_with_their_backend() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Mac").await;
    let first = svc
        .save_storage_backend(backend_for(&mock), None, false)
        .await
        .unwrap();
    let id = first.backends[0].config.id;
    assert!(!first.backends[0].has_password);

    let set = svc.set_storage_password(id, "pw".into()).await.unwrap();
    assert!(set.backends[0].has_password);
    let cleared = svc.set_storage_password(id, String::new()).await.unwrap();
    assert!(!cleared.backends[0].has_password);
    svc.set_storage_password(id, "pw".into()).await.unwrap();

    // A second backend, made the default; deleting it hands the default back.
    let second = svc
        .save_storage_backend(
            StorageBackendConfig {
                kind: StorageKind::Webdav,
                endpoint_url: "https://dav.example.com/remote.php/dav".into(),
                ..Default::default()
            },
            None,
            true,
        )
        .await
        .unwrap();
    let second_id = second.default.unwrap();
    assert_ne!(second_id, id);
    assert_eq!(second.backends.len(), 2);

    let after = svc.delete_storage_backend(second_id).await.unwrap();
    assert_eq!(after.default, Some(id));
    let after = svc.delete_storage_backend(id).await.unwrap();
    assert_eq!(after.default, None);
    assert!(after.backends.is_empty());
    assert!(svc.state.stored_password(id).await.unwrap().is_none());

    // Unknown ids are refused, not created.
    let err = svc.set_storage_password(id, "pw".into()).await.unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidInput);
    let err = svc
        .save_storage_backend(
            StorageBackendConfig {
                id,
                endpoint_url: "https://dav.example.com/dav".into(),
                ..Default::default()
            },
            None,
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidInput);
}

#[tokio::test]
async fn a_password_longer_than_the_store_takes_is_refused_as_input() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Mac").await;
    let settings = svc
        .save_storage_backend(
            StorageBackendConfig {
                endpoint_url: "https://dav.example.com/dav".into(),
                ..Default::default()
            },
            None,
            false,
        )
        .await
        .unwrap();
    let id = settings.backends[0].config.id;
    let err = svc
        .set_storage_password(id, "x".repeat(lightning_secrets::MAX_SECRET_LEN + 1))
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidInput);
}

/// A config.toml written by 0.1.0, password and all: after one start the file holds no
/// password and no `[openlist]`, the secret store does, and cloud delivery still works.
#[tokio::test]
async fn the_openlist_section_of_0_1_0_moves_into_the_secret_store_once() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let old = mock.config();
    let mut cfg = AppConfig::default();
    cfg.bridge.port = 0;
    cfg.bridge.enable_mdns = false;
    cfg.download_dir = dir.path().join("dl");
    cfg.legacy_openlist = Some(old.clone());
    cfg.save(dir.path()).unwrap();
    let password_line = format!("password = \"{}\"", old.password);
    assert!(config_file(dir.path()).contains(&password_line));

    let loaded = AppConfig::load(dir.path()).config;
    // An archive 0.1.0 made on that account: it names no backend and no account.
    let db = StateDb::open_in_memory().unwrap();
    let old_share: lightning_proto::ShareRecord = serde_json::from_str(
        r#"{"id":"10000000-0000-4000-8000-000000000004","mode":"open_list_archive","control_scope":"open_list_native","name":"photos.zip","source_paths":[],"total_bytes":1,"file_count":1,"policy":{"expires_at":null,"max_downloads":null,"burn_after_read":false},"downloads":0,"status":"active","share_uri":"lightning://v2/x","blob_hash":null,"remote_path":"abc.lenc","encryption":"e2ee","created_at":"2026-11-11T12:00:00Z"}"#,
    )
    .unwrap();
    db.upsert_share(&old_share).unwrap();
    let svc = LightningService::start_with_options(
        dir.path().to_path_buf(),
        loaded,
        db,
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        false,
    )
    .await
    .unwrap();

    let file = config_file(dir.path());
    // The file as it was is kept next to it, for going back to 0.1.0.
    let backup =
        std::fs::read_to_string(dir.path().join(crate::config::PRE_MIGRATION_BACKUP)).unwrap();
    assert!(backup.contains(&password_line), "{backup}");
    assert!(backup.contains("[openlist]"), "{backup}");
    assert!(!file.contains(&password_line), "{file}");
    assert!(!file.contains("password"), "{file}");
    assert!(!file.contains("[openlist]"), "{file}");
    let settings = svc.storage_settings().await.unwrap();
    let [backend] = settings.backends.as_slice() else {
        panic!("{settings:?}")
    };
    assert!(backend.has_password);
    assert_eq!(backend.config.endpoint_url, old.endpoint_url);
    assert_eq!(settings.default, Some(backend.config.id));
    // The old archive now names the backend its copy is on.
    let row = svc.state.db.get_share(old_share.id).unwrap().unwrap();
    assert_eq!(row.storage_id, Some(backend.config.id));

    let src = dir.path().join("a.txt");
    std::fs::write(&src, b"hello").unwrap();
    svc.create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    assert_eq!(mock.file_paths().len(), 1);
    svc.shutdown().await;
    drop(svc);

    // The next start finds nothing to move.
    let again = AppConfig::load(dir.path()).config;
    assert_eq!(again.legacy_openlist, None);
    assert_eq!(again.storage.backends.len(), 1);
}

/// Without a copy of the file 0.1.0 wrote, nothing leaves it: the section stays and works for
/// this run, and the next start that can write the copy moves it.
#[tokio::test]
async fn the_openlist_section_stays_while_no_backup_can_be_written() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let old = mock.config();
    let mut cfg = AppConfig::default();
    cfg.bridge.port = 0;
    cfg.bridge.enable_mdns = false;
    cfg.download_dir = dir.path().join("dl");
    cfg.legacy_openlist = Some(old.clone());
    cfg.save(dir.path()).unwrap();
    let original = config_file(dir.path());
    // The backup is written through a temp file; a folder in its place makes that fail.
    let blocker = dir
        .path()
        .join(format!("{}.tmp", crate::config::PRE_MIGRATION_BACKUP));
    std::fs::create_dir(&blocker).unwrap();

    let start = |cfg: AppConfig| {
        LightningService::start_with_options(
            dir.path().to_path_buf(),
            cfg,
            StateDb::open_in_memory().unwrap(),
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            false,
        )
    };
    let svc = start(AppConfig::load(dir.path()).config).await.unwrap();
    assert_eq!(config_file(dir.path()), original);
    assert!(!dir
        .path()
        .join(crate::config::PRE_MIGRATION_BACKUP)
        .exists());
    assert!(svc.config().legacy_openlist.is_some());
    // Cloud delivery still works through the old section.
    let src = dir.path().join("a.txt");
    std::fs::write(&src, b"hello").unwrap();
    svc.create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    svc.shutdown().await;
    drop(svc);

    std::fs::remove_dir(&blocker).unwrap();
    let svc = start(AppConfig::load(dir.path()).config).await.unwrap();
    let backup =
        std::fs::read_to_string(dir.path().join(crate::config::PRE_MIGRATION_BACKUP)).unwrap();
    assert_eq!(backup, original);
    assert!(!config_file(dir.path()).contains("[openlist]"));
    assert_eq!(svc.config().legacy_openlist, None);
    svc.shutdown().await;
}
