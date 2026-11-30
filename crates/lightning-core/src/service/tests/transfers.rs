use super::*;
use crate::error::ErrorCode;
use crate::service::transfers::ActiveTransfer;
use lightning_proto::{
    LightningTicket, ShareMode, SharePolicy, TransferDirection, TransferProgressEvent,
    TransferState,
};
use std::time::Duration;
use tempfile::tempdir;
use uuid::Uuid;

fn failed_events(events: &mut broadcast::Receiver<AppEvent>) -> Vec<TransferProgressEvent> {
    let mut failed = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let AppEvent::TransferProgress(transfer) = event {
            if transfer.state == TransferState::Failed {
                failed.push(transfer);
            }
        }
    }
    failed
}

/// Every way a receive can fail has to end the same way: a Failed row with a code, a Failed
/// event, and the active-transfer count back at zero. The OpenList kinds used to return
/// straight out of `receive_ticket`, leaving the row "connecting" and the count raised.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_receive_of_any_ticket_kind_ends_failed_and_frees_the_counter() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    let mut events = receiver.subscribe();

    let file = d1.path().join("notes.txt");
    std::fs::write(&file, b"some notes").unwrap();
    let new_share = || async {
        sender
            .create_p2p_share(
                vec![file.clone()],
                ShareMode::P2pInstant,
                SharePolicy::default(),
            )
            .await
            .unwrap()
    };
    let share = new_share().await;
    let revoked = new_share().await;
    assert!(sender.revoke_share(revoked.id).await.unwrap());
    let LightningTicket::P2pCompact(mut link) =
        LightningTicket::decode_uri(&share.share_uri).unwrap()
    else {
        panic!("a P2P share has a compact P2P link");
    };
    link.share_id = Uuid::new_v4();
    let unknown_share = LightningTicket::P2pCompact(link).encode_uri().unwrap();
    let e2ee = LightningTicket::OpenListE2ee {
        share_id: Uuid::new_v4(),
        remote_path: "lightning-drop/x/archive.bin.lightning-e2ee".into(),
        key_b64: "a2V5a2V5a2V5a2V5a2V5a2V5a2V5a2V5a2V5a2V5a2U".into(),
        file_name: "archive.bin".into(),
        is_zip: false,
        total_bytes: 10,
        fetch_url: None,
        fetch_parts: Vec::new(),
    }
    .encode_uri()
    .unwrap();
    let direct = LightningTicket::OpenListDirect {
        share_id: Uuid::new_v4(),
        download_url: "https://alist.example.com/d/drop/a.txt?sign=SIGNATURE".into(),
        file_name: "a.txt".into(),
        total_bytes: 1,
    }
    .encode_uri()
    .unwrap();

    let cases = [
        // A link without a download address, and a receiver without the sender's account.
        (e2ee.as_str(), ErrorCode::LinkNeedsAccount),
        (direct.as_str(), ErrorCode::UnsupportedTicket),
        // The sender answers, and says no.
        (unknown_share.as_str(), ErrorCode::ShareNotFound),
        (revoked.share_uri.as_str(), ErrorCode::ShareRevoked),
    ];
    for (ticket, expected) in cases {
        let err = receiver
            .receive_ticket(ticket, None, None)
            .await
            .unwrap_err();
        assert_eq!(ErrorCode::of(&err), expected, "{err:#}");
        // The signed download URL of a plain link must not leak into the message.
        assert!(!err.to_string().contains("SIGNATURE"));
        assert!(
            !receiver.has_active_transfers(),
            "{expected} left the active count raised"
        );
    }

    let rows = receiver.list_transfers(20).unwrap();
    assert_eq!(rows.len(), cases.len());
    for row in &rows {
        assert_eq!(row.state, TransferState::Failed, "{} is stuck", row.name);
        assert!(row.error.is_some());
    }
    let mut codes: Vec<_> = rows.iter().filter_map(|r| r.error_code.clone()).collect();
    codes.sort();
    let mut expected: Vec<_> = cases.iter().map(|c| c.1.to_string()).collect();
    expected.sort();
    assert_eq!(codes, expected);
    assert_eq!(failed_events(&mut events).len(), cases.len());

    // Text that is not a ticket at all fails before anything is shown.
    let err = receiver
        .receive_ticket("not a ticket", None, None)
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidTicket);
    assert_eq!(receiver.list_transfers(20).unwrap().len(), cases.len());

    // And a receive that works closes its row as completed.
    let files = receiver
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert!(!receiver.has_active_transfers());
    let rows = receiver.list_transfers(20).unwrap();
    let done: Vec<_> = rows
        .iter()
        .filter(|r| r.state == TransferState::Completed)
        .collect();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].error_code, None);
    assert!(rows.iter().all(|r| r.state.is_terminal()));

    for svc in [sender, receiver] {
        svc.shutdown().await;
    }
}

/// A receive whose future is dropped half way (the caller went away, the runtime is shutting
/// down) runs none of the code after its `await`. The row and the count must still be closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_receive_is_closed_as_interrupted() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;

    let file = d1.path().join("big.bin");
    std::fs::write(&file, b"never arrives").unwrap();
    let share = sender
        .create_p2p_share(vec![file], ShareMode::P2pInstant, SharePolicy::default())
        .await
        .unwrap();
    // The sender goes away: connecting to it now hangs until the network gives up.
    sender.shutdown().await;

    let receive = tokio::spawn({
        let receiver = receiver.clone();
        let uri = share.share_uri.clone();
        async move { receiver.receive_ticket(&uri, None, None).await }
    });
    for _ in 0..100 {
        if receiver.has_active_transfers() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(receiver.has_active_transfers());
    let rows = receiver.list_transfers(10).unwrap();
    assert_eq!(rows[0].state, TransferState::Connecting);
    assert!(
        !receive.is_finished(),
        "the receive must still be in flight for this test to mean anything"
    );

    let mut events = receiver.subscribe();
    receive.abort();
    assert!(receive.await.unwrap_err().is_cancelled());

    assert!(!receiver.has_active_transfers());
    let rows = receiver.list_transfers(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, TransferState::Failed);
    assert_eq!(rows[0].error_code.as_deref(), Some("interrupted"));
    assert_eq!(failed_events(&mut events).len(), 1);

    receiver.shutdown().await;
}

