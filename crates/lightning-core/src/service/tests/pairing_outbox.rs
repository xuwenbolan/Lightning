use super::*;
use crate::error::ErrorCode;
use chrono::TimeDelta;
use lightning_proto::{ChannelKind, DevicePlatform, TransferDirection, TransferState};
use tempfile::tempdir;
use uuid::Uuid;

fn code_of(err: &anyhow::Error) -> ErrorCode {
    ErrorCode::of(err)
}

async fn next_bridge_status(events: &mut broadcast::Receiver<AppEvent>) -> BridgeStatus {
    loop {
        if let AppEvent::BridgeStatus { status } = events.recv().await.unwrap() {
            return status;
        }
    }
}

#[tokio::test]
async fn android_pairing_and_phone_outbox_lifecycle() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut events = svc.subscribe();

    let info = pair_phone(&svc, "Realme Neo8", DevicePlatform::Android).await;
    assert_eq!(info.device.platform, DevicePlatform::Android);

    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("album")).unwrap();
    std::fs::write(src.join("note.txt"), "hi").unwrap();
    std::fs::write(src.join("album").join("a.jpg"), "jpg").unwrap();
    let queued = svc
        .queue_for_phone(
            info.device.id,
            vec![src.join("note.txt"), src.join("album")],
        )
        .await
        .unwrap();
    assert_eq!(queued.len(), 2);
    assert_eq!(queued[0].name, "note.txt");
    assert_eq!(queued[0].size_bytes, 2);
    assert!(!queued[0].is_temp_archive);
    let zip = &queued[1];
    assert_eq!(zip.name, "album.zip");
    assert!(zip.is_temp_archive && zip.path.exists());
    let outbox_event = loop {
        if let AppEvent::OutboxUpdated { items } = events.recv().await.unwrap() {
            break items;
        }
    };
    assert_eq!(outbox_event.len(), 2);

    // Only bridge-paired phones can have a queue.
    let desktop = insert_desktop(&svc, "Mac", "node");
    assert!(svc
        .queue_for_phone(desktop.id, vec![src.join("note.txt")])
        .await
        .is_err());

    // Removing an item never deletes the user's own file, only archives we built.
    assert!(svc.remove_outbox_item(queued[0].id).unwrap());
    assert!(src.join("note.txt").exists());
    assert_eq!(svc.list_outbox().unwrap().len(), 1);

    // Unpairing the phone drops its queue and the archive.
    svc.remove_device(info.device.id).unwrap();
    assert!(svc.list_outbox().unwrap().is_empty());
    assert!(!zip.path.exists());
}

#[tokio::test]
async fn bridge_token_marks_the_phone_seen_and_dies_with_the_pairing() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let info = pair_phone(&svc, "Phone", DevicePlatform::Android).await;

    // The phone turns clipboard sync off for itself between two of its own requests.
    svc.update_device_options(info.device.id, true, false)
        .unwrap();
    let seen = svc
        .state
        .authenticate_bridge_token(&info.token)
        .expect("token is valid");
    assert_eq!(seen.id, info.device.id);
    assert!(seen.last_seen_at.is_some());
    assert!(!seen.sync_clipboard, "the sign of life kept the option");
    assert!(svc.state.authenticate_bridge_token("wrong").is_none());

    svc.remove_device(info.device.id).unwrap();
    assert!(svc.state.authenticate_bridge_token(&info.token).is_none());
    assert!(svc.list_devices().unwrap().is_empty());
}

