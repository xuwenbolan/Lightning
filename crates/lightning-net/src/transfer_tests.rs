//! Tests that drive whole nodes over an in-memory address lookup: what a receive does to the
//! destination folder, what a share and a download leave in the blob store, and how a
//! download ends when the other side misbehaves.

use crate::control::{LightningControlProtocol, NoopControlDelegate};
use crate::download::{DownloadTimeouts, DownloadedContent};
use crate::error::{NetError, NetStage};
use crate::node::{DiscoveryConfig, P2pNode, StoreConfig};
use crate::seed::SeededContent;
use crate::DataAccessAuthorizer;
use iroh::{
    address_lookup::MemoryLookup,
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler, Router},
    Endpoint, SecretKey,
};
use iroh_blobs::{
    format::collection::Collection, store::fs::FsStore, ticket::BlobTicket, BlobFormat, Hash,
};
use lightning_proto::CONTROL_ALPN;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tempfile::tempdir;
use uuid::Uuid;
use walkdir::WalkDir;

async fn node(lookup: &MemoryLookup, store: StoreConfig) -> P2pNode {
    try_node(lookup, store).await.expect("start node")
}

async fn try_node(lookup: &MemoryLookup, store: StoreConfig) -> Result<P2pNode, NetError> {
    let node = P2pNode::start(
        SecretKey::generate(),
        store,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        Arc::new(NoopControlDelegate),
        DataAccessAuthorizer::new(),
    )
    .await?;
    lookup.add_endpoint_info(node.endpoint_addr());
    Ok(node)
}

/// Who `receive` gets a lease from: `(receiver, sender, sender's authorizer)`.
type Lessor = (String, String, Arc<DataAccessAuthorizer>);
static LESSORS: Mutex<Vec<Lessor>> = Mutex::new(Vec::new());

/// From now on `receive` lets `receiver` fetch what it asks `sender` for: it grants the lease
/// an authorised request gets from the core. These tests are about the transfer and not
/// about leases (`authorizer.rs` has those); there is no lease-free path for anyone.
fn trust(sender: &P2pNode, receiver: &P2pNode) {
    LESSORS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((receiver.node_id(), sender.node_id(), sender.authorizer()));
}

/// The lease for `ticket` that `trust` promised, if one did.
fn lease_for(receiver: &P2pNode, ticket: &str) {
    let Ok(ticket) = ticket.parse::<BlobTicket>() else {
        return;
    };
    let sender = ticket.addr().id.to_string();
    let receiver = receiver.node_id();
    for (r, s, authorizer) in LESSORS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
    {
        if *r == receiver && *s == sender {
            authorizer.grant_lease(
                &receiver,
                ticket.hash(),
                Uuid::new_v4(),
                Instant::now() + Duration::from_secs(3600),
            );
        }
    }
}

/// A sender and a receiver with in-memory stores; the receiver may fetch from the sender.
async fn pair(lookup: &MemoryLookup) -> (P2pNode, P2pNode) {
    let sender = node(lookup, StoreConfig::InMemory).await;
    let receiver = node(lookup, StoreConfig::InMemory).await;
    trust(&sender, &receiver);
    (sender, receiver)
}

async fn receive(
    receiver: &P2pNode,
    ticket: &str,
    dest: &Path,
) -> Result<DownloadedContent, NetError> {
    lease_for(receiver, ticket);
    receiver
        .download_share(Uuid::new_v4(), ticket, None, None, dest)
        .await
}

/// A collection exactly as given, with no say from `seed_share`: what a sender from before
/// this code (or a hostile one) can put on the wire.
async fn seed_raw(node: &P2pNode, entries: &[(&str, &[u8])]) -> String {
    let mut pins = Vec::new();
    let mut named = Vec::new();
    for (name, data) in entries {
        let pin = node
            .store
            .blobs()
            .add_bytes(data.to_vec())
            .temp_tag()
            .await
            .unwrap();
        named.push((name.to_string(), pin.hash()));
        pins.push(pin);
    }
    let root = Collection::from_iter(named)
        .store(&node.store)
        .await
        .unwrap();
    node.store
        .tags()
        .set(format!("share-{}", Uuid::new_v4()), root.hash_and_format())
        .await
        .unwrap();
    BlobTicket::new(node.endpoint_addr(), root.hash(), root.format()).to_string()
}

/// Every file below `dir`, relative and `/`-separated, with its content. Folders appear
/// with a trailing `/`.
fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in WalkDir::new(dir).min_depth(1).sort_by_file_name() {
        let entry = entry.unwrap();
        let rel = entry
            .path()
            .strip_prefix(dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if entry.file_type().is_dir() {
            found.push((format!("{rel}/"), Vec::new()));
        } else {
            found.push((rel, std::fs::read(entry.path()).unwrap()));
        }
    }
    found
}

fn names(dir: &Path) -> Vec<String> {
    tree(dir).into_iter().map(|(name, _)| name).collect()
}

