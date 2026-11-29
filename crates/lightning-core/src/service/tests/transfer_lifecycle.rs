//! A transfer's life as the app sees it: progress events, cancelling by task id, the row of
//! a send being prepared, links pasted with text around them, and remembered addresses.

use super::*;
use crate::error::{AppError, ErrorCode};
use crate::service::transfers::ActiveTransfer;
use lightning_net::{ProgressSink, ProgressStage, SeedStream};
use lightning_proto::{
    LightningTicket, ShareMode, SharePolicy, TransferDirection, TransferPhase,
    TransferProgressEvent, TransferState,
};
use lightning_storage::PeerAddress;
use std::time::{Duration, Instant};
use tempfile::tempdir;
use uuid::Uuid;

/// Every transfer event that is waiting in `events`.
fn drain(events: &mut broadcast::Receiver<AppEvent>) -> Vec<TransferProgressEvent> {
    let mut found = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let AppEvent::TransferProgress(transfer) = event {
            found.push(transfer);
        }
    }
    found
}

/// The first transfer event, waiting for it.
async fn first_transfer(events: &mut broadcast::Receiver<AppEvent>) -> TransferProgressEvent {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(AppEvent::TransferProgress(transfer)) = events.recv().await {
                return transfer;
            }
        }
    })
    .await
    .expect("no transfer started")
}

fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receive_reports_rising_progress_that_ends_at_the_files_size() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;

    let data = payload(6 * 1024 * 1024 + 3);
    let file = d1.path().join("report.bin");
    std::fs::write(&file, &data).unwrap();
    let share = sender
        .create_p2p_share(vec![file], ShareMode::P2pInstant, SharePolicy::default())
        .await
        .unwrap();
    // The link names the sender by id only.
    let LightningTicket::P2pCompact(link) = LightningTicket::decode_uri(&share.share_uri).unwrap()
    else {
        panic!("shares hand out compact links");
    };
    assert_eq!(link.relay_url, None);
    assert!(share.share_uri.len() < 200, "{}", share.share_uri);

    let mut events = receiver.subscribe();
    receiver
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    let seen = drain(&mut events);
    let task = seen[0].task_id;
    assert!(seen.iter().all(|e| e.task_id == task));
    assert!(
        seen.windows(2).all(|w| w[0].bytes_done <= w[1].bytes_done),
        "{seen:#?}"
    );
    let last = seen.last().unwrap();
    assert_eq!(last.state, TransferState::Completed);
    assert_eq!(
        (last.bytes_done, last.total_bytes),
        (data.len() as u64, data.len() as u64)
    );
    // A compact link has no name; the row has one once the share's contents are known.
    assert_eq!(last.name, "report.bin");
    assert_eq!(seen[0].name, "");

    let row = &receiver.list_transfers(5).unwrap()[0];
    assert_eq!(row.total_bytes, data.len() as u64);
    assert_eq!(row.phase, None);
    sender.shutdown().await;
    receiver.shutdown().await;
}

/// However often the work reports, Activity hears about it about five times a second.
#[tokio::test(flavor = "multi_thread")]
async fn progress_reaches_the_frontend_throttled() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut events = svc.subscribe();

    let mut transfer = ActiveTransfer::begin(&svc.state, TransferDirection::Receive, "busy.bin");
    let (sink, watching) = ProgressSink::new();
    let reports = 1000u64;
    let work = async {
        let started = Instant::now();
        let mut n = 0;
        while started.elapsed() < Duration::from_secs(1) {
            n += 1;
            sink.update(|p| {
                p.stage = ProgressStage::Transferring;
                p.bytes_done = n;
                p.total_bytes = reports * 10;
            });
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        anyhow::Ok(n)
    };
    let updates = transfer.run(Some(watching), work).await.unwrap();
    transfer.complete(updates, lightning_proto::ChannelKind::LanDirect, None, None);

    let seen = drain(&mut events);
    let moving = seen
        .iter()
        .filter(|e| e.state == TransferState::Transferring)
        .count();
    // Far more often than Activity hears about it. Not "> 100": a 1 ms sleep lasts a timer
    // tick on Windows (up to 15.6 ms), so the work reports about 64 to 100 times there.
    assert!(updates > 40, "the work reported {updates} times");
    assert!(
        (3..=8).contains(&moving),
        "{moving} progress events in a second"
    );
    // Rate and ETA come with them.
    assert!(seen
        .iter()
        .filter(|e| e.state == TransferState::Transferring)
        .skip(1)
        .any(|e| e.speed_bps > 0));
    svc.shutdown().await;
}