#[tokio::test]
async fn a_download_counts_only_once_its_last_byte_is_sent_and_never_requeues() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let info = pair_phone(&svc, "Phone", DevicePlatform::Android).await;
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "hi").unwrap();
    let queued = svc
        .queue_for_phone(info.device.id, vec![file.clone()])
        .await
        .unwrap();

    // A download that the phone abandons is shown as interrupted and not counted.
    let abandoned = svc.state.begin_outbox_download(&queued[0]);
    assert!(svc.has_active_transfers());
    let running = &svc.list_transfers(10).unwrap()[0];
    assert_eq!(running.direction, TransferDirection::Send);
    assert!(!running.state.is_terminal());
    drop(abandoned);
    let rows = svc.list_transfers(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, TransferState::Failed);
    assert_eq!(rows[0].error_code.as_deref(), Some("interrupted"));
    assert_eq!(svc.list_outbox().unwrap()[0].downloads, 0);
    assert!(!svc.has_active_transfers());

    // One that completes is counted, and Activity shows the source file.
    svc.state
        .begin_outbox_download(&queued[0])
        .complete(2, None);
    let item = &svc.list_outbox().unwrap()[0];
    assert_eq!(item.downloads, 1);
    assert!(item.last_downloaded_at.is_some());
    let done = &svc.list_transfers(10).unwrap()[0];
    assert_eq!(done.state, TransferState::Completed);
    assert_eq!(done.bytes_done, 2);
    assert_eq!(done.local_path.as_deref(), Some(file.as_path()));

    // The phone had the item listed, the user removes it, then the phone's download ends.
    let late = svc.state.begin_outbox_download(&queued[0]);
    assert!(svc.remove_outbox_item(queued[0].id).unwrap());
    late.complete(2, None);
    assert!(svc.list_outbox().unwrap().is_empty());
}

#[tokio::test]
async fn an_upload_shows_while_it_runs_and_ends_with_its_real_outcome() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;

    let upload = svc.state.begin_bridge_upload("clip.mp4");
    let running = &svc.list_transfers(10).unwrap()[0];
    assert_eq!(running.direction, TransferDirection::Receive);
    assert!(!running.state.is_terminal());
    assert!(svc.has_active_transfers());
    // The phone left Wi-Fi.
    drop(upload);
    let row = &svc.list_transfers(10).unwrap()[0];
    assert_eq!(row.state, TransferState::Failed);
    assert_eq!(row.error_code.as_deref(), Some("interrupted"));

    // While bytes arrive, the row says how many, on the LAN bridge.
    let mut moving = svc.state.begin_bridge_upload("movie.mkv");
    moving.progress(1_000_000);
    let row = &svc.list_transfers(10).unwrap()[0];
    assert_eq!(row.name, "movie.mkv");
    assert_eq!(row.state, TransferState::Transferring);
    assert_eq!(row.bytes_done, 1_000_000);
    assert_eq!(row.channel, ChannelKind::LanBridge);
    moving.complete(2_000_000, None);

    let full = svc.state.begin_bridge_upload("big.iso");
    full.fail(std::io::ErrorKind::StorageFull.into());
    let row = &svc.list_transfers(10).unwrap()[0];
    assert_eq!(row.error_code.as_deref(), Some("no_space"));

    let saved = dir.path().join("dl").join("photo.jpg");
    svc.state
        .begin_bridge_upload("photo.jpg")
        .complete(5, Some(saved.clone()));
    let row = &svc.list_transfers(10).unwrap()[0];
    assert_eq!(row.state, TransferState::Completed);
    assert_eq!(row.bytes_done, 5);
    assert_eq!(row.local_path.as_deref(), Some(saved.as_path()));
    assert!(!svc.has_active_transfers());
}