fn rel(paths: &[PathBuf], base: &Path) -> Vec<String> {
    paths
        .iter()
        .map(|p| {
            p.strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect()
}

fn dir_bytes(dir: &Path) -> u64 {
    WalkDir::new(dir)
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

const FAST_GC: Duration = Duration::from_millis(150);

fn fast_gc_store(dir: &Path) -> StoreConfig {
    StoreConfig::PersistentWithGc {
        dir: dir.to_path_buf(),
        gc_interval: FAST_GC,
    }
}

/// Larger than the store keeps inline, so it is a file under `data/`.
fn payload(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| seed.wrapping_add((i % 251) as u8))
        .collect()
}

// --- receiving into a folder that is not empty ---

/// 0.1.0 exported every entry straight to `dest/<name>` with a truncating create: whatever
/// the user had under that name was gone, and the call returned Ok.
#[tokio::test]
async fn a_receive_never_replaces_what_is_already_there() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let src = tempdir().unwrap();
    let dest = tempdir().unwrap();
    let dl = dest.path();

    let file = src.path().join("notes.txt");
    std::fs::write(&file, b"remote content").unwrap();
    let folder = src.path().join("album");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("one.jpg"), b"their one").unwrap();
    let seeded_file = sender.seed_paths(&[file]).await.unwrap();
    let seeded_folder = sender.seed_paths(&[folder]).await.unwrap();

    std::fs::write(dl.join("notes.txt"), b"my precious local notes").unwrap();
    std::fs::create_dir(dl.join("album")).unwrap();
    std::fs::write(dl.join("album/one.jpg"), b"my one").unwrap();
    std::fs::write(dl.join("album/mine.jpg"), b"only mine").unwrap();

    let got = receive(&receiver, &seeded_file.blob_ticket, dl)
        .await
        .unwrap();
    // The path that is reported is the path the file really has.
    assert_eq!(rel(&got.exported_paths, dl), ["notes (2).txt"]);
    assert_eq!(
        std::fs::read(&got.exported_paths[0]).unwrap(),
        b"remote content"
    );
    assert_eq!(got.total_bytes, 14);

    // The same share again is a third file, not a replacement of the second.
    let again = receive(&receiver, &seeded_file.blob_ticket, dl)
        .await
        .unwrap();
    assert_eq!(rel(&again.exported_paths, dl), ["notes (3).txt"]);

    // A folder goes next to the one that is there, never into it.
    let got = receive(&receiver, &seeded_folder.blob_ticket, dl)
        .await
        .unwrap();
    assert_eq!(rel(&got.exported_paths, dl), ["album (2)/one.jpg"]);

    assert_eq!(
        tree(dl),
        [
            ("album/".to_string(), vec![]),
            ("album/mine.jpg".to_string(), b"only mine".to_vec()),
            ("album/one.jpg".to_string(), b"my one".to_vec()),
            ("album (2)/".to_string(), vec![]),
            ("album (2)/one.jpg".to_string(), b"their one".to_vec()),
            ("notes (2).txt".to_string(), b"remote content".to_vec()),
            ("notes (3).txt".to_string(), b"remote content".to_vec()),
            ("notes.txt".to_string(), b"my precious local notes".to_vec()),
        ]
    );
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_receive_does_not_write_through_a_link_at_the_final_name() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let src = tempdir().unwrap();
    let dest = tempdir().unwrap();
    let elsewhere = tempdir().unwrap();

    let file = src.path().join("report.txt");
    std::fs::write(&file, b"received").unwrap();
    let seeded = sender.seed_paths(&[file]).await.unwrap();

    let victim = elsewhere.path().join("victim.txt");
    std::fs::write(&victim, b"untouched").unwrap();
    std::os::unix::fs::symlink(&victim, dest.path().join("report.txt")).unwrap();
    // Dangling: a plain create would follow it and make the file over there.
    std::os::unix::fs::symlink(
        elsewhere.path().join("planted.txt"),
        dest.path().join("report (2).txt"),
    )
    .unwrap();

    let got = receive(&receiver, &seeded.blob_ticket, dest.path())
        .await
        .unwrap();
    assert_eq!(rel(&got.exported_paths, dest.path()), ["report (3).txt"]);
    assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
    assert_eq!(names(elsewhere.path()), ["victim.txt"]);
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// Two selections with one base name used to be one collection entry twice: both sides
/// counted two files and one arrived, holding the second one's content.
#[tokio::test]
async fn same_named_selections_arrive_as_separate_items() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let src = tempdir().unwrap();
    let dest = tempdir().unwrap();
    for quarter in ["q1", "q2"] {
        let dir = src.path().join(quarter);
        std::fs::create_dir_all(dir.join("figures")).unwrap();
        std::fs::write(dir.join("report.txt"), format!("{quarter} report")).unwrap();
        std::fs::write(dir.join("figures/chart.csv"), format!("{quarter} chart")).unwrap();
    }

    let seeded = sender
        .seed_paths(&[
            src.path().join("q1/report.txt"),
            src.path().join("q2/report.txt"),
            src.path().join("q1/figures"),
            src.path().join("q2/figures"),
        ])
        .await
        .unwrap();
    assert_eq!(seeded.file_count, 4);

    let got = receive(&receiver, &seeded.blob_ticket, dest.path())
        .await
        .unwrap();
    assert_eq!(
        rel(&got.exported_paths, dest.path()),
        [
            "report.txt",
            "report (2).txt",
            "figures/chart.csv",
            "figures (2)/chart.csv"
        ]
    );
    let content: Vec<_> = got
        .exported_paths
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect();
    assert_eq!(content, ["q1 report", "q2 report", "q1 chart", "q2 chart"]);
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// What a sender that does not tell same-named items apart (0.1.0) puts on the wire, plus
/// names that differ only in case: nothing may be lost on this side either.
#[tokio::test]
async fn repeated_and_case_colliding_names_in_one_share_all_arrive() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let dest = tempdir().unwrap();
    let ticket = seed_raw(
        &sender,
        &[
            ("report.txt", b"first"),
            ("report.txt", b"second"),
            ("Report.TXT", b"third"),
            ("docs/a.txt", b"fourth"),
            ("docs/a.txt", b"fifth"),
            ("DOCS/a.txt", b"sixth"),
        ],
    )
    .await;

    let got = receive(&receiver, &ticket, dest.path()).await.unwrap();
    assert_eq!(got.exported_paths.len(), 6);
    let mut unique = got.exported_paths.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 6, "two entries were given one path");
    let content: Vec<_> = got
        .exported_paths
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect();
    assert_eq!(
        content,
        ["first", "second", "third", "fourth", "fifth", "sixth"]
    );
    let paths = rel(&got.exported_paths, dest.path());
    assert_eq!(paths[..2], ["report.txt", "report (2).txt"]);
    assert_eq!(paths[3..5], ["docs/a.txt", "docs/a (2).txt"]);
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// The sender chooses the names. One name for every entry must not make the receiver look
/// at the disk once per earlier copy for each of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_thousand_entries_with_one_name_all_arrive() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let dest = tempdir().unwrap();
    let contents: Vec<Vec<u8>> = (0..1000u32).map(|n| n.to_le_bytes().to_vec()).collect();
    let entries: Vec<(&str, &[u8])> = contents
        .iter()
        .enumerate()
        .map(|(n, data)| {
            (
                if n % 2 == 0 {
                    "same.txt"
                } else {
                    "dir/same.txt"
                },
                data.as_slice(),
            )
        })
        .collect();
    let ticket = seed_raw(&sender, &entries).await;

    let got = receive(&receiver, &ticket, dest.path()).await.unwrap();
    assert_eq!(got.exported_paths.len(), 1000);
    let mut unique = got.exported_paths.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 1000);
    for (path, data) in got.exported_paths.iter().zip(&contents) {
        assert_eq!(&std::fs::read(path).unwrap(), data);
    }
    let paths = rel(&got.exported_paths, dest.path());
    assert_eq!(
        paths[..4],
        [
            "same.txt",
            "dir/same.txt",
            "same (2).txt",
            "dir/same (2).txt"
        ]
    );
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test]
async fn names_this_machine_cannot_store_are_adapted_not_fatal() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let dest = tempdir().unwrap();
    let long = format!("{}.txt", "x".repeat(400));
    let ticket = seed_raw(
        &sender,
        &[
            ("line\nbreak.txt", b"control character"),
            (long.as_str(), b"too long"),
            ("dir/photo\u{202E}gpj.exe", b"disguised"),
            ("What is this?.pdf", b"question mark"),
            ("NUL.txt", b"device name"),
        ],
    )
    .await;

    let got = receive(&receiver, &ticket, dest.path()).await.unwrap();
    let paths = rel(&got.exported_paths, dest.path());
    assert_eq!(paths.len(), 5);
    assert_eq!(paths[0], "line_break.txt");
    assert!(paths[1].len() <= 255 && paths[1].ends_with(".txt"));
    assert_eq!(paths[2], "dir/photo_gpj.exe");
    if cfg!(windows) {
        assert_eq!(paths[3..], ["What is this_.pdf", "_NUL.txt"]);
    } else {
        assert_eq!(paths[3..], ["What is this?.pdf", "NUL.txt"]);
    }
    for path in &got.exported_paths {
        assert!(path.is_file(), "{path:?} was reported but is not there");
    }
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_share_that_reaches_outside_the_folder_is_refused_whole() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    for hostile in ["../escape.txt", "a/../../escape.txt", "/tmp/escape.txt"] {
        let outer = tempdir().unwrap();
        let dest = outer.path().join("dl");
        let ticket = seed_raw(&sender, &[("fine.txt", b"fine"), (hostile, b"evil")]).await;

        let err = receive(&receiver, &ticket, &dest).await.unwrap_err();
        assert!(matches!(err, NetError::InvalidPath(_)), "{hostile}: {err}");
        // Not the other side's text: it would end up in logs and in the Activity row.
        assert!(!err.to_string().contains("escape"), "{err}");
        // Nothing arrived: not the bad entry, not the good one before it, no staging folder,
        // not even the destination folder. The share is refused before anything is written.
        assert!(names(outer.path()).is_empty(), "{:?}", names(outer.path()));
    }
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_receive_that_cannot_be_saved_fails_as_an_export_error_and_leaves_nothing() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let src = tempdir().unwrap();
    let dest = tempdir().unwrap();
    let file = src.path().join("a.txt");
    std::fs::write(&file, b"a").unwrap();
    let seeded = sender.seed_paths(&[file]).await.unwrap();

    // The destination "folder" is a file.
    let blocked = dest.path().join("not-a-folder");
    std::fs::write(&blocked, b"in the way").unwrap();
    let err = receive(&receiver, &seeded.blob_ticket, &blocked)
        .await
        .unwrap_err();
    assert!(matches!(err, NetError::Export(_)), "{err}");
    assert_eq!(names(dest.path()), ["not-a-folder"]);
    assert_eq!(std::fs::read(&blocked).unwrap(), b"in the way");
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// A crash in the middle of an export leaves its staging folder in the download folder.
#[tokio::test]
async fn what_a_crashed_receive_left_behind_does_not_block_the_next() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let src = tempdir().unwrap();
    let dest = tempdir().unwrap();
    let file = src.path().join("movie.mkv");
    std::fs::write(&file, b"the whole movie").unwrap();
    let seeded = sender.seed_paths(&[file]).await.unwrap();

    let leftover = dest.path().join(".lightning-0123456789ab-download.part");
    std::fs::create_dir(&leftover).unwrap();
    std::fs::write(leftover.join("movie.mkv"), b"the wh").unwrap();

    let got = receive(&receiver, &seeded.blob_ticket, dest.path())
        .await
        .unwrap();
    assert_eq!(rel(&got.exported_paths, dest.path()), ["movie.mkv"]);
    assert_eq!(
        std::fs::read(&got.exported_paths[0]).unwrap(),
        b"the whole movie"
    );
    // Too recent to be sure it is abandoned, so it is left alone; and this receive's own
    // staging folder is gone.
    assert_eq!(
        names(dest.path()),
        [
            ".lightning-0123456789ab-download.part/",
            ".lightning-0123456789ab-download.part/movie.mkv",
            "movie.mkv"
        ]
    );
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

