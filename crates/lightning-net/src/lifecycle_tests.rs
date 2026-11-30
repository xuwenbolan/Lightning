//! Tests of a transfer's life: progress while it runs, a broken connection resumed, a
//! download or an export cancelled half-way, compact links, and the streaming API.

use crate::control::{BoxFuture, ControlDelegate, LightningControlProtocol, NoopControlDelegate};
use crate::download::{DownloadOptions, RetryPolicy, ShareSource, Staging};
use crate::error::NetError;
use crate::node::{DiscoveryConfig, P2pNode, StoreConfig};
use crate::progress::{ProgressSink, ProgressStage, TransferProgress};
use crate::seed::SeedStream;
use crate::DataAccessAuthorizer;
use iroh::{address_lookup::MemoryLookup, protocol::Router, SecretKey};
use iroh_blobs::{
    api::{proto::ExportProgressItem, Store, TempTag},
    format::collection::Collection,
    provider::events::{AbortReason, EventMask, EventSender, ProviderMessage, ThrottleMode},
    store::mem::MemStore,
    ticket::BlobTicket,
    BlobFormat, BlobsProtocol,
};
use lightning_proto::{
    ChannelKind, ClipboardItem, ControlMessage, LightningTicket, PeerInfo, CONTROL_ALPN,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::tempdir;
use tokio::sync::watch;
use uuid::Uuid;
use walkdir::WalkDir;

async fn node(lookup: &MemoryLookup, store: StoreConfig) -> P2pNode {
    let node = P2pNode::start(
        SecretKey::generate(),
        store,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        Arc::new(NoopControlDelegate),
        DataAccessAuthorizer::new(),
    )
    .await
    .expect("start node");
    lookup.add_endpoint_info(node.endpoint_addr());
    node
}

/// Let `receiver` fetch `hash` from `sender`, as the core does for an authorised request:
/// leases are the only way anyone gets data, trusted devices included.
fn allow(sender: &P2pNode, receiver: &P2pNode, hash: &str) {
    assert!(sender.authorizer().grant_lease_str(
        &receiver.node_id(),
        hash,
        Uuid::new_v4(),
        Instant::now() + Duration::from_secs(3600),
    ));
}

fn payload(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| seed.wrapping_add((i % 251) as u8))
        .collect()
}