/// A bridge transfer is cancellable from the desktop: `cancel_transfer` says so, fires the
/// session's signal (which the HTTP server watches), and the session the bridge then drops,
/// whether it was in the middle of something or about to fail, ends the row as cancelled,
/// not failed or interrupted. Its row is on the LAN bridge from the start.
#[tokio::test]
async fn a_bridge_transfer_cancelled_on_the_desktop_ends_as_cancelled() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let info = pair_phone(&svc, "Phone", DevicePlatform::Android).await;
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "hi").unwrap();
    let queued = svc
        .queue_for_phone(info.device.id, vec![file])
        .await
        .unwrap();

    let upload = svc.state.begin_bridge_upload("clip.mp4");
    let download = svc.state.begin_outbox_download(&queued[0]);
    let untouched = svc.state.begin_bridge_upload("other.jpg");
    let rows = svc.list_transfers(10).unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(row.channel, ChannelKind::LanBridge, "{}", row.name);
    }
    let id_of = |name: &str| rows.iter().find(|r| r.name == name).unwrap().task_id;

    assert!(!upload.cancel_signal().is_cancelled());
    assert!(svc.cancel_transfer(id_of("clip.mp4")));
    assert!(svc.cancel_transfer(id_of("note.txt")));
    assert!(upload.cancel_signal().is_cancelled());
    assert!(download.cancel_signal().is_cancelled());
    assert!(
        !untouched.cancel_signal().is_cancelled(),
        "only the one asked for"
    );

    // The bridge stops and drops the upload; the download's response broke off with an error.
    drop(upload);
    download.fail(std::io::ErrorKind::BrokenPipe.into());
    untouched.complete(3, None);
    let rows = svc.list_transfers(10).unwrap();
    let state_of = |name: &str| rows.iter().find(|r| r.name == name).unwrap().state;
    assert_eq!(state_of("clip.mp4"), TransferState::Cancelled);
    assert_eq!(state_of("note.txt"), TransferState::Cancelled);
    assert_eq!(state_of("other.jpg"), TransferState::Completed);
    assert!(!svc.has_active_transfers());
    // A cancelled download is not a delivery.
    let outbox = svc.list_outbox().unwrap();
    assert_eq!(outbox[0].downloads, 0);
    // Over: nothing left to cancel.
    assert!(!svc.cancel_transfer(id_of("clip.mp4")));
}

#[tokio::test]
async fn the_bridge_listens_only_once_a_phone_is_paired() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("lightning.db");
    let svc = start_desktop_with(
        &lookup,
        dir.path(),
        "Desk",
        StateDb::open(&db_path).unwrap(),
        StoreConfig::InMemory,
    )
    .await
    .unwrap();
    assert_eq!(svc.bridge_status(), BridgeStatus::Idle);
    assert_eq!(svc.bridge_port().await, None);

    let mut events = svc.subscribe();
    let info = svc
        .start_phone_pairing("Phone".into(), DevicePlatform::Android)
        .await
        .unwrap();
    let BridgeStatus::Running {
        port,
        tls_enabled,
        tls_fingerprint,
        web_page_enabled,
        tls_certificate_replaced,
    } = next_bridge_status(&mut events).await
    else {
        panic!("pairing starts the bridge");
    };
    assert_eq!(port, info.bridge_port);
    assert_eq!(svc.bridge_port().await, Some(port));
    assert!(tls_enabled && web_page_enabled && !tls_certificate_replaced);
    assert_eq!(tls_fingerprint, info.tls_fingerprint);
    assert!(tls_fingerprint.is_some());
    claim_pairing(&svc, &info).unwrap();

    // The next launch finds a paired phone and listens right away, with the same identity.
    svc.shutdown().await;
    drop(svc);
    let again = start_desktop_with(
        &lookup,
        dir.path(),
        "Desk",
        StateDb::open(&db_path).unwrap(),
        StoreConfig::InMemory,
    )
    .await
    .unwrap();
    let BridgeStatus::Running {
        tls_fingerprint, ..
    } = again.bridge_status()
    else {
        panic!(
            "a paired phone keeps the bridge on: {:?}",
            again.bridge_status()
        );
    };
    assert_eq!(tls_fingerprint, info.tls_fingerprint);
    again.shutdown().await;
}