// --- what a folder share carries ---

#[tokio::test]
async fn a_folder_arrives_with_its_empty_folders() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let src = tempdir().unwrap();
    let dest = tempdir().unwrap();
    let root = src.path().join("project");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("build/cache")).unwrap();
    std::fs::create_dir_all(root.join("logs")).unwrap();
    std::fs::write(root.join("src/main.rs"), b"fn main() {}").unwrap();
    std::fs::write(root.join("empty.txt"), b"").unwrap();

    let seeded = sender
        .seed_paths(std::slice::from_ref(&root))
        .await
        .unwrap();
    // The manifest is not one of the share's files.
    assert_eq!(seeded.file_count, 2);
    assert_eq!(seeded.total_bytes, 12);
    assert!(seeded.is_dir);

    let got = receive(&receiver, &seeded.blob_ticket, dest.path())
        .await
        .unwrap();
    assert_eq!(
        names(dest.path()),
        [
            "project/",
            "project/build/",
            "project/build/cache/",
            "project/empty.txt",
            "project/logs/",
            "project/src/",
            "project/src/main.rs",
        ]
    );
    assert_eq!(got.total_bytes, 12);
    // Files in the share's order, then the folders that came empty.
    assert_eq!(
        rel(&got.exported_paths, dest.path()),
        [
            "project/empty.txt",
            "project/src/main.rs",
            "project/build/cache",
            "project/logs"
        ]
    );

    // A folder with nothing in it at all used to be "contains no files".
    let bare = src.path().join("bare");
    std::fs::create_dir(&bare).unwrap();
    let seeded = sender.seed_paths(&[bare]).await.unwrap();
    assert_eq!(seeded.file_count, 0);
    let got = receive(&receiver, &seeded.blob_ticket, dest.path())
        .await
        .unwrap();
    assert_eq!(rel(&got.exported_paths, dest.path()), ["bare"]);
    assert!(dest.path().join("bare").is_dir());

    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn executables_stay_executable_and_links_never_lead_out_of_the_selection() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let src = tempdir().unwrap();
    let dest = tempdir().unwrap();
    std::fs::write(src.path().join("id_rsa"), b"PRIVATE KEY").unwrap();
    let root = src.path().join("tool");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("run.sh"), b"#!/bin/sh\necho hi\n").unwrap();
    std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(root.join("readme.txt"), b"read me").unwrap();
    std::fs::set_permissions(
        root.join("readme.txt"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    symlink("run.sh", root.join("start")).unwrap();
    symlink("../id_rsa", root.join("key")).unwrap();
    symlink(src.path(), root.join("up")).unwrap();

    let seeded = sender
        .seed_paths(std::slice::from_ref(&root))
        .await
        .unwrap();
    assert_eq!(seeded.skipped.symlinks, 2);
    assert_eq!(seeded.skipped.total(), 2);
    assert_eq!(seeded.file_count, 3);

    let got = receive(&receiver, &seeded.blob_ticket, dest.path())
        .await
        .unwrap();
    assert_eq!(
        names(dest.path()),
        ["tool/", "tool/readme.txt", "tool/run.sh", "tool/start"]
    );
    assert_eq!(got.exported_paths.len(), 3);
    let out = dest.path().join("tool");
    assert_ne!(
        mode(&out.join("run.sh")) & 0o100,
        0,
        "run.sh lost its exec bit"
    );
    assert_eq!(mode(&out.join("readme.txt")) & 0o111, 0);
    // The link inside the folder came as the file it points to, executable like it.
    assert!(!out.join("start").is_symlink());
    assert_eq!(
        std::fs::read(out.join("start")).unwrap(),
        b"#!/bin/sh\necho hi\n"
    );
    assert_ne!(mode(&out.join("start")) & 0o100, 0);
    // Nothing from outside the selected folder went anywhere.
    for (_, content) in tree(dest.path()) {
        assert_ne!(content, b"PRIVATE KEY");
    }

    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// A manifest is the sender's word. It can name folders to create and files to mark; it
/// cannot reach outside the download, and a file that merely has its name is a file.
#[tokio::test]
async fn a_hostile_or_fake_manifest_cannot_do_harm() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;

    let outer = tempdir().unwrap();
    let dest = outer.path().join("dl");
    let evil = br#"{"lightning_manifest":1,"empty_dirs":["../../planted"],"executable":["../x"]}"#;
    let ticket = seed_raw(
        &sender,
        &[("a.txt", b"a"), (".lightning-manifest.json", evil)],
    )
    .await;
    let err = receive(&receiver, &ticket, &dest).await.unwrap_err();
    assert!(matches!(err, NetError::InvalidPath(_)), "{err}");
    assert!(names(outer.path()).is_empty(), "{:?}", names(outer.path()));

    // Not a manifest, just a file called like one (and one that is not last).
    let dest = tempdir().unwrap();
    let ticket = seed_raw(
        &sender,
        &[
            (".lightning-manifest.json", b"{\"lightning_manifest\":1}"),
            ("a.txt", b"a"),
            ("sub/.lightning-manifest.json", b"just some json"),
        ],
    )
    .await;
    let got = receive(&receiver, &ticket, dest.path()).await.unwrap();
    assert_eq!(got.exported_paths.len(), 3);
    assert_eq!(
        names(dest.path()),
        [
            ".lightning-manifest.json",
            "a.txt",
            "sub/",
            "sub/.lightning-manifest.json"
        ]
    );
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

// --- the blob store ---

/// 0.1.0 kept every file it ever sent and every file it ever received in the store, for
/// good. A received file is now held only until it is exported.
#[tokio::test(flavor = "multi_thread")]
async fn a_received_file_does_not_stay_in_the_store() {
    let lookup = MemoryLookup::new();
    let dirs = tempdir().unwrap();
    let recv_store = dirs.path().join("recv-blobs");
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let receiver = node(&lookup, fast_gc_store(&recv_store)).await;
    trust(&sender, &receiver);

    let big = payload(3, 3 * 1024 * 1024);
    let file = dirs.path().join("big.bin");
    std::fs::write(&file, &big).unwrap();
    let seeded = sender.seed_paths(&[file]).await.unwrap();

    let dest = dirs.path().join("dl");
    let got = receive(&receiver, &seeded.blob_ticket, &dest)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), big);

    eventually("the store gives up its copy of a finished download", || {
        dir_bytes(&recv_store.join("data")) < 64 * 1024
    })
    .await;
    assert!(!receiver.has_collection(&seeded.hash).await);
    // The user's file is not the store's to delete.
    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), big);

    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// The collector runs while a download is under way and finds blobs that no tag names.