/// Cancelling by task id ends the row as cancelled, returns a cancelled error and frees the
/// count; the same id is not cancellable twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_receive_is_cancelled_by_its_task_id() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let file = d1.path().join("a.bin");
    std::fs::write(&file, b"never arrives").unwrap();
    let share = sender
        .create_p2p_share(vec![file], ShareMode::P2pInstant, SharePolicy::default())
        .await
        .unwrap();
    // Gone: connecting now waits until the network gives up.
    sender.shutdown().await;

    let mut events = receiver.subscribe();
    let receive = tokio::spawn({
        let receiver = receiver.clone();
        let uri = share.share_uri.clone();
        async move { receiver.receive_ticket(&uri, None, None).await }
    });
    let started = first_transfer(&mut events).await;
    assert!(receiver.has_active_transfers());
    assert!(receiver.cancel_transfer(started.task_id));

    let err = receive.await.unwrap().unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::Cancelled);
    assert!(!receiver.has_active_transfers());
    let row = &receiver.list_transfers(5).unwrap()[0];
    assert_eq!(row.task_id, started.task_id);
    assert_eq!(row.state, TransferState::Cancelled);
    assert_eq!(row.error_code.as_deref(), Some("cancelled"));
    assert!(!receiver.cancel_transfer(started.task_id));
    assert!(!receiver.cancel_transfer(Uuid::new_v4()));
    receiver.shutdown().await;
}

/// A cancel that comes as the work finishes, or once it is giving files their final names,
/// is too late: the work's result is kept and the row tells the truth about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_that_comes_too_late_does_not_hide_a_finished_transfer() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;

    // Finished at the moment the cancel arrives.
    let mut transfer = ActiveTransfer::begin(&svc.state, TransferDirection::Receive, "a.bin");
    assert!(svc.cancel_transfer(transfer.task_id()));
    let done = transfer.run(None, async { anyhow::Ok(7) }).await;
    assert_eq!(done.unwrap(), 7);
    // Nothing is running any more, so there is nothing to cancel.
    assert!(!svc.cancel_transfer(transfer.task_id()));
    transfer.complete(7, lightning_proto::ChannelKind::LanDirect, None, None);

    // Committing: the cancel waits for the end instead of dropping the work half-way.
    let mut transfer = ActiveTransfer::begin(&svc.state, TransferDirection::Receive, "b.bin");
    let task_id = transfer.task_id();
    let (sink, watching) = ProgressSink::new();
    let (finish, finished) = tokio::sync::oneshot::channel::<()>();
    let (committed, is_committed) = tokio::sync::oneshot::channel::<()>();
    let work = async move {
        sink.update(|p| {
            p.stage = ProgressStage::Saving;
            p.committing = true;
        });
        let _ = committed.send(());
        let _ = finished.await;
        anyhow::Ok("placed")
    };
    let running = tokio::spawn(async move {
        let result = transfer.run(Some(watching), work).await;
        (transfer, result)
    });
    is_committed.await.unwrap();
    assert!(svc.cancel_transfer(task_id));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!running.is_finished(), "the cancel dropped committing work");
    finish.send(()).unwrap();
    let (transfer, result) = running.await.unwrap();
    assert_eq!(result.unwrap(), "placed");
    transfer.complete(1, lightning_proto::ChannelKind::LanDirect, None, None);
    let rows = svc.list_transfers(5).unwrap();
    assert!(
        rows.iter().all(|row| row.state == TransferState::Completed),
        "{rows:#?}"
    );
    svc.shutdown().await;
}