#[tokio::test]
async fn pairing_refuses_without_a_bridge_and_stores_nothing() {
    let lookup = MemoryLookup::new();

    // Switched off in the settings.
    let dir = tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.bridge.enabled = false;
    cfg.download_dir = dir.path().join("dl");
    let off = LightningService::start_with_options(
        dir.path().to_path_buf(),
        cfg,
        StateDb::open_in_memory().unwrap(),
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        true,
    )
    .await
    .unwrap();
    assert_eq!(off.bridge_status(), BridgeStatus::Disabled);
    let err = off
        .start_phone_pairing("Phone".into(), DevicePlatform::Android)
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), ErrorCode::BridgeDisabled);
    assert!(off.list_devices().unwrap().is_empty(), "no ghost device");
    off.shutdown().await;

    // The configured port is taken by another program.
    let squatter = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = squatter.local_addr().unwrap().port();
    let dir = tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.bridge.port = taken;
    cfg.bridge.enable_mdns = false;
    cfg.download_dir = dir.path().join("dl");
    let blocked = LightningService::start_with_options(
        dir.path().to_path_buf(),
        cfg,
        StateDb::open_in_memory().unwrap(),
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        true,
    )
    .await
    .unwrap();
    let mut events = blocked.subscribe();
    let err = blocked
        .start_phone_pairing("Phone".into(), DevicePlatform::Ios)
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), ErrorCode::BridgePortUnavailable);
    assert!(
        blocked.list_devices().unwrap().is_empty(),
        "no ghost device"
    );
    assert!(
        !blocked.state.pairing_open(),
        "no code for a bridge that is down"
    );
    let shortcut = blocked.create_shortcut_credentials("iPhone".into()).await;
    assert_eq!(
        code_of(&shortcut.unwrap_err()),
        ErrorCode::BridgePortUnavailable
    );
    assert!(blocked.list_devices().unwrap().is_empty());
    // Not quietly moved to another port: phones have this one in their address.
    let failed = BridgeStatus::Failed {
        code: ErrorCode::BridgePortUnavailable,
        message: format!(
            "port {taken} cannot be used: another program holds it or the system reserves it"
        ),
    };
    assert_eq!(next_bridge_status(&mut events).await, failed);
    assert_eq!(blocked.bridge_status(), failed);
    assert_eq!(blocked.bridge_port().await, None);

    // Once the port is free, the next attempt works.
    drop(squatter);
    let info = blocked
        .start_phone_pairing("Phone".into(), DevicePlatform::Ios)
        .await
        .unwrap();
    assert_eq!(info.bridge_port, taken);
    claim_pairing(&blocked, &info).unwrap();
    assert_eq!(blocked.list_devices().unwrap().len(), 1);
    blocked.shutdown().await;
}

#[tokio::test]
async fn plain_http_without_the_opt_in_has_no_qr_pairing_but_shortcuts_work() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let mut cfg = AppConfig::default();
    cfg.bridge.port = 0;
    cfg.bridge.enable_mdns = false;
    cfg.bridge.enable_tls = false;
    cfg.download_dir = dir.path().join("dl");
    let svc = LightningService::start_with_options(
        dir.path().to_path_buf(),
        cfg,
        StateDb::open_in_memory().unwrap(),
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        true,
    )
    .await
    .unwrap();
    // The page would have to receive its token in the clear.
    let err = svc
        .start_phone_pairing("Phone".into(), DevicePlatform::Android)
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), ErrorCode::BridgeTlsRequired);
    assert!(svc.list_devices().unwrap().is_empty());
    assert_eq!(
        svc.bridge_status(),
        BridgeStatus::Idle,
        "not left listening for nothing"
    );

    // Scripts and native clients use the signed channel, which needs no TLS.
    let credentials = svc
        .create_shortcut_credentials("iPhone".into())
        .await
        .unwrap();
    assert!(!credentials.tls_enabled);
    assert!(credentials
        .addresses
        .iter()
        .all(|a| a.starts_with("http://")));
    assert!(matches!(
        svc.bridge_status(),
        BridgeStatus::Running {
            web_page_enabled: false,
            ..
        }
    ));
    svc.shutdown().await;
}

