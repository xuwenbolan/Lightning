//! Tests of the speed work: large files over several streams and from several senders,
//! resumed and cancelled; the QUIC windows and congestion controller the node runs with;
//! and that none of it reaches data without a lease.

use crate::control::{BoxFuture, ControlDelegate, LightningControlProtocol, NoopControlDelegate};
use crate::download::{DownloadOptions, RetryPolicy, ShareSource};
use crate::node::{bind_loopback_tuned, DiscoveryConfig, P2pNode, StoreConfig};
use crate::parallel::ParallelFetch;
use crate::progress::{ProgressSink, TransferProgress};
use crate::serve::{ServeEvent, ServeInfo, ServeObserver};
use crate::transport::{CongestionControl, TransportTuning};
use crate::DataAccessAuthorizer;
use iroh::{
    address_lookup::MemoryLookup,
    endpoint::{Connection, PathId},
    protocol::{AcceptError, ProtocolHandler, Router},
    SecretKey,
};
use iroh_blobs::{
    api::{Store, TempTag},
    format::collection::Collection,
    protocol::{ChunkRanges, ChunkRangesExt, GetRequest},
    provider::events::{
        AbortReason, EventMask, EventSender, ProviderMessage, RequestMode, ThrottleMode,
    },
    store::mem::MemStore,
    ticket::BlobTicket,
    BlobFormat, BlobsProtocol, Hash,
};
use lightning_proto::{ClipboardItem, ControlMessage, LightningTicket, PeerInfo, CONTROL_ALPN};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::tempdir;
use tokio::sync::watch;
use uuid::Uuid;
use walkdir::WalkDir;

const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;

/// Small enough for a test to cut a few megabytes into eight pieces.
fn eager() -> ParallelFetch {
    ParallelFetch {
        streams: 4,
        min_blob_bytes: MIB as u64,
        min_piece_bytes: 256 * KIB as u64,
    }
}

async fn node_tuned(lookup: &MemoryLookup, store: StoreConfig, tuning: TransportTuning) -> P2pNode {
    let node = P2pNode::start_tuned(
        SecretKey::generate(),
        store,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        Arc::new(NoopControlDelegate),
        DataAccessAuthorizer::new(),
        tuning,
    )
    .await
    .expect("start node");
    lookup.add_endpoint_info(node.endpoint_addr());
    node
}

async fn node(lookup: &MemoryLookup, store: StoreConfig) -> P2pNode {
    node_tuned(lookup, store, TransportTuning::default()).await
}

/// What the core does for an authorised request: the only way to the data.
fn allow(sender: &P2pNode, receiver: &P2pNode, hash: &str) {
    assert!(sender.authorizer().grant_lease_str(
        &receiver.node_id(),
        hash,
        Uuid::new_v4(),
        Instant::now() + Duration::from_secs(3600),
    ));
}