/// A send is visible while its files are read, can be cancelled then, and leaves no share
/// and nothing in the store when it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_send_being_prepared_is_a_row_and_can_be_cancelled() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let small = dir.path().join("small.txt");
    std::fs::write(&small, b"quick").unwrap();

    // Prepared to the end: the row shows the preparation, then goes away.
    let mut events = svc.subscribe();
    let share = svc
        .create_p2p_share(vec![small], ShareMode::P2pSeeding, SharePolicy::default())
        .await
        .unwrap();
    let seen = drain(&mut events);
    let first = &seen[0];
    assert_eq!(first.direction, TransferDirection::Send);
    assert_eq!(first.phase, Some(TransferPhase::Preparing));
    let last = seen.last().unwrap();
    assert_eq!(last.task_id, first.task_id);
    assert_eq!(
        (last.state, last.phase, last.bytes_done),
        (TransferState::Completed, Some(TransferPhase::Preparing), 5)
    );
    assert!(
        svc.list_transfers(5).unwrap().is_empty(),
        "the share is what is left"
    );
    assert!(!svc.has_active_transfers());

    // Cancelled half-way: the source gives part of its data and then nothing more, the
    // way a slow disk or a stalled network folder does.
    let (mut source, reader) = tokio::io::duplex(64 * 1024);
    let mut events = svc.subscribe();
    let preparing = tokio::spawn({
        let svc = svc.clone();
        async move {
            svc.create_p2p_share_from_streams(
                "big.bin".into(),
                vec![SeedStream {
                    name: "big.bin".into(),
                    reader: Box::new(reader),
                    size_hint: Some(1024 * 1024),
                }],
                Vec::new(),
                ShareMode::P2pSeeding,
                SharePolicy::default(),
            )
            .await
        }
    });
    tokio::io::AsyncWriteExt::write_all(&mut source, &payload(48 * 1024))
        .await
        .unwrap();
    let started = first_transfer(&mut events).await;
    // Once some of it has been read and shown.
    let mut shown = vec![started.clone()];
    while shown.last().unwrap().bytes_done == 0 {
        shown.push(first_transfer(&mut events).await);
    }
    assert!(svc.cancel_transfer(started.task_id));
    let err = preparing.await.unwrap().unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::Cancelled);
    // Shown as preparing throughout, never as connecting.
    shown.extend(drain(&mut events));
    assert!(
        shown.iter().all(|e| e.state != TransferState::Connecting),
        "{shown:#?}"
    );
    let rows = svc.list_transfers(5).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, TransferState::Cancelled);
    assert_eq!(rows[0].phase, Some(TransferPhase::Preparing));
    let shares = svc.list_shares().unwrap();
    assert_eq!(shares.len(), 1, "no share for the cancelled send");
    assert_eq!(shares[0].id, share.id);
    assert_eq!(svc.p2p().pinned_share_ids().await.unwrap(), [share.id]);
    svc.shutdown().await;
}

/// A whole chat message, or a link a chat app broke over two lines, is a link.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_pasted_with_text_around_it_is_received() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let file = d1.path().join("notes.txt");
    std::fs::write(&file, b"pasted").unwrap();
    let share = sender
        .create_p2p_share(vec![file], ShareMode::P2pInstant, SharePolicy::default())
        .await
        .unwrap();
    let (head, tail) = share.share_uri.split_at(50);

    for message in [
        format!("Here you go: {} have fun", share.share_uri),
        format!("{head}\n{tail}\n-- sent from my phone"),
    ] {
        let paths = receiver.receive_ticket(&message, None, None).await.unwrap();
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"pasted");
    }
    let err = receiver
        .receive_ticket("nothing to see here", None, None)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidTicket);
    sender.shutdown().await;
    receiver.shutdown().await;
}

/// Content without a path (an Android document, a picture on the clipboard) is shared from
/// a reader and received like any share.
#[tokio::test(flavor = "multi_thread")]
async fn a_share_made_from_streams_is_received_like_any_other() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Phone").await;
    let receiver = start_desktop(&lookup, d2.path(), "Desk").await;
    let share = sender
        .create_p2p_share_from_streams(
            "photo.jpg".into(),
            vec![SeedStream {
                name: "photo.jpg".into(),
                reader: Box::new(std::io::Cursor::new(b"jpeg bytes".to_vec())),
                size_hint: Some(10),
            }],
            vec!["content://media/external/images/media/42".into()],
            ShareMode::P2pInstant,
            SharePolicy::default(),
        )
        .await
        .unwrap();
    assert_eq!((share.name.as_str(), share.total_bytes), ("photo.jpg", 10));
    assert_eq!(
        share.source_paths,
        ["content://media/external/images/media/42"]
    );

    let paths = receiver
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(paths, [d2.path().join("dl").join("photo.jpg")]);
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"jpeg bytes");
    sender.shutdown().await;
    receiver.shutdown().await;
}