#[tokio::test]
async fn queued_files_expire_and_their_archives_go_with_them() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let info = pair_phone(&svc, "Phone", DevicePlatform::Android).await;
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("album")).unwrap();
    std::fs::write(src.join("note.txt"), "hi").unwrap();
    std::fs::write(src.join("album").join("a.jpg"), "jpg").unwrap();
    std::fs::write(src.join("fresh.txt"), "new").unwrap();
    let queued = svc
        .queue_for_phone(
            info.device.id,
            vec![
                src.join("note.txt"),
                src.join("album"),
                src.join("fresh.txt"),
            ],
        )
        .await
        .unwrap();
    let (note, album, fresh) = (&queued[0], &queued[1], &queued[2]);
    let now = Utc::now();

    // Nothing is due yet.
    assert_eq!(svc.state.expire_outbox(now), 0);

    // The note was fetched yesterday and the album was never fetched in a week.
    svc.state
        .db
        .update_outbox(note.id, |item| {
            item.downloads = 1;
            item.last_downloaded_at = Some(now - TimeDelta::hours(25));
        })
        .unwrap();
    svc.state
        .db
        .update_outbox(album.id, |item| {
            item.created_at = now - TimeDelta::days(8);
        })
        .unwrap();
    assert_eq!(svc.state.expire_outbox(now), 2);
    let left = svc.list_outbox().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, fresh.id);
    assert!(!album.path.exists(), "the zip we built went too");
    assert!(src.join("note.txt").exists(), "the user's file stays");

    // "Clear downloaded" on the desktop.
    svc.state.count_outbox_download(fresh.id);
    assert_eq!(svc.clear_downloaded_outbox().unwrap(), 1);
    assert!(svc.list_outbox().unwrap().is_empty());
}

#[tokio::test]
async fn a_phone_dismisses_only_its_own_items() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let a = pair_phone(&svc, "A", DevicePlatform::Android).await;
    let b = pair_phone(&svc, "B", DevicePlatform::Android).await;
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "hi").unwrap();
    let for_a = svc
        .queue_for_phone(a.device.id, vec![file.clone()])
        .await
        .unwrap();

    assert!(!svc.state.dismiss_outbox_item(b.device.id, for_a[0].id));
    assert_eq!(svc.list_outbox().unwrap().len(), 1);
    assert!(svc.state.dismiss_outbox_item(a.device.id, for_a[0].id));
    assert!(svc.list_outbox().unwrap().is_empty());
    assert!(file.exists());
    assert!(!svc.state.dismiss_outbox_item(a.device.id, for_a[0].id));
}

#[tokio::test]
async fn archives_no_queued_item_uses_are_swept_at_startup() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("lightning.db");
    let svc = start_desktop_with(
        &lookup,
        dir.path(),
        "Desk",
        StateDb::open(&db_path).unwrap(),
        StoreConfig::InMemory,
    )
    .await
    .unwrap();
    let info = pair_phone(&svc, "Phone", DevicePlatform::Android).await;
    std::fs::create_dir_all(dir.path().join("src").join("album")).unwrap();
    std::fs::write(dir.path().join("src").join("album").join("a.jpg"), "jpg").unwrap();
    let queued = svc
        .queue_for_phone(info.device.id, vec![dir.path().join("src").join("album")])
        .await
        .unwrap();
    svc.shutdown().await;
    drop(svc);

    // What a crash in the middle of packing a folder leaves behind.
    let orphan = dir
        .path()
        .join("outbox")
        .join(format!("{}.zip", Uuid::new_v4()));
    std::fs::write(&orphan, "half a zip").unwrap();

    let again = start_desktop_with(
        &lookup,
        dir.path(),
        "Desk",
        StateDb::open(&db_path).unwrap(),
        StoreConfig::InMemory,
    )
    .await
    .unwrap();
    assert!(!orphan.exists());
    assert!(queued[0].path.exists(), "the queued archive is kept");
    again.shutdown().await;
}