/// Every entry below `dir`, relative, folders with a trailing `/`.
///
/// Also called while a cancelled download's staging folder is being removed on another
/// thread: an entry that vanishes between being listed and being looked at is one that is
/// gone, not an error (unwrapping it made the cancel tests fail now and then).
fn names(dir: &Path) -> Vec<String> {
    if !dir.exists() {
        return Vec::new();
    }
    WalkDir::new(dir)
        .min_depth(1)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| match e {
            Ok(e) => Some(e),
            Err(err)
                if err.io_error().map(std::io::Error::kind)
                    == Some(std::io::ErrorKind::NotFound) =>
            {
                None
            }
            Err(err) => panic!("listing {}: {err}", dir.display()),
        })
        .map(|e| {
            let rel = e
                .path()
                .strip_prefix(dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if e.file_type().is_dir() {
                format!("{rel}/")
            } else {
                rel
            }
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
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait until the reported progress satisfies `holds`.
async fn progress_until(
    rx: &mut watch::Receiver<TransferProgress>,
    holds: impl Fn(&TransferProgress) -> bool,
) {
    tokio::time::timeout(Duration::from_secs(20), rx.wait_for(|p| holds(p)))
        .await
        .expect("the progress never got there")
        .expect("the download ended first");
}

/// Every state the progress report goes through, as far as a reader that is woken on each
/// change sees them.
fn record(
    mut rx: watch::Receiver<TransferProgress>,
) -> tokio::task::JoinHandle<Vec<TransferProgress>> {
    tokio::spawn(async move {
        let mut seen = vec![rx.borrow_and_update().clone()];
        while rx.changed().await.is_ok() {
            seen.push(rx.borrow_and_update().clone());
        }
        seen
    })
}

fn quick_retries() -> RetryPolicy {
    RetryPolicy {
        attempts: 3,
        first_delay: Duration::from_millis(50),
        max_delay: Duration::from_millis(100),
    }
}

// --- a sender whose data can be broken or held still on purpose ---

#[derive(Clone, Copy)]
enum Fault {
    /// The first data connection is aborted once it has sent this many bytes.
    BreakFirstAfter(u64),
    /// Every data connection stops sending (without closing) after this many bytes.
    HoldAfter(u64),
}

/// Answers authorisation requests and counts them.
#[derive(Debug, Default)]
struct CountingDelegate {
    asked: AtomicUsize,
    refuse: Option<&'static str>,
}

impl ControlDelegate for CountingDelegate {
    fn on_authorize_share<'a>(
        &'a self,
        _remote_node_id: String,
        _share_id: Uuid,
        _password: Option<String>,
        _requester: Option<PeerInfo>,
    ) -> BoxFuture<'a, ControlMessage> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let refuse = self.refuse;
        Box::pin(async move {
            // A refusal without a code, as a 0.1.0 sender gives it.
            ControlMessage::AuthorizeResponse {
                allowed: refuse.is_none(),
                reason: refuse.map(String::from),
                remaining_downloads: None,
                code: None,
                total_bytes: None,
                file_count: None,
                sender: None,
            }
        })
    }

    fn on_clipboard_push<'a>(
        &'a self,
        _remote_node_id: String,
        _item: ClipboardItem,
        _ephemeral: bool,
        _on_lan: bool,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

struct FaultySender {
    router: Router,
    ticket: String,
    delegate: Arc<CountingDelegate>,
    _store: Store,
    _root: TempTag,
}

/// A sender built from the parts of a node, with the provider's throttle hook (which asks
/// before every chunk it sends) wired to `fault`.
async fn faulty_sender(
    lookup: &MemoryLookup,
    files: &[(&str, Vec<u8>)],
    fault: Fault,
    delegate: CountingDelegate,
) -> FaultySender {
    let store: Store = MemStore::new().into();
    let mut pins = Vec::new();
    let mut entries = Vec::new();
    for (name, data) in files {
        let pin = store
            .blobs()
            .add_bytes(data.clone())
            .temp_tag()
            .await
            .unwrap();
        entries.push((name.to_string(), pin.hash()));
        pins.push(pin);
    }
    let root = Collection::from_iter(entries).store(&store).await.unwrap();

    let mask = EventMask {
        throttle: ThrottleMode::Intercept,
        ..EventMask::DEFAULT
    };
    let (events, mut rx) = EventSender::channel(64, mask);
    tokio::spawn(async move {
        let mut first_connection = None;
        let mut sent: HashMap<u64, u64> = HashMap::new();
        // Answers that are never given: the chunk waits for them.
        let mut held = Vec::new();
        while let Some(message) = rx.recv().await {
            let ProviderMessage::Throttle(msg) = message else {
                continue;
            };
            let connection = msg.inner.connection_id;
            let first = *first_connection.get_or_insert(connection);
            let total = sent.entry(connection).or_default();
            *total += msg.inner.size;
            match fault {
                Fault::BreakFirstAfter(limit) if connection == first && *total > limit => {
                    let _ = msg.tx.send(Err(AbortReason::RateLimited)).await;
                }
                Fault::HoldAfter(limit) if *total > limit => held.push(msg.tx),
                _ => {
                    let _ = msg.tx.send(Ok(())).await;
                }
            }
        }
    });

    // On loopback like the nodes it talks to (see `bind_loopback`).
    let endpoint = crate::node::bind_loopback(SecretKey::generate(), lookup.clone())
        .await
        .unwrap();
    let delegate = Arc::new(delegate);
    let router = Router::builder(endpoint)
        .accept(iroh_blobs::ALPN, BlobsProtocol::new(&store, Some(events)))
        .accept(
            CONTROL_ALPN,
            LightningControlProtocol::new(delegate.clone()),
        )
        .spawn();
    lookup.add_endpoint_info(router.endpoint().addr());
    let ticket = BlobTicket::new(router.endpoint().addr(), root.hash(), BlobFormat::HashSeq);
    drop(pins);
    FaultySender {
        router,
        ticket: ticket.to_string(),
        delegate,
        _store: store,
        _root: root,
    }
}

// --- progress ---

#[tokio::test(flavor = "multi_thread")]
async fn progress_rises_to_the_true_total_and_never_goes_back() {
    let lookup = MemoryLookup::new();
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;

    let src = tempdir().unwrap();
    let folder = src.path().join("album");
    std::fs::create_dir(&folder).unwrap();
    let big = payload(1, 3 * 1024 * 1024 + 17);
    std::fs::write(folder.join("video.bin"), &big).unwrap();
    std::fs::write(folder.join("note.txt"), b"four").unwrap();
    let files_total = big.len() as u64 + 4;

    // Preparing a send counts the selection as it is read.
    let (prepare, prepare_rx) = ProgressSink::new();
    let preparing = record(prepare_rx);
    let seeded = sender
        .seed_share_with(Uuid::new_v4(), &[folder], &prepare)
        .await
        .unwrap();
    allow(&sender, &receiver, &seeded.hash);
    drop(prepare);
    let seen = preparing.await.unwrap();
    let last = seen.last().unwrap();
    assert_eq!(last.stage, ProgressStage::Preparing);
    assert_eq!(
        (last.bytes_done, last.total_bytes),
        (files_total, files_total)
    );
    assert!(seen.windows(2).all(|w| w[0].bytes_done <= w[1].bytes_done));

    let dest = tempdir().unwrap();
    let source = ShareSource::from_blob_ticket(&seeded.blob_ticket).unwrap();
    let (sink, rx) = ProgressSink::new();
    let watching = record(rx);
    let options = DownloadOptions {
        progress: sink,
        ..DownloadOptions::default()
    };
    let got = receiver
        .download_share_from(Uuid::new_v4(), &source, None, dest.path(), &options)
        .await
        .unwrap();
    drop(options);
    let seen = watching.await.unwrap();

    // The size of the files, not of what went over the wire (names, the list of contents).
    assert_eq!(got.total_bytes, files_total);
    assert!(got.fetched_bytes >= files_total, "{}", got.fetched_bytes);
    assert_eq!(got.attempts, 1);
    assert!(
        seen.windows(2).all(|w| w[0].bytes_done <= w[1].bytes_done),
        "{seen:?}"
    );
    let moving: Vec<_> = seen
        .iter()
        .filter(|p| p.stage == ProgressStage::Transferring)
        .collect();
    assert!(!moving.is_empty());
    // The total is known before the bulk of the data arrives, and does not change.
    assert!(
        moving.iter().all(|p| p.total_bytes == files_total),
        "{moving:?}"
    );
    let last = seen.last().unwrap();
    assert_eq!(last.stage, ProgressStage::Saving);
    assert_eq!(
        (last.bytes_done, last.total_bytes),
        (files_total, files_total)
    );
    assert_eq!(last.channel, ChannelKind::LanDirect);
    // Past cancelling only once the files are being given their names.
    assert!(last.committing);
    assert!(seen
        .iter()
        .filter(|p| p.stage != ProgressStage::Saving)
        .all(|p| !p.committing));

    // The same content again, still in the store: 0.1.0 reported 0 bytes for this.
    let again = tempdir().unwrap();
    let got = receiver
        .download_share_from(
            Uuid::new_v4(),
            &source,
            None,
            again.path(),
            &DownloadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(got.total_bytes, files_total);
    assert_eq!(got.fetched_bytes, 0, "nothing had to come over the network");
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

// --- retry and resume ---

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_transfer_is_resumed_not_restarted() {
    let lookup = MemoryLookup::new();
    let big = payload(7, 4 * 1024 * 1024);
    let total = big.len() as u64;
    let sender = faulty_sender(
        &lookup,
        &[("big.bin", big.clone())],
        Fault::BreakFirstAfter(total / 3),
        CountingDelegate::default(),
    )
    .await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    let dest = tempdir().unwrap();

    let (sink, rx) = ProgressSink::new();
    let watching = record(rx);
    let options = DownloadOptions {
        retry: quick_retries(),
        progress: sink,
        ..DownloadOptions::default()
    };
    let got = receiver
        .download_share_from(
            Uuid::new_v4(),
            &ShareSource::from_blob_ticket(&sender.ticket).unwrap(),
            None,
            dest.path(),
            &options,
        )
        .await
        .expect("the second try finishes the download");
    drop(options);
    let seen = watching.await.unwrap();

    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), big);
    assert_eq!(got.attempts, 2);
    // Started over, it would have moved the third that arrived before the break twice.
    assert!(
        got.fetched_bytes < total + total / 8,
        "fetched {} of {total}",
        got.fetched_bytes
    );
    // Each try asks the sender again: a share revoked in between is not fetched further.
    assert_eq!(sender.delegate.asked.load(Ordering::SeqCst), 2);
    // The second try starts from what the first left, not from zero.
    assert!(seen.windows(2).all(|w| w[0].bytes_done <= w[1].bytes_done));
    assert!(seen
        .iter()
        .any(|p| p.attempt == 2 && p.bytes_done >= total / 4));

    sender.router.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_is_not_retried() {
    let lookup = MemoryLookup::new();
    let sender = faulty_sender(
        &lookup,
        &[("a.txt", b"a".to_vec())],
        Fault::BreakFirstAfter(u64::MAX),
        CountingDelegate {
            refuse: Some("share has been revoked"),
            ..CountingDelegate::default()
        },
    )
    .await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    let dest = tempdir().unwrap();
    let options = DownloadOptions {
        retry: quick_retries(),
        ..DownloadOptions::default()
    };
    let err = receiver
        .download_share_from(
            Uuid::new_v4(),
            &ShareSource::from_blob_ticket(&sender.ticket).unwrap(),
            None,
            dest.path(),
            &options,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, NetError::Unauthorized(_)), "{err}");
    assert_eq!(sender.delegate.asked.load(Ordering::SeqCst), 1);
    sender.router.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

// --- cancelling ---

/// Dropping a download is how it is cancelled. Nothing may stay behind: no file, no staging
/// folder, and no hold on the partial data in the store.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_cancelled_mid_transfer_leaves_nothing() {
    let lookup = MemoryLookup::new();
    let big = payload(9, 4 * 1024 * 1024);
    let sender = faulty_sender(
        &lookup,
        &[("big.bin", big)],
        Fault::HoldAfter(1024 * 1024),
        CountingDelegate::default(),
    )
    .await;
    let dirs = tempdir().unwrap();
    let store_dir = dirs.path().join("blobs");
    let receiver = Arc::new(
        node(
            &lookup,
            StoreConfig::PersistentWithGc {
                dir: store_dir.clone(),
                gc_interval: Duration::from_millis(100),
            },
        )
        .await,
    );
    let dest = dirs.path().join("dl");

    let (sink, mut rx) = ProgressSink::new();
    let options = DownloadOptions {
        progress: sink,
        ..DownloadOptions::default()
    };
    let source = ShareSource::from_blob_ticket(&sender.ticket).unwrap();
    let running = {
        let receiver = receiver.clone();
        let dest = dest.clone();
        tokio::spawn(async move {
            receiver
                .download_share_from(Uuid::new_v4(), &source, None, &dest, &options)
                .await
        })
    };
    progress_until(&mut rx, |p| p.bytes_done >= 512 * 1024).await;
    assert!(dir_bytes(&store_dir.join("data")) > 0, "part of it arrived");
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());

    eventually("the partial data leaves the store", || {
        dir_bytes(&store_dir.join("data")) == 0
    })
    .await;
    assert!(names(&dest).is_empty(), "{:?}", names(&dest));
    sender.router.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// Cancelled while the files are being written out: whatever the moment, the destination
/// ends up with the whole download or with nothing, never a part of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_cancelled_while_saving_leaves_nothing_half_written() {
    let lookup = MemoryLookup::new();
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let dirs = tempdir().unwrap();
    let receiver =
        Arc::new(node(&lookup, StoreConfig::Persistent(dirs.path().join("blobs"))).await);
    let src = dirs.path().join("src");
    std::fs::create_dir(&src).unwrap();
    for n in 0..6u8 {
        std::fs::write(src.join(format!("{n}.bin")), payload(n, 2 * 1024 * 1024)).unwrap();
    }
    let seeded = sender.seed_paths(&[src]).await.unwrap();
    allow(&sender, &receiver, &seeded.hash);
    let source = ShareSource::from_blob_ticket(&seeded.blob_ticket).unwrap();

    let dest = dirs.path().join("dl");
    let (sink, mut rx) = ProgressSink::new();
    let options = DownloadOptions {
        progress: sink,
        ..DownloadOptions::default()
    };
    let running = {
        let receiver = receiver.clone();
        let dest = dest.clone();
        tokio::spawn(async move {
            receiver
                .download_share_from(Uuid::new_v4(), &source, None, &dest, &options)
                .await
        })
    };
    progress_until(&mut rx, |p| p.stage == ProgressStage::Saving).await;
    running.abort();
    let finished = running.await.is_ok();

    eventually("no staging folder is left", || {
        names(&dest).iter().all(|n| !n.starts_with(".lightning-"))
    })
    .await;
    let left = names(&dest);
    if finished {
        assert_eq!(left.len(), 7, "{left:?}");
    } else {
        assert!(left.is_empty(), "{left:?}");
    }
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// The store creates the folder a file goes into when it begins an export. A staging folder
/// removed before the store began would come back with a file in it: so the removal waits
/// for the store's first word about the export.
#[tokio::test]
async fn a_staging_folder_is_removed_only_after_the_store_began_its_export() {
    let dest = tempdir().unwrap();
    let mut staging = Staging::create(dest.path()).unwrap();
    let recreated = staging.path().join("sub");
    let store_begins = futures::stream::once(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        // What the store does first: `create_dir_all` of the target's folder.
        std::fs::create_dir_all(&recreated).unwrap();
        ExportProgressItem::Size(1)
    });
    staging.set_unstarted(Box::pin(store_begins));
    drop(staging);
    eventually(
        "the staging folder is gone, the late folder with it",
        || names(dest.path()).is_empty(),
    )
    .await;
}

// --- links and streams ---

/// A compact link has no addresses in it; the receiver finds the sender by its id, here
/// through the lookup that stands in for LAN discovery.
#[tokio::test]
async fn a_compact_link_is_found_by_id_and_takes_the_lan_path() {
    let lookup = MemoryLookup::new();
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    let src = tempdir().unwrap();
    let file = src.path().join("a.txt");
    std::fs::write(&file, b"over the lan").unwrap();
    let seeded = sender.seed_paths(&[file]).await.unwrap();
    allow(&sender, &receiver, &seeded.hash);

    let link = seeded.link(false);
    let LightningTicket::P2pCompact(compact) = &link else {
        panic!("not a compact link");
    };
    assert_eq!(compact.relay_url, None, "no relay in a loopback test");
    let decoded = LightningTicket::decode_uri(&link.encode_uri().unwrap()).unwrap();
    let (share_id, source) = ShareSource::from_ticket(&decoded).unwrap();
    assert_eq!(share_id, seeded.share_id);
    assert_eq!(source.node_id(), sender.node_id());

    let dest = tempdir().unwrap();
    let got = receiver
        .download_share_from(
            share_id,
            &source,
            None,
            dest.path(),
            &DownloadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(&got.exported_paths[0]).unwrap(),
        b"over the lan"
    );
    assert_eq!(got.channel, ChannelKind::LanDirect);
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// Seeding from readers that have no path, and receiving into writers that are not files:
/// what the Android app does with `content://` documents and `MediaStore`.
#[tokio::test]
async fn streams_in_and_writers_out() {
    let lookup = MemoryLookup::new();
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let dirs = tempdir().unwrap();
    let receiver = node(&lookup, StoreConfig::Persistent(dirs.path().join("blobs"))).await;

    // A file read only through its descriptor, its path already gone.
    let big = payload(5, 3 * 1024 * 1024 + 17);
    let path = dirs.path().join("video.bin");
    std::fs::write(&path, &big).unwrap();
    let opened = tokio::fs::File::open(&path).await.unwrap();
    std::fs::remove_file(&path).unwrap();
    let (sink, rx) = ProgressSink::new();
    let seeded = sender
        .seed_streams(
            Uuid::new_v4(),
            "2 items".into(),
            vec![
                SeedStream {
                    name: "video.bin".into(),
                    reader: Box::new(opened),
                    size_hint: Some(big.len() as u64),
                },
                SeedStream {
                    name: "notes/hello.txt".into(),
                    reader: Box::new(std::io::Cursor::new(b"hello".to_vec())),
                    size_hint: None,
                },
                SeedStream {
                    name: "empty.txt".into(),
                    reader: Box::new(std::io::Cursor::new(Vec::new())),
                    size_hint: Some(0),
                },
                SeedStream {
                    name: "VIDEO.bin".into(),
                    reader: Box::new(std::io::Cursor::new(b"same name".to_vec())),
                    size_hint: None,
                },
            ],
            &sink,
        )
        .await
        .unwrap();
    allow(&sender, &receiver, &seeded.hash);
    assert_eq!(seeded.file_count, 4);
    assert_eq!(seeded.total_bytes, big.len() as u64 + 5 + 9);
    assert!(seeded.is_dir);
    assert_eq!(rx.borrow().bytes_done, seeded.total_bytes);
    assert_eq!(sender.pinned_share_ids().await.unwrap(), [seeded.share_id]);

    for hostile in ["../escape.txt", "/etc/passwd", ""] {
        let refused = sender
            .seed_streams(
                Uuid::new_v4(),
                "x".into(),
                vec![SeedStream {
                    name: hostile.into(),
                    reader: Box::new(std::io::Cursor::new(Vec::new())),
                    size_hint: None,
                }],
                &ProgressSink::none(),
            )
            .await;
        assert!(
            matches!(refused, Err(NetError::InvalidPath(_))),
            "{hostile:?}"
        );
    }

    let source = ShareSource::from_ticket(&seeded.link(false)).unwrap().1;
    let fetched = receiver
        .fetch_share(seeded.share_id, &source, None, &DownloadOptions::default())
        .await
        .unwrap();
    assert_eq!(fetched.total_bytes, seeded.total_bytes);
    let mut out = HashMap::new();
    for (index, entry) in fetched.entries.iter().enumerate() {
        let mut sink = Vec::new();
        let written = fetched.write_entry_to(index, &mut sink).await.unwrap();
        assert_eq!(written, entry.size);
        out.insert(entry.name.clone(), sink);
    }
    assert_eq!(out["video.bin"], big);
    assert_eq!(out["notes/hello.txt"], b"hello");
    assert_eq!(out["VIDEO (2).bin"], b"same name");
    assert!(out["empty.txt"].is_empty());
    assert!(fetched.write_entry_to(99, Vec::new()).await.is_err());
    drop(fetched);

    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// A source that breaks off half-way makes no share and holds nothing in the store; a
/// writer that fills up reports it instead of claiming the entry was written.
#[tokio::test]
async fn a_broken_reader_or_a_full_writer_is_an_error() {
    let lookup = MemoryLookup::new();
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;

    let broken = tokio::io::AsyncReadExt::chain(
        std::io::Cursor::new(payload(1, 300 * 1024)),
        failing_reader(),
    );
    let failed = sender
        .seed_streams(
            Uuid::new_v4(),
            "x".into(),
            vec![
                SeedStream {
                    name: "fine.txt".into(),
                    reader: Box::new(std::io::Cursor::new(b"fine".to_vec())),
                    size_hint: None,
                },
                SeedStream {
                    name: "broken.bin".into(),
                    reader: Box::new(broken),
                    size_hint: None,
                },
            ],
            &ProgressSink::none(),
        )
        .await;
    assert!(matches!(failed, Err(NetError::Io(_))), "{failed:?}");
    assert!(sender.pinned_share_ids().await.unwrap().is_empty());

    let seeded = sender
        .seed_streams(
            Uuid::new_v4(),
            "big.bin".into(),
            vec![SeedStream {
                name: "big.bin".into(),
                reader: Box::new(std::io::Cursor::new(payload(2, 256 * 1024))),
                size_hint: None,
            }],
            &ProgressSink::none(),
        )
        .await
        .unwrap();
    allow(&sender, &receiver, &seeded.hash);
    let source = ShareSource::from_ticket(&seeded.link(false)).unwrap().1;
    let fetched = receiver
        .fetch_share(seeded.share_id, &source, None, &DownloadOptions::default())
        .await
        .unwrap();
    let mut small = [0u8; 1024];
    let full = fetched
        .write_entry_to(0, std::io::Cursor::new(&mut small[..]))
        .await;
    assert!(matches!(full, Err(NetError::Export(_))), "{full:?}");
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// A reader whose source went away: every read fails.
fn failing_reader() -> impl tokio::io::AsyncRead + Send + Unpin {
    struct Failing;
    impl tokio::io::AsyncRead for Failing {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            _: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Err(std::io::Error::other("the document was closed")))
        }
    }
    Failing
}

#[test]
fn retries_back_off_and_stop_at_the_ceiling() {
    let policy = RetryPolicy::default();
    assert_eq!(policy.attempts, 4);
    let delays: Vec<_> = (1..=5).map(|n| policy.delay(n)).collect();
    assert_eq!(
        delays,
        [1, 2, 4, 8, 8].map(Duration::from_secs),
        "doubling, capped"
    );
    assert_eq!(RetryPolicy::NONE.attempts, 1);
}

/// A shutdown that has to be cut short (iroh waiting on a connection that never closes)
/// still closes the store and gives up the directory: the next node opens it as it was,
/// without treating it as damaged, and the seeded content is there.
#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_cut_short_still_hands_the_store_on() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let file = dir.path().join("kept.bin");
    std::fs::write(&file, payload(9, 64 * 1024)).unwrap();
    let store = || StoreConfig::Persistent(dir.path().join("blobs"));

    let first = node(&lookup, store()).await;
    let seeded = first.seed_paths(std::slice::from_ref(&file)).await.unwrap();
    assert!(first.shutdown_within(Duration::ZERO).await.is_err());
    // Asked again, it is over already.
    first.shutdown().await.unwrap();

    let second = tokio::time::timeout(Duration::from_secs(20), node(&lookup, store()))
        .await
        .expect("the store is free for the next node");
    assert!(second.store_reset().is_none());
    assert!(second.has_collection(&seeded.hash).await);
    second.shutdown().await.unwrap();
    drop(first);
}