/// Without the pin the download takes out, it deletes them from under the fetch.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_in_progress_is_safe_from_the_collector() {
    let lookup = MemoryLookup::new();
    let dirs = tempdir().unwrap();
    let recv_store = dirs.path().join("recv-blobs");
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let receiver = node(
        &lookup,
        StoreConfig::PersistentWithGc {
            dir: recv_store.clone(),
            gc_interval: Duration::from_millis(15),
        },
    )
    .await;
    trust(&sender, &receiver);

    let root = dirs.path().join("many");
    std::fs::create_dir(&root).unwrap();
    let mut expected = Vec::new();
    for n in 0..24u8 {
        let data = payload(n, 700 * 1024);
        std::fs::write(root.join(format!("part-{n:02}.bin")), &data).unwrap();
        expected.push(data);
    }
    let seeded = sender.seed_paths(&[root]).await.unwrap();

    let dest = dirs.path().join("dl");
    let got = receive(&receiver, &seeded.blob_ticket, &dest)
        .await
        .unwrap();
    assert_eq!(got.exported_paths.len(), 24);
    for (path, data) in got.exported_paths.iter().zip(&expected) {
        assert_eq!(&std::fs::read(path).unwrap(), data);
    }
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// Releasing a share frees its data, and only its data: a second share of the same files
/// has its own hold on them.
#[tokio::test(flavor = "multi_thread")]
async fn releasing_a_share_reclaims_its_data_unless_another_share_has_the_same() {
    let lookup = MemoryLookup::new();
    let dirs = tempdir().unwrap();
    let send_store = dirs.path().join("send-blobs");
    let sender = node(&lookup, fast_gc_store(&send_store)).await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    trust(&sender, &receiver);
    let data_dir = send_store.join("data");

    let big = payload(9, 2 * 1024 * 1024);
    let file = dirs.path().join("video.bin");
    std::fs::write(&file, &big).unwrap();
    let other = dirs.path().join("other.bin");
    std::fs::write(&other, payload(77, 1024 * 1024)).unwrap();

    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    let seeded_first = sender
        .seed_share(first, std::slice::from_ref(&file))
        .await
        .unwrap();
    let seeded_second = sender
        .seed_share(second, std::slice::from_ref(&file))
        .await
        .unwrap();
    let seeded_other = sender.seed_paths(&[other]).await.unwrap();
    assert_eq!(
        seeded_first.hash, seeded_second.hash,
        "same files, same content"
    );
    let mut pinned = sender.pinned_share_ids().await.unwrap();
    pinned.sort();
    let mut expected = vec![first, second, seeded_other.share_id];
    expected.sort();
    assert_eq!(pinned, expected);

    // Imports left nothing pinned on their own: what holds the data is the shares' tags.
    assert!(sender
        .release_share_content(seeded_other.share_id)
        .await
        .unwrap());
    eventually("the released share's data is deleted", || {
        dir_bytes(&data_dir) < 3 * 1024 * 1024
    })
    .await;

    assert!(sender.release_share_content(first).await.unwrap());
    assert!(
        !sender.release_share_content(first).await.unwrap(),
        "already released"
    );
    // Several rounds of the collector later the twin is whole and can be downloaded.
    tokio::time::sleep(FAST_GC * 6).await;
    assert!(dir_bytes(&data_dir) >= 2 * 1024 * 1024);
    assert!(sender.has_collection(&seeded_second.hash).await);
    let dest = dirs.path().join("dl");
    let got = receive(&receiver, &seeded_second.blob_ticket, &dest)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), big);

    assert!(sender.release_share_content(second).await.unwrap());
    eventually("the last share's data is deleted", || {
        dir_bytes(&data_dir) < 64 * 1024
    })
    .await;
    assert!(!sender.has_collection(&seeded_second.hash).await);
    assert!(sender.pinned_share_ids().await.unwrap().is_empty());

    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// A lease only opens the door. A transfer that is still running when the lease runs out
