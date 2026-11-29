//! Retention: what housekeeping removes and what it must leave alone. The rounds are run
//! with an explicit clock, months ahead of the rows' times.

use super::*;
use chrono::Duration;
use lightning_proto::{ShareMode, TransferDirection, TransferProgressEvent};
use tempfile::tempdir;

#[tokio::test]
async fn old_history_logs_and_leftovers_go_and_current_things_stay() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let db = &svc.state.db;

    db.upsert_transfer(
        &TransferProgressEvent::started(TransferDirection::Receive, "done").completed(1),
    )
    .unwrap();
    db.upsert_transfer(&TransferProgressEvent::started(
        TransferDirection::Receive,
        "running",
    ))
    .unwrap();
    let file = dir.path().join("a.txt");
    std::fs::write(&file, b"a").unwrap();
    let stopped = svc
        .create_p2p_share(
            vec![file.clone()],
            ShareMode::P2pSeeding,
            Default::default(),
        )
        .await
        .unwrap();
    svc.revoke_share(stopped.id).await.unwrap();
    let active = svc
        .create_p2p_share(vec![file], ShareMode::P2pSeeding, Default::default())
        .await
        .unwrap();

    let tmp = dir.path().join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("upload-1.zip"), b"plaintext").unwrap();

    // Today nothing is old enough. (The temp file is new too.)
    let report = svc.run_housekeeping_once(Utc::now());
    assert_eq!(
        report.transfers + report.shares + report.temp_files,
        0,
        "{report:?}"
    );

    // A hundred days on, with a log file from today that will be old by then.
    let logs = dir.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let today = format!("lightning.log.{}", Utc::now().format("%Y-%m-%d"));
    std::fs::write(logs.join(&today), b"{}\n").unwrap();
    let later = Utc::now() + Duration::days(100);
    let report = svc.run_housekeeping_once(later);
    assert_eq!(report.transfers, 1);
    assert_eq!(report.shares, 1);
    assert_eq!(report.log_files, 1);
    assert_eq!(report.temp_files, 1);

    let names: Vec<_> = svc
        .list_transfers(10)
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, ["running"]);
    let shares: Vec<_> = svc
        .list_shares()
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(shares, [active.id]);
    assert!(!tmp.join("upload-1.zip").exists());
    assert!(!logs.join(&today).exists());
    svc.shutdown().await;
}

/// A temp file can belong to a transfer that is running; nothing is swept then.
#[tokio::test]
async fn temp_files_are_left_alone_while_a_transfer_runs() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let tmp = dir.path().join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("in-use.lenc"), b"x").unwrap();

    let _running = svc.state.transfers.active.begin();
    let report = svc.run_housekeeping_once(Utc::now() + Duration::days(2));
    assert_eq!(report.temp_files, 0);
    assert!(tmp.join("in-use.lenc").exists());
    svc.shutdown().await;
}