/// Bytes that do not repeat at any short period, so that a chunk written to the wrong place
/// cannot go unnoticed.
fn payload(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

fn names(dir: &Path) -> Vec<String> {
    if !dir.exists() {
        return Vec::new();
    }
    WalkDir::new(dir)
        .min_depth(1)
        .into_iter()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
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

fn link(blob_ticket: &str) -> LightningTicket {
    LightningTicket::P2p {
        share_id: Uuid::new_v4(),
        blob_ticket: blob_ticket.to_owned(),
        name: "share".into(),
        is_dir: false,
        requires_password: false,
    }
}

#[derive(Debug, Default)]
struct Served(Mutex<Vec<ServeEvent>>);

impl ServeObserver for Served {
    fn on_serve_event(&self, _serve: &ServeInfo, event: ServeEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Served {
    async fn delivered(&self) -> u64 {
        for _ in 0..500 {
            let last = self.0.lock().unwrap().last().copied();
            match last {
                Some(ServeEvent::Delivered { bytes_sent }) => return bytes_sent,
                Some(ServeEvent::Aborted { cause, .. }) => panic!("aborted: {cause:?}"),
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        panic!("never delivered: {:?}", self.0.lock().unwrap());
    }
}

// --- a sender whose GETs are counted and whose data can be slowed, broken or held ---

#[derive(Clone, Copy)]
enum Behaviour {
    /// Every chunk waits this long before it goes out.
    Slow(Duration),
    /// The first data connection is aborted once it has sent this many bytes.
    BreakFirstAfter(u64),
    /// Every data connection stops sending (without closing) after this many bytes.
    HoldAfter(u64),
    /// Refuses every authorisation.
    Refuse,
}

#[derive(Debug)]
struct Gatekeeper {
    allow: bool,
    /// The password every authorisation came with.
    passwords: Arc<Mutex<Vec<Option<String>>>>,
}

impl ControlDelegate for Gatekeeper {
    fn on_authorize_share<'a>(
        &'a self,
        _remote_node_id: String,
        _share_id: Uuid,
        password: Option<String>,
        _requester: Option<PeerInfo>,
    ) -> BoxFuture<'a, ControlMessage> {
        self.passwords.lock().unwrap().push(password);
        let allowed = self.allow;
        Box::pin(async move {
            ControlMessage::AuthorizeResponse {
                allowed,
                reason: (!allowed).then(|| "no".to_owned()),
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

struct TestSender {
    router: Router,
    ticket: String,
    gets: Arc<Mutex<Vec<GetRequest>>>,
    passwords: Arc<Mutex<Vec<Option<String>>>>,
    _store: Store,
    _root: TempTag,
}

impl TestSender {
    fn gets(&self) -> Vec<GetRequest> {
        self.gets.lock().unwrap().clone()
    }

    /// GETs that asked for one chunk range of one file and nothing else.
    fn pieces(&self) -> Vec<(u64, ChunkRanges)> {
        self.gets()
            .iter()
            // The size check repeats its last range for every file: no piece.
            .filter(|get| !get.ranges.is_infinite())
            .filter_map(|get| {
                let asked: Vec<(u64, ChunkRanges)> = get
                    .ranges
                    .iter_non_empty_infinite()
                    .map(|(offset, r)| (offset, r.clone()))
                    .collect();
                match asked.as_slice() {
                    [(offset, ranges)] if *offset >= 2 => Some((*offset, ranges.clone())),
                    _ => None,
                }
            })
            .collect()
    }
}

async fn test_sender(
    lookup: &MemoryLookup,
    files: &[(&str, Vec<u8>)],
    behaviour: Behaviour,
) -> TestSender {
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
        get: RequestMode::Notify,
        throttle: ThrottleMode::Intercept,
        ..EventMask::DEFAULT
    };
    let (events, mut rx) = EventSender::channel(256, mask);
    let gets = Arc::new(Mutex::new(Vec::new()));
    let seen = gets.clone();
    tokio::spawn(async move {
        let mut first_connection = None;
        let mut sent: HashMap<u64, u64> = HashMap::new();
        let mut held = Vec::new();
        while let Some(message) = rx.recv().await {
            let msg = match message {
                ProviderMessage::GetRequestReceivedNotify(msg) => {
                    seen.lock().unwrap().push(msg.request.clone());
                    continue;
                }
                ProviderMessage::Throttle(msg) => msg,
                _ => continue,
            };
            let connection = msg.inner.connection_id;
            let first = *first_connection.get_or_insert(connection);
            let total = sent.entry(connection).or_default();
            *total += msg.inner.size;
            match behaviour {
                Behaviour::BreakFirstAfter(limit) if connection == first && *total > limit => {
                    let _ = msg.tx.send(Err(AbortReason::RateLimited)).await;
                }
                Behaviour::HoldAfter(limit) if *total > limit => held.push(msg.tx),
                Behaviour::Slow(wait) => {
                    tokio::spawn(async move {
                        tokio::time::sleep(wait).await;
                        let _ = msg.tx.send(Ok(())).await;
                    });
                }
                _ => {
                    let _ = msg.tx.send(Ok(())).await;
                }
            }
        }
    });

    // On loopback like the nodes it talks to (see `bind_loopback`): bound to every
    // interface, it would advertise addresses a loopback-bound receiver cannot send to on
    // macOS and Windows, and every download from it would stall.
    let endpoint = bind_loopback_tuned(
        SecretKey::generate(),
        lookup.clone(),
        &TransportTuning::default(),
    )
    .await
    .unwrap();
    let passwords = Arc::new(Mutex::new(Vec::new()));
    let gatekeeper = Arc::new(Gatekeeper {
        allow: !matches!(behaviour, Behaviour::Refuse),
        passwords: passwords.clone(),
    });
    let router = Router::builder(endpoint)
        .accept(iroh_blobs::ALPN, BlobsProtocol::new(&store, Some(events)))
        .accept(CONTROL_ALPN, LightningControlProtocol::new(gatekeeper))
        .spawn();
    lookup.add_endpoint_info(router.endpoint().addr());
    let ticket = BlobTicket::new(router.endpoint().addr(), root.hash(), BlobFormat::HashSeq);
    drop(pins);
    TestSender {
        router,
        ticket: ticket.to_string(),
        gets,
        passwords,
        _store: store,
        _root: root,
    }
}

fn quick_retries() -> RetryPolicy {
    RetryPolicy {
        attempts: 3,
        first_delay: Duration::from_millis(50),
        max_delay: Duration::from_millis(100),
    }
}

// --- parallel ranges ---

/// The store's concurrent writes into one blob (untested in iroh-blobs itself) on the
/// persistent store a desktop uses: the file arrives whole and right, the progress adds up,
/// and the sender, which sees several GETs for one file at once, counts it once.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_arrives_whole_over_several_streams() {
    let lookup = MemoryLookup::new();
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let dirs = tempdir().unwrap();
    let receiver = node(&lookup, StoreConfig::Persistent(dirs.path().join("blobs"))).await;
    let served = Arc::new(Served::default());
    sender.authorizer().set_serve_observer(served.clone());

    let src = dirs.path().join("src");
    std::fs::create_dir(&src).unwrap();
    let big = payload(1, 6 * MIB + 123);
    std::fs::write(src.join("video.bin"), &big).unwrap();
    std::fs::write(src.join("note.txt"), b"four").unwrap();
    let files_total = big.len() as u64 + 4;
    let seeded = sender.seed_paths(std::slice::from_ref(&src)).await.unwrap();
    allow(&sender, &receiver, &seeded.hash);

    let (sink, rx) = ProgressSink::new();
    let watching = record(rx);
    let options = DownloadOptions {
        progress: sink,
        parallel: eager(),
        ..DownloadOptions::default()
    };
    let dest = dirs.path().join("dl");
    let source = ShareSource::from_blob_ticket(&seeded.blob_ticket).unwrap();
    let got = receiver
        .download_share_from(Uuid::new_v4(), &source, None, &dest, &options)
        .await
        .unwrap();
    drop(options);
    let seen = watching.await.unwrap();

    let video = got
        .exported_paths
        .iter()
        .find(|p| p.ends_with("video.bin"))
        .unwrap();
    assert_eq!(std::fs::read(video).unwrap(), big);
    // The same BLAKE3 hash the share names it by.
    assert_eq!(Hash::new(std::fs::read(video).unwrap()), Hash::new(&big));
    assert_eq!(got.total_bytes, files_total);
    assert_eq!(got.attempts, 1);
    // Nothing fetched twice.
    assert!(
        got.fetched_bytes >= files_total && got.fetched_bytes < files_total + 64 * KIB as u64,
        "{}",
        got.fetched_bytes
    );
    assert!(seen.windows(2).all(|w| w[0].bytes_done <= w[1].bytes_done));
    assert_eq!(seen.last().unwrap().bytes_done, files_total);

    // The manifest is a file to the sender's meter, and a few hundred bytes.
    let sent = served.delivered().await;
    assert!(
        sent >= files_total && sent < files_total + 4 * KIB as u64,
        "{sent} of {files_total}"
    );
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_is_asked_for_in_disjoint_pieces_one_per_get() {
    let lookup = MemoryLookup::new();
    let big = payload(2, 6 * MIB);
    let sender = test_sender(
        &lookup,
        &[("a.txt", b"small".to_vec()), ("big.bin", big.clone())],
        Behaviour::Slow(Duration::ZERO),
    )
    .await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    let dest = tempdir().unwrap();
    let options = DownloadOptions {
        parallel: eager(),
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
        .unwrap();
    assert_eq!(
        std::fs::read(
            got.exported_paths
                .iter()
                .find(|p| p.ends_with("big.bin"))
                .unwrap()
        )
        .unwrap(),
        big
    );

    let pieces = sender.pieces();
    // `big.bin` is the second file: offset 3.
    assert!(pieces.len() >= 4, "{pieces:?}");
    assert!(pieces.iter().all(|(offset, _)| *offset == 3), "{pieces:?}");
    let mut union = ChunkRanges::empty();
    let mut asked = 0;
    for (_, ranges) in &pieces {
        assert!(ranges.is_disjoint(&union), "a chunk was asked for twice");
        union = union.union(ranges);
        asked += 1;
    }
    assert!(asked >= 4);
    // Everything but the last block, which the size check before the transfer brought.
    let last = (big.len() as u64).div_ceil(1024);
    assert!(
        union.is_superset(&ChunkRanges::chunks(0..last - 16)),
        "{union:?}"
    );
    assert!(
        ChunkRanges::chunks(0..last).is_superset(&union),
        "{union:?}"
    );
    sender.router.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_parallel_download_resumes_only_its_holes() {
    let lookup = MemoryLookup::new();
    let big = payload(3, 6 * MIB);
    let total = big.len() as u64;
    let sender = test_sender(
        &lookup,
        &[("big.bin", big.clone())],
        Behaviour::BreakFirstAfter(total / 3),
    )
    .await;
    let dirs = tempdir().unwrap();
    let receiver = node(&lookup, StoreConfig::Persistent(dirs.path().join("blobs"))).await;
    let options = DownloadOptions {
        retry: quick_retries(),
        parallel: eager(),
        ..DownloadOptions::default()
    };
    let got = receiver
        .download_share_from(
            Uuid::new_v4(),
            &ShareSource::from_blob_ticket(&sender.ticket).unwrap(),
            None,
            &dirs.path().join("dl"),
            &options,
        )
        .await
        .expect("the second try finishes the download");
    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), big);
    assert_eq!(got.attempts, 2);
    // Started over, it would have moved the third that arrived before the break twice.
    assert!(
        got.fetched_bytes < total + total / 8,
        "fetched {} of {total}",
        got.fetched_bytes
    );
    sender.router.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_parallel_download_cancelled_mid_transfer_leaves_nothing() {
    let lookup = MemoryLookup::new();
    let sender = test_sender(
        &lookup,
        &[("big.bin", payload(4, 6 * MIB))],
        Behaviour::HoldAfter(MIB as u64),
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
        parallel: eager(),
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
    tokio::time::timeout(
        Duration::from_secs(20),
        rx.wait_for(|p| p.bytes_done >= 512 * KIB as u64),
    )
    .await
    .expect("the progress never got there")
    .expect("the download ended first");
    assert!(sender.pieces().len() > 1, "several pieces were under way");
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

// --- several senders ---

#[tokio::test(flavor = "multi_thread")]
async fn a_mirror_takes_a_share_of_the_pieces() {
    let lookup = MemoryLookup::new();
    let big = payload(5, 6 * MIB);
    let files = [("big.bin", big.clone())];
    // Slowed down, so that the mirror is up before the sender has done everything alone.
    let slow = Behaviour::Slow(Duration::from_millis(1));
    let sender = test_sender(&lookup, &files, slow).await;
    let mirror = test_sender(&lookup, &files, slow).await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;

    let source = ShareSource::from_blob_ticket(&sender.ticket)
        .unwrap()
        .with_mirror(&link(&mirror.ticket), None)
        .unwrap();
    assert_eq!(source.mirror_count(), 1);
    let dest = tempdir().unwrap();
    let options = DownloadOptions {
        parallel: eager(),
        ..DownloadOptions::default()
    };
    let got = receiver
        .download_share_from(Uuid::new_v4(), &source, None, dest.path(), &options)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), big);
    assert!(!sender.pieces().is_empty());
    assert!(!mirror.pieces().is_empty(), "the mirror sent nothing");
    // Between them, no chunk twice.
    let mut union = ChunkRanges::empty();
    for (_, ranges) in sender.pieces().iter().chain(mirror.pieces().iter()) {
        assert!(ranges.is_disjoint(&union));
        union = union.union(ranges);
    }
    sender.router.shutdown().await.unwrap();
    mirror.router.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

/// A mirror is another node: it is asked with the password given for its own share, never
/// with the one the link's sender takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_mirror_never_sees_the_senders_password() {
    let lookup = MemoryLookup::new();
    let big = payload(7, 6 * MIB);
    let files = [("big.bin", big.clone())];
    let slow = Behaviour::Slow(Duration::from_millis(1));
    let sender = test_sender(&lookup, &files, slow).await;
    let open_mirror = test_sender(&lookup, &files, slow).await;
    let locked_mirror = test_sender(&lookup, &files, slow).await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;

    let source = ShareSource::from_blob_ticket(&sender.ticket)
        .unwrap()
        .with_mirror(&link(&open_mirror.ticket), None)
        .unwrap()
        .with_mirror(&link(&locked_mirror.ticket), Some("mirror-secret".into()))
        .unwrap();
    assert!(!format!("{source:?}").contains("mirror-secret"));
    let dest = tempdir().unwrap();
    let options = DownloadOptions {
        parallel: eager(),
        ..DownloadOptions::default()
    };
    let got = receiver
        .download_share_from(
            Uuid::new_v4(),
            &source,
            Some("sender-secret".into()),
            dest.path(),
            &options,
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), big);
    // Every authorisation each of them got (the slow sender keeps the download going until
    // both mirrors are up, as in the test above) came with its own password.
    let only = |s: &TestSender, expected: Option<&str>| {
        let asked = s.passwords.lock().unwrap().clone();
        assert!(!asked.is_empty());
        assert!(asked.iter().all(|p| p.as_deref() == expected), "{asked:?}");
    };
    only(&sender, Some("sender-secret"));
    only(&open_mirror, None);
    only(&locked_mirror, Some("mirror-secret"));
    sender.router.shutdown().await.unwrap();
    open_mirror.router.shutdown().await.unwrap();
    locked_mirror.router.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mirror_that_refuses_or_breaks_off_costs_only_the_try() {
    let lookup = MemoryLookup::new();
    let big = payload(6, 6 * MIB);
    let files = [("big.bin", big.clone())];
    let sender = test_sender(&lookup, &files, Behaviour::Slow(Duration::from_millis(1))).await;
    let refusing = test_sender(&lookup, &files, Behaviour::Refuse).await;
    let breaking = test_sender(
        &lookup,
        &files,
        Behaviour::BreakFirstAfter(256 * KIB as u64),
    )
    .await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    let source = ShareSource::from_blob_ticket(&sender.ticket)
        .unwrap()
        .with_mirror(&link(&refusing.ticket), None)
        .unwrap()
        .with_mirror(&link(&breaking.ticket), None)
        .unwrap();
    let dest = tempdir().unwrap();
    let options = DownloadOptions {
        retry: RetryPolicy::NONE,
        parallel: eager(),
        ..DownloadOptions::default()
    };
    let got = receiver
        .download_share_from(Uuid::new_v4(), &source, None, dest.path(), &options)
        .await
        .expect("the sender alone finishes what the mirrors did not");
    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), big);
    assert_eq!(got.attempts, 1);
    assert!(refusing.gets().is_empty(), "a refusing mirror got no GET");
    sender.router.shutdown().await.unwrap();
    refusing.router.shutdown().await.unwrap();
    breaking.router.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mirror_must_have_the_same_content() {
    let lookup = MemoryLookup::new();
    let a = test_sender(&lookup, &[("a", b"one".to_vec())], Behaviour::Refuse).await;
    let b = test_sender(&lookup, &[("a", b"two".to_vec())], Behaviour::Refuse).await;
    let source = ShareSource::from_blob_ticket(&a.ticket).unwrap();
    assert!(source.clone().with_mirror(&link(&b.ticket), None).is_err());
    // The sender itself is no mirror of itself.
    let same = source.with_mirror(&link(&a.ticket), None).unwrap();
    assert_eq!(same.mirror_count(), 0);
    a.router.shutdown().await.unwrap();
    b.router.shutdown().await.unwrap();
}

// --- the lease ---

/// A range GET is a GET: on a data connection a lease let in, it is refused for any root
/// that lease is not for. Mirrors and parallel pieces have no way around this.
#[tokio::test(flavor = "multi_thread")]
async fn range_requests_need_a_lease_like_any_other() {
    let lookup = MemoryLookup::new();
    let sender = node(&lookup, StoreConfig::InMemory).await;
    let receiver = node(&lookup, StoreConfig::InMemory).await;
    let src = tempdir().unwrap();
    std::fs::write(src.path().join("a.bin"), payload(7, 64 * KIB)).unwrap();
    std::fs::write(src.path().join("b.bin"), payload(8, 64 * KIB)).unwrap();
    let a = sender
        .seed_paths(&[src.path().join("a.bin")])
        .await
        .unwrap();
    let b = sender
        .seed_paths(&[src.path().join("b.bin")])
        .await
        .unwrap();
    allow(&sender, &receiver, &a.hash);

    let range_get = |root: &str| {
        GetRequest::builder()
            .root(ChunkRanges::all())
            .offset(1, ChunkRanges::all())
            .offset(2, ChunkRanges::chunks(0..16))
            .build(root.parse::<Hash>().unwrap())
    };
    let conn = receiver
        .endpoint()
        .connect(sender.endpoint_addr(), iroh_blobs::ALPN)
        .await
        .expect("a node with a lease gets in");
    let remote = receiver.store.remote();
    assert!(remote
        .execute_get(conn.clone(), range_get(&b.hash))
        .complete()
        .await
        .is_err());
    remote
        .execute_get(conn.clone(), range_get(&a.hash))
        .complete()
        .await
        .expect("the leased root");

    // Without any lease, not even the connection.
    let stranger = node(&lookup, StoreConfig::InMemory).await;
    let refused = async {
        let conn = stranger
            .endpoint()
            .connect(sender.endpoint_addr(), iroh_blobs::ALPN)
            .await?;
        stranger
            .store
            .remote()
            .execute_get(conn, range_get(&a.hash))
            .complete()
            .await?;
        anyhow::Ok(())
    };
    assert!(refused.await.is_err());
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
    stranger.shutdown().await.unwrap();
}

// --- the transport ---

/// Accepts streams on its ALPN and never reads them, so that a sender can only write as
/// much as flow control lets it.
#[derive(Debug, Clone, Default)]
struct Sink(Arc<Mutex<Vec<iroh::endpoint::RecvStream>>>);

const SINK_ALPN: &[u8] = b"lightning/test-sink";

impl ProtocolHandler for Sink {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        while let Ok((_send, recv)) = conn.accept_bi().await {
            self.0.lock().unwrap().push(recv);
        }
        Ok(())
    }
}

async fn sink_endpoint(lookup: &MemoryLookup, tuning: TransportTuning) -> Router {
    // On loopback, so that the path does not depend on the machine (see `bind_loopback`).
    let endpoint = bind_loopback_tuned(SecretKey::generate(), lookup.clone(), &tuning)
        .await
        .unwrap();
    let router = Router::builder(endpoint)
        .accept(SINK_ALPN, Sink::default())
        .spawn();
    lookup.add_endpoint_info(router.endpoint().addr());
    router
}

/// How much one stream can carry to a peer that does not read: the window that, over the
/// round trip, caps a stream's speed.
async fn unread_capacity(tuning: TransportTuning) -> u64 {
    let lookup = MemoryLookup::new();
    let receiver = sink_endpoint(&lookup, tuning).await;
    let sender = sink_endpoint(&lookup, tuning).await;
    let conn = sender
        .endpoint()
        .connect(receiver.endpoint().addr(), SINK_ALPN)
        .await
        .unwrap();
    let (mut send, _recv) = conn.open_bi().await.unwrap();
    let block = vec![0x42u8; 64 * KIB];
    let mut written = 0u64;
    while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_millis(500), send.write(&block)).await
    {
        written += n as u64;
        assert!(written < 1 << 30, "flow control never stopped the sender");
    }
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
    written
}

#[tokio::test(flavor = "multi_thread")]
async fn the_long_range_windows_let_a_stream_carry_more_before_it_waits() {
    let standard = unread_capacity(TransportTuning::standard()).await;
    let long = unread_capacity(TransportTuning::long_range()).await;
    // noq's default: 1.25 MB per stream, so 5 MB/s at 250 ms whatever the bandwidth.
    assert!(standard <= 2 * MIB as u64, "{standard}");
    // 16 MiB: about 64 MB/s at 250 ms.
    assert!(long >= 15 * MIB as u64, "{long}");
}

#[tokio::test(flavor = "multi_thread")]
async fn bbr3_runs_the_connections_when_chosen() {
    let lookup = MemoryLookup::new();
    let bbr = TransportTuning::long_range().with_congestion(CongestionControl::Bbr3);
    let sender = node_tuned(&lookup, StoreConfig::InMemory, bbr).await;
    let receiver = node_tuned(&lookup, StoreConfig::InMemory, bbr).await;

    let conn = receiver
        .endpoint()
        .connect(sender.endpoint_addr(), CONTROL_ALPN)
        .await
        .unwrap();
    let controller = conn
        .congestion_state(PathId::ZERO)
        .expect("the first path has a controller");
    assert!(controller
        .into_any()
        .downcast::<noq_proto::congestion::Bbr3>()
        .is_ok());
    conn.close(0u32.into(), b"done");

    // And a download runs on it.
    let src = tempdir().unwrap();
    let data = payload(9, 3 * MIB);
    std::fs::write(src.path().join("f.bin"), &data).unwrap();
    let seeded = sender
        .seed_paths(&[src.path().join("f.bin")])
        .await
        .unwrap();
    allow(&sender, &receiver, &seeded.hash);
    let dest = tempdir().unwrap();
    let got = receiver
        .download_share(Uuid::new_v4(), &seeded.blob_ticket, None, None, dest.path())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&got.exported_paths[0]).unwrap(), data);

    // The default is still Cubic.
    let plain = node(&lookup, StoreConfig::InMemory).await;
    let conn = plain
        .endpoint()
        .connect(sender.endpoint_addr(), CONTROL_ALPN)
        .await
        .unwrap();
    assert!(conn
        .congestion_state(PathId::ZERO)
        .unwrap()
        .into_any()
        .downcast::<noq_proto::congestion::Cubic>()
        .is_ok());
    sender.shutdown().await.unwrap();
    receiver.shutdown().await.unwrap();
    plain.shutdown().await.unwrap();
}

// --- benchmark ---

/// Throughput of one download with each transport setting, single stream against parallel.
/// Ignored: it measures, it does not check. On loopback the windows hardly matter; give the
/// path a round trip and loss first (Linux, as root):
///
/// ```text
/// tc qdisc add dev lo root netem delay 125ms loss 0.5%   # 250 ms RTT
/// LIGHTNING_BENCH_MIB=256 cargo test -p lightning-net --release speed_benchmark -- --ignored --nocapture
/// tc qdisc del dev lo root
/// ```
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a benchmark; run by hand, see its doc comment"]
async fn speed_benchmark() {
    let mib: usize = std::env::var("LIGHTNING_BENCH_MIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64);
    let data = payload(10, mib * MIB);
    let src = tempdir().unwrap();
    std::fs::write(src.path().join("bench.bin"), &data).unwrap();
    for (label, tuning) in [
        ("standard windows, cubic", TransportTuning::standard()),
        ("long-range windows, cubic", TransportTuning::long_range()),
        (
            "long-range windows, bbr3",
            TransportTuning::long_range().with_congestion(CongestionControl::Bbr3),
        ),
    ] {
        for (mode, parallel) in [
            ("1 stream", ParallelFetch::OFF),
            ("4 streams", ParallelFetch::default()),
        ] {
            let lookup = MemoryLookup::new();
            let sender = node_tuned(&lookup, StoreConfig::InMemory, tuning).await;
            let receiver = node_tuned(&lookup, StoreConfig::InMemory, tuning).await;
            let seeded = sender
                .seed_paths(&[src.path().join("bench.bin")])
                .await
                .unwrap();
            allow(&sender, &receiver, &seeded.hash);
            let dest = tempdir().unwrap();
            let options = DownloadOptions {
                parallel: ParallelFetch {
                    min_blob_bytes: 1,
                    ..parallel
                },
                ..DownloadOptions::default()
            };
            let source = ShareSource::from_blob_ticket(&seeded.blob_ticket).unwrap();
            let started = Instant::now();
            receiver
                .fetch_share(Uuid::new_v4(), &source, None, &options)
                .await
                .unwrap();
            let secs = started.elapsed().as_secs_f64();
            println!(
                "{label:28} {mode:9} {mib} MiB in {secs:6.2} s = {:7.1} MB/s",
                (mib * MIB) as f64 / secs / 1e6
            );
            drop(dest);
            sender.shutdown().await.unwrap();
            receiver.shutdown().await.unwrap();
        }
    }
}