/// (hours of a large share over a relay) still needs the content: the open connection that
/// fetched it is what says so.
#[tokio::test(flavor = "multi_thread")]
async fn content_stays_in_use_while_a_connection_that_fetched_it_is_open() {
    let lookup = MemoryLookup::new();
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    let src = tempdir().unwrap();
    let file = src.path().join("long.bin");
    std::fs::write(&file, payload(5, 256 * 1024)).unwrap();
    let seeded = sender.seed_paths(&[file]).await.unwrap();
    let ticket: BlobTicket = seeded.blob_ticket.parse().unwrap();
    let authorizer = sender.authorizer();
    assert!(!authorizer.is_content_in_use(&seeded.hash));

    authorizer.grant_lease(
        &receiver.node_id(),
        ticket.hash(),
        Uuid::new_v4(),
        Instant::now() + Duration::from_millis(300),
    );
    assert!(authorizer.is_content_in_use(&seeded.hash), "leased");
    let conn = receiver
        .endpoint()
        .connect(ticket.addr().clone(), iroh_blobs::ALPN)
        .await
        .unwrap();
    receiver
        .store
        .remote()
        .fetch(conn.clone(), ticket.hash_and_format())
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        authorizer.is_content_in_use(&seeded.hash),
        "the lease ran out while the connection is still open"
    );
    conn.close(0u32.into(), b"done");
    eventually("the closed connection no longer holds the content", || {
        !authorizer.is_content_in_use(&seeded.hash)
    })
    .await;
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// A store as 0.1.0 left it: every imported file under a generated persistent tag, every
/// collection under another, nothing ever removed. One share is still active.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_full_of_orphans_is_reclaimed_and_the_live_share_survives() {
    let lookup = MemoryLookup::new();
    let dirs = tempdir().unwrap();
    let store_dir = dirs.path().join("blobs");
    let data_dir = store_dir.join("data");
    let live_data = payload(1, 2 * 1024 * 1024);

    // Written the way 0.1.0 wrote: a bare `.await` on the import, `tags().create` on the
    // collection, and a store that never collects.
    let live_hash = {
        let old = FsStore::load(&store_dir).await.unwrap();
        let mut live_hash = None;
        for (n, data) in [
            live_data.clone(),
            payload(2, 2 * 1024 * 1024),
            payload(3, 2 * 1024 * 1024),
        ]
        .into_iter()
        .enumerate()
        {
            let file = dirs.path().join(format!("old-{n}.bin"));
            std::fs::write(&file, data).unwrap();
            let imported = old.blobs().add_path(&file).await.unwrap();
            let root = Collection::from_iter([(format!("old-{n}.bin"), imported.hash)])
                .store(&old)
                .await
                .unwrap();
            old.tags().create(root.hash_and_format()).await.unwrap();
            if n == 0 {
                live_hash = Some(root.hash().to_string());
            }
        }
        old.shutdown().await.unwrap();
        live_hash.unwrap()
    };
    assert!(dir_bytes(&data_dir) >= 6 * 1024 * 1024);

    let sender = node(&lookup, fast_gc_store(&store_dir)).await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    trust(&sender, &receiver);
    // Everything is still there before anyone says what is live: old tags protect it.
    tokio::time::sleep(FAST_GC * 4).await;
    assert!(dir_bytes(&data_dir) >= 6 * 1024 * 1024);

    let live_share = Uuid::new_v4();
    let dropped = sender
        .retain_share_content(&[(live_share, live_hash.clone())])
        .await
        .unwrap();
    assert_eq!(dropped, 6, "three file tags and three collection tags");
    assert_eq!(sender.pinned_share_ids().await.unwrap(), [live_share]);

    eventually("the orphans are deleted", || {
        dir_bytes(&data_dir) < 3 * 1024 * 1024
    })
    .await;
    tokio::time::sleep(FAST_GC * 4).await;
    assert!(
        dir_bytes(&data_dir) >= 2 * 1024 * 1024,
        "the live share lost its data"
    );

    let ticket: String = BlobTicket::new(
        sender.endpoint_addr(),
        live_hash.parse().unwrap(),
        BlobFormat::HashSeq,
    )
    .to_string();
    let dest = dirs.path().join("dl");
    let got = receive(&receiver, &ticket, &dest).await.unwrap();
    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), live_data);

    // Running it again changes nothing.
    assert_eq!(
        sender
            .retain_share_content(&[(live_share, live_hash)])
            .await
            .unwrap(),
        0
    );
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