/// Where a trusted desktop was reached is saved, handed to the node at the next start, and
/// forgotten once the device is removed.
#[tokio::test(flavor = "multi_thread")]
async fn addresses_of_trusted_devices_are_remembered_across_restarts() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, d1.path(), "Mac").await;
    let pc = start_desktop(&lookup, d2.path(), "PC").await;
    let (pc_on_mac, _) = pair_devices(&mac, &pc).await;
    assert!(mac.refresh_presence().await[0].online);

    mac.remember_peer_addresses().await;
    let saved = mac.state.db.list_peer_addresses().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].0, pc.node_id());
    let pc_port = pc.p2p().endpoint_addr().ip_addrs().next().unwrap().port();
    assert!(
        saved[0]
            .1
            .direct
            .iter()
            .any(|a| a.ends_with(&format!(":{pc_port}"))),
        "{saved:?}"
    );

    // A later start on the same database knows the address before anyone dials.
    let d3 = tempdir().unwrap();
    let db = StateDb::open_in_memory().unwrap();
    let remembered = PeerAddress {
        relay_url: None,
        direct: vec!["192.168.77.5:41000".into()],
        seen_at: chrono::Utc::now(),
    };
    let device = pc_on_mac.clone();
    db.insert_device(&device).unwrap();
    db.upsert_peer_address(&pc.node_id(), &remembered).unwrap();
    db.upsert_peer_address("an id of a device no longer trusted", &remembered)
        .unwrap();
    let hints = MemoryLookup::new();
    let restarted = start_desktop_with(&hints, d3.path(), "Mac again", db, StoreConfig::InMemory)
        .await
        .unwrap();
    let pc_id: lightning_net::PublicKey = pc.node_id().parse().unwrap();
    let known = hints.get_endpoint_info(pc_id).expect("handed to the node");
    assert!(known
        .to_endpoint_addr()
        .ip_addrs()
        .any(|a| a.to_string() == "192.168.77.5:41000"));

    // Removed: its addresses go at the next save.
    restarted.remove_device(device.id).unwrap();
    restarted.remember_peer_addresses().await;
    assert!(restarted.state.db.list_peer_addresses().unwrap().is_empty());

    for svc in [mac, pc, restarted] {
        svc.shutdown().await;
    }
}

/// A record leaves Activity only once its transfer has ended, and the file it received stays.
#[tokio::test(flavor = "multi_thread")]
async fn ended_transfers_can_be_removed_from_activity_running_ones_cannot() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let received = dir.path().join("kept.bin");
    std::fs::write(&received, b"still here").unwrap();

    let running = ActiveTransfer::begin(&svc.state, TransferDirection::Receive, "running.bin");
    let running_id = running.task_id();
    let done = ActiveTransfer::begin(&svc.state, TransferDirection::Receive, "kept.bin");
    let done_id = done.task_id();
    done.complete(
        10,
        lightning_proto::ChannelKind::LanDirect,
        None,
        Some(received.clone()),
    );
    let failed = ActiveTransfer::begin(&svc.state, TransferDirection::Send, "failed.bin");
    let failed_id = failed.task_id();
    failed.fail(&AppError::new(ErrorCode::Timeout, "timed out").into());

    let err = svc.delete_transfer(running_id).unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::TransferRunning);
    assert!(svc.delete_transfer(done_id).unwrap());
    assert!(!svc.delete_transfer(done_id).unwrap());
    assert!(!svc.delete_transfer(Uuid::new_v4()).unwrap());
    assert!(
        received.exists(),
        "removing the record must not touch the file"
    );

    assert_eq!(svc.clear_finished_transfers().unwrap(), 1);
    let left: Vec<Uuid> = svc
        .list_transfers(10)
        .unwrap()
        .iter()
        .map(|t| t.task_id)
        .collect();
    assert_eq!(left, [running_id]);
    assert!(!left.contains(&failed_id));

    // The running transfer ends later: its row comes back as ended, once, and can then go.
    drop(running);
    let rows = svc.list_transfers(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].state.is_terminal());
    assert_eq!(svc.clear_finished_transfers().unwrap(), 1);
    assert!(svc.list_transfers(10).unwrap().is_empty());
    svc.shutdown().await;
}