#[tokio::test]
async fn a_transfer_that_panics_is_closed_and_uncounted() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;

    let state = svc.state.clone();
    let panicked = tokio::spawn(async move {
        let _transfer = ActiveTransfer::begin(&state, TransferDirection::Send, "upload.zip");
        assert_eq!(state.transfers.active.count(), 1);
        panic!("simulated panic in the middle of a transfer");
    })
    .await;
    assert!(panicked.unwrap_err().is_panic());

    assert!(!svc.has_active_transfers());
    let rows = svc.list_transfers(10).unwrap();
    assert_eq!(rows[0].state, TransferState::Failed);
    assert_eq!(rows[0].error_code.as_deref(), Some("interrupted"));
}

/// Quitting or crashing mid-transfer leaves rows in a running state that no later run will
/// ever finish. The next start closes them.
#[tokio::test]
async fn transfers_left_running_by_the_last_run_are_failed_at_startup() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("lightning.db");
    // Left "connecting" three weeks ago; nothing has touched the row since.
    let mut stuck = TransferProgressEvent::started(TransferDirection::Receive, "stuck.bin");
    stuck.updated_at -= chrono::TimeDelta::weeks(3);
    let mut mid = TransferProgressEvent::started(TransferDirection::Receive, "mid.bin");
    mid.state = TransferState::Transferring;
    mid.updated_at -= chrono::TimeDelta::days(1);
    let done = TransferProgressEvent::started(TransferDirection::Receive, "done.bin").completed(7);
    {
        let db = StateDb::open(&db_path).unwrap();
        for row in [&stuck, &mid, &done] {
            db.upsert_transfer(row).unwrap();
        }
    }

    let svc = start_desktop_with(
        &lookup,
        dir.path(),
        "Desk",
        StateDb::open(&db_path).unwrap(),
        StoreConfig::InMemory,
    )
    .await
    .unwrap();

    let rows = svc.list_transfers(10).unwrap();
    let row = |id| rows.iter().find(|r| r.task_id == id).unwrap();
    for left_over in [&stuck, &mid] {
        let swept = row(left_over.task_id);
        assert_eq!(swept.state, TransferState::Failed);
        assert_eq!(swept.error_code.as_deref(), Some("interrupted"));
        // Closed where it stood, not moved to "just now".
        assert_eq!(swept.updated_at, left_over.updated_at);
    }
    assert_eq!(row(done.task_id).state, TransferState::Completed);
    // Activity is newest first: the finished transfer stays above the old leftovers.
    let order: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(order, ["done.bin", "mid.bin", "stuck.bin"]);
    assert!(!svc.has_active_transfers());
    svc.shutdown().await;
}

/// The database opens before the blob store is locked. A second instance pointed at the same
/// data directory (`lightning status` next to the desktop app) must give up on the store
/// without having touched the first instance's running transfers.
#[tokio::test]
async fn a_second_instance_does_not_fail_the_first_ones_live_transfers() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("lightning.db");
    let blobs = dir.path().join("blobs");

    let first = start_desktop_with(
        &lookup,
        dir.path(),
        "First",
        StateDb::open(&db_path).unwrap(),
        StoreConfig::Persistent(blobs.clone()),
    )
    .await
    .unwrap();
    let live = ActiveTransfer::begin(&first.state, TransferDirection::Receive, "live.bin");

    let second = start_desktop_with(
        &lookup,
        dir.path(),
        "Second",
        StateDb::open(&db_path).unwrap(),
        StoreConfig::Persistent(blobs),
    )
    .await;
    assert!(second.is_err(), "the blob store is held by the first");

    let rows = first.list_transfers(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].task_id, live.task_id());
    assert_eq!(rows[0].state, TransferState::Connecting);
    assert!(first.has_active_transfers());

    drop(live);
    first.shutdown().await;
}

/// A received file never replaces one the user has, and Activity names the file as it was
/// saved, at the path where it was saved.
#[tokio::test(flavor = "multi_thread")]
async fn a_receive_lands_next_to_a_same_named_file_and_says_so() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;

    let file = d1.path().join("report.txt");
    std::fs::write(&file, b"from the sender").unwrap();
    let share = sender
        .create_p2p_share(vec![file], ShareMode::P2pInstant, SharePolicy::default())
        .await
        .unwrap();

    let dl = d2.path().join("dl");
    std::fs::create_dir_all(&dl).unwrap();
    std::fs::write(dl.join("report.txt"), b"the user's own").unwrap();

    let paths = receiver
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(paths, [dl.join("report (2).txt")]);
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"from the sender");
    assert_eq!(
        std::fs::read(dl.join("report.txt")).unwrap(),
        b"the user's own"
    );

    let rows = receiver.list_transfers(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, TransferState::Completed);
    assert_eq!(rows[0].name, "report (2).txt");
    assert_eq!(rows[0].local_path.as_deref(), Some(paths[0].as_path()));
    sender.shutdown().await;
    receiver.shutdown().await;
}