// --- opening the store ---

#[tokio::test(flavor = "multi_thread")]
async fn a_store_in_use_is_an_error_and_is_never_moved_aside() {
    let lookup = MemoryLookup::new();
    let dirs = tempdir().unwrap();
    let store_dir = dirs.path().join("blobs");
    let siblings = || {
        let mut found: Vec<_> = std::fs::read_dir(dirs.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        found.sort();
        found
    };

    let first = node(&lookup, StoreConfig::Persistent(store_dir.clone())).await;
    let second = try_node(&lookup, StoreConfig::Persistent(store_dir.clone())).await;
    assert!(matches!(second, Err(NetError::StoreInUse)));
    assert_eq!(siblings(), ["blobs", "blobs.lock"]);
    assert!(first.store_reset().is_none());

    // Shut down, the store is free again, in the same process and at once.
    first.shutdown().await.unwrap();
    let third = node(&lookup, StoreConfig::Persistent(store_dir.clone())).await;
    assert!(third.store_reset().is_none());
    third.shutdown().await.unwrap();
    drop(third);

    // A holder that does not take the lock file, as an instance of 0.1.0 would not: the
    // database's own lock is recognised for what it is.
    let old = FsStore::load(&store_dir).await.unwrap();
    let blocked = try_node(&lookup, StoreConfig::Persistent(store_dir.clone())).await;
    assert!(matches!(blocked, Err(NetError::StoreInUse)));
    assert_eq!(siblings(), ["blobs", "blobs.lock"]);
    old.shutdown().await.unwrap();
}

/// A store that cannot be opened used to keep the app from starting, on every start.
#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_store_is_moved_aside_and_the_node_starts_empty() {
    let lookup = MemoryLookup::new();
    let dirs = tempdir().unwrap();

    // A database that is not one.
    let store_dir = dirs.path().join("blobs");
    std::fs::create_dir(&store_dir).unwrap();
    std::fs::write(store_dir.join("blobs.db"), b"this is not a database").unwrap();
    let node_a = node(&lookup, StoreConfig::Persistent(store_dir.clone())).await;
    let backup = node_a
        .store_reset()
        .expect("the reset is reported")
        .to_path_buf();
    assert!(backup
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("blobs.bad-"));
    assert_eq!(
        std::fs::read(backup.join("blobs.db")).unwrap(),
        b"this is not a database"
    );
    // The new store works.
    let file = dirs.path().join("a.txt");
    std::fs::write(&file, b"fresh start").unwrap();
    let seeded = node_a.seed_paths(&[file]).await.unwrap();
    assert!(node_a.has_collection(&seeded.hash).await);
    node_a.shutdown().await.unwrap();

    // A healthy store is not reported as reset the next time.
    let again = node(&lookup, StoreConfig::Persistent(store_dir.clone())).await;
    assert!(again.store_reset().is_none());
    assert!(again.has_collection(&seeded.hash).await);
    again.shutdown().await.unwrap();

    // A file where the store's folder belongs.
    let in_the_way = dirs.path().join("occupied");
    std::fs::write(&in_the_way, b"a file").unwrap();
    let node_b = node(&lookup, StoreConfig::Persistent(in_the_way.clone())).await;
    let backup = node_b.store_reset().expect("the reset is reported");
    assert_eq!(std::fs::read(backup).unwrap(), b"a file");
    assert!(in_the_way.is_dir());
    node_b.shutdown().await.unwrap();
}

// --- a sender that goes quiet ---

/// Accepts connections and streams and never says anything.
#[derive(Debug, Clone)]
struct Silent;

impl ProtocolHandler for Silent {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let _stream = connection.accept_bi().await;
        connection.closed().await;
        Ok(())
    }
}

async fn endpoint(lookup: &MemoryLookup) -> Endpoint {
    // On loopback like the nodes it talks to (see `bind_loopback`).
    crate::node::bind_loopback(SecretKey::generate(), lookup.clone())
        .await
        .unwrap()
}

fn ticket_for(router: &Router) -> String {
    BlobTicket::new(
        router.endpoint().addr(),
        Hash::new(b"content that never comes"),
        BlobFormat::HashSeq,
    )
    .to_string()
}

/// Short, but the answer to the authorisation gets time for a slow CI machine: a late one
/// would end the test as `Timeout(Authorize)`, not the stall it is about.
const QUICK: DownloadTimeouts = DownloadTimeouts {
    connect: Duration::from_secs(10),
    reply: Duration::from_secs(2),
    stall: Duration::from_millis(400),
};

/// Keep-alives hold the connection open, so nothing but the download's own watch ever ends
/// this: 0.1.0 waited for as long as the app ran.
#[tokio::test]
async fn a_sender_that_stops_sending_is_given_up_on() {
    let lookup = MemoryLookup::new();
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    let dest = tempdir().unwrap();

    // Answers the authorisation, then never sends a byte of data.
    let stalling = Router::builder(endpoint(&lookup).await)
        .accept(
            CONTROL_ALPN,
            LightningControlProtocol::new(Arc::new(NoopControlDelegate)),
        )
        .accept(iroh_blobs::ALPN, Silent)
        .spawn();
    lookup.add_endpoint_info(stalling.endpoint().addr());

    let started = Instant::now();
    let err = receiver
        .download_share_with(
            Uuid::new_v4(),
            &ticket_for(&stalling),
            None,
            dest.path(),
            &QUICK,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, NetError::Timeout(NetStage::Transfer)),
        "{err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    assert!(names(dest.path()).is_empty());

    // Never answers the authorisation either.
    let mute = Router::builder(endpoint(&lookup).await)
        .accept(CONTROL_ALPN, Silent)
        .accept(iroh_blobs::ALPN, Silent)
        .spawn();
    lookup.add_endpoint_info(mute.endpoint().addr());
    let err = receiver
        .download_share_with(
            Uuid::new_v4(),
            &ticket_for(&mute),
            None,
            dest.path(),
            &QUICK,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, NetError::Timeout(NetStage::Authorize)),
        "{err}"
    );

    stalling.shutdown().await.unwrap();
    mute.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_sender_that_cannot_be_reached_is_a_connect_failure() {
    let lookup = MemoryLookup::new();
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    let dest = tempdir().unwrap();

    // An endpoint that existed and is gone; its address is still known.
    let gone = Router::builder(endpoint(&lookup).await).spawn();
    lookup.add_endpoint_info(gone.endpoint().addr());
    let ticket = ticket_for(&gone);
    gone.shutdown().await.unwrap();

    let impatient = DownloadTimeouts {
        connect: Duration::from_millis(500),
        ..QUICK
    };
    let err = receiver
        .download_share_with(Uuid::new_v4(), &ticket, None, dest.path(), &impatient)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            NetError::Connect(_) | NetError::Timeout(NetStage::Connect)
        ),
        "{err}"
    );

    // A ticket that is not for a share is refused before anything is dialled.
    let raw = BlobTicket::new(receiver.endpoint_addr(), Hash::new(b"x"), BlobFormat::Raw);
    let err = receiver
        .download_share(Uuid::new_v4(), &raw.to_string(), None, None, dest.path())
        .await
        .unwrap_err();
    assert!(matches!(err, NetError::InvalidTicket(_)), "{err}");
    let err = receiver
        .download_share(Uuid::new_v4(), "not a ticket", None, None, dest.path())
        .await
        .unwrap_err();
    assert!(matches!(err, NetError::InvalidTicket(_)), "{err}");
    receiver.shutdown().await.unwrap();
}

/// What `seed_share` says about itself has to be what a receiver gets.
#[tokio::test]
async fn seeding_reports_the_share_it_made() {
    let lookup = MemoryLookup::new();
    let (sender, receiver) = pair(&lookup).await;
    let src = tempdir().unwrap();
    let file = src.path().join("one.txt");
    std::fs::write(&file, b"12345").unwrap();

    let id = Uuid::new_v4();
    let seeded: SeededContent = sender
        .seed_share(id, std::slice::from_ref(&file))
        .await
        .unwrap();
    assert_eq!(seeded.share_id, id);
    assert_eq!(seeded.name, "one.txt");
    assert_eq!(
        (seeded.file_count, seeded.total_bytes, seeded.is_dir),
        (1, 5, false)
    );
    assert_eq!(seeded.skipped.total(), 0);
    assert_eq!(sender.pinned_share_ids().await.unwrap(), [id]);

    assert!(matches!(
        sender.seed_paths(&[]).await,
        Err(NetError::InvalidPath(_))
    ));
    assert!(matches!(
        sender.seed_paths(&[src.path().join("missing.txt")]).await,
        Err(NetError::Io(_))
    ));
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}
