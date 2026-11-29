use crate::authorizer::spawn_provider_gate;
use crate::control::{
    ping_peer, send_control_request, send_control_request_on_lan, ControlDelegate, ControlTimeouts,
    LightningControlProtocol, PingReply,
};
use crate::lan::LanDiscovery;
use iroh::{
    address_lookup::MemoryLookup,
    endpoint::{presets, Connection, TransportAddrUsage},
    protocol::Router,
    Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey, TransportAddr,
};
use iroh_blobs::{
    api::Store,
    format::collection::Collection,
    store::{
        fs::{options::Options as FsStoreOptions, FsStore},
        mem::{MemStore, Options as MemStoreOptions},
        GcConfig,
    },
    Hash,
};
use lightning_proto::{ChannelKind, ControlMessage, CONTROL_ALPN};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

// The node was one file once: these keep `lightning_net::node::X` resolving.
pub use crate::authorizer::DataAccessAuthorizer;
pub use crate::download::DownloadedContent;
pub use crate::error::NetError;
use crate::error::NetStage;
pub use crate::seed::SeededContent;

/// How often the blob store looks for content that no share and no running download holds
/// any more, and deletes it. This is the only way anything leaves the store: content is
/// kept by tags (one per share, see `seed.rs`), and dropping a tag frees it at the next round.
pub const BLOB_GC_INTERVAL: Duration = Duration::from_secs(60);

/// How long [`P2pNode::shutdown`] waits for the endpoint and its handlers to close.
pub const SHUTDOWN_BOUND: Duration = Duration::from_secs(5);

/// After a shutdown was cut short, how long closing the blob store may take on its own.
const STORE_CLOSE_BOUND: Duration = Duration::from_secs(2);

/// How long making a ticket waits for the endpoint to find its relay. A ticket made before
/// that carries only local addresses, and a receiver elsewhere has to find the node the slow
/// way. Bounded, because without internet the relay never comes.
const ONLINE_WAIT: Duration = Duration::from_secs(4);

/// After waiting for the relay in vain, how long tickets are made without waiting again:
/// on a network without internet every share would otherwise cost the full wait.
const ONLINE_RETRY_AFTER: Duration = Duration::from_secs(60);

pub enum StoreConfig {
    Persistent(PathBuf),
    InMemory,
    /// [`Persistent`](Self::Persistent) with a chosen garbage-collection interval, for tests
    /// that watch content being reclaimed and cannot wait [`BLOB_GC_INTERVAL`] for it.
    PersistentWithGc {
        dir: PathBuf,
        gc_interval: Duration,
    },
}

pub enum DiscoveryConfig {
    /// Production: N0 preset (DNS + pkarr + Relay), with optional custom Relay URL, plus the
    /// node's own address hints (remembered addresses, and with `lan_discovery` what mDNS
    /// hears on the local network; see `lan.rs`).
    Production {
        custom_relay_url: Option<String>,
        lan_discovery: bool,
    },
    /// Offline / unit test loopback with explicit MemoryLookup, which is also where the
    /// node's address hints go.
    LocalLoopback(MemoryLookup),
}

pub struct P2pNode {
    pub(crate) router: Router,
    pub(crate) store: Store,
    authorizer: Arc<DataAccessAuthorizer>,
    _fs_store_keepalive: Option<FsStore>,
    _auth_task: tokio::task::JoinHandle<()>,
    /// Held while this node has the persistent store open; see [`lock_store`].
    store_lock: Mutex<Option<std::fs::File>>,
    store_reset: Option<PathBuf>,
    dialable: Dialable,
    /// Addresses of peers learnt other than through n0's lookup: remembered from earlier
    /// connections, or heard on the local network. iroh asks it next to its other lookups.
    hints: MemoryLookup,
    lan: Option<LanDiscovery>,
}

/// The endpoint of a [`DiscoveryConfig::LocalLoopback`] node: no relay, addresses only from
/// `lookup`, and bound to 127.0.0.1 alone. Bound to every interface, two nodes on one
/// machine may pick a path through whatever the machine has (a VPN's 100.64.0.0/10
/// address, say), and what depends on the path (the clipboard, which needs the LAN) would
/// depend on the machine the tests run on.
///
/// Tests that build an endpoint of their own to talk to such a node must use this too. An
/// endpoint bound to every interface advertises the machine's interface addresses, and a
/// socket bound to 127.0.0.1 can reach those on Linux (they are delivered over `lo`) but
/// not on macOS, where sending to them from a loopback-bound socket fails
/// (`EADDRNOTAVAIL`): the connection comes up and then its packets stop going anywhere.
pub(crate) async fn bind_loopback(
    secret_key: SecretKey,
    lookup: MemoryLookup,
) -> Result<Endpoint, NetError> {
    Endpoint::builder(presets::Minimal)
        .secret_key(secret_key)
        .relay_mode(RelayMode::Disabled)
        .address_lookup(lookup)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .map_err(|e| NetError::Iroh(e.to_string()))?
        .bind()
        .await
        .map_err(|e| NetError::Iroh(e.to_string()))
}

/// Direct addresses [`P2pNode::known_address`] reports at most for one peer.
pub const MAX_REMEMBERED_ADDRS: usize = 8;

/// Where a peer was reached: what [`P2pNode::known_address`] reports and
/// [`P2pNode::remember_address`] takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerAddr {
    pub relay_url: Option<String>,
    pub direct: Vec<std::net::SocketAddr>,
}

/// Whether the endpoint has been seen with a relay, which is when its address is worth
/// putting into a ticket.
struct Dialable {
    /// Loopback nodes (tests, offline mode) have no relay to wait for.
    uses_relay: bool,
    reached: AtomicBool,
    gave_up_at: Mutex<Option<Instant>>,
}

impl P2pNode {
    pub async fn start(
        secret_key: SecretKey,
        store_cfg: StoreConfig,
        discovery: DiscoveryConfig,
        delegate: Arc<dyn ControlDelegate>,
        authorizer: Arc<DataAccessAuthorizer>,
    ) -> Result<Self, NetError> {
        // The store first: a second instance on the same data directory stops here, before
        // it has put a second endpoint with this node's identity on the network.
        let opened = match store_cfg {
            StoreConfig::Persistent(dir) => open_persistent_store(&dir, BLOB_GC_INTERVAL).await?,
            StoreConfig::PersistentWithGc { dir, gc_interval } => {
                open_persistent_store(&dir, gc_interval).await?
            }
            StoreConfig::InMemory => OpenedStore {
                store: MemStore::new_with_opts(MemStoreOptions {
                    gc_config: Some(gc_config(BLOB_GC_INTERVAL)),
                })
                .into(),
                fs: None,
                lock: None,
                reset_to: None,
            },
        };

        let uses_relay = matches!(discovery, DiscoveryConfig::Production { .. });
        let (hints, lan_discovery) = match &discovery {
            DiscoveryConfig::Production { lan_discovery, .. } => {
                (MemoryLookup::new(), *lan_discovery)
            }
            DiscoveryConfig::LocalLoopback(lookup) => (lookup.clone(), false),
        };
        // What the local network announces is kept apart from the remembered addresses: it
        // replaces itself with every announcement and is bounded (`lan.rs`).
        let lan_hints = lan_discovery.then(|| MemoryLookup::with_provenance("lightning-lan"));
        let endpoint = match discovery {
            DiscoveryConfig::Production {
                custom_relay_url, ..
            } => {
                let mut builder = Endpoint::builder(presets::N0)
                    .secret_key(secret_key)
                    .address_lookup(hints.clone());
                if let Some(lan_hints) = &lan_hints {
                    builder = builder.address_lookup(lan_hints.clone());
                }
                if let Some(url_str) = custom_relay_url {
                    let relay_url: RelayUrl = url_str
                        .parse()
                        .map_err(|e| NetError::Iroh(format!("invalid relay url: {e}")))?;
                    builder = builder.relay_mode(RelayMode::Custom(relay_url.into()));
                }
                builder
                    .bind()
                    .await
                    .map_err(|e| NetError::Iroh(e.to_string()))?
            }
            DiscoveryConfig::LocalLoopback(lookup) => bind_loopback(secret_key, lookup).await?,
        };

        let lan = lan_hints.and_then(|lan_hints| LanDiscovery::start(&endpoint, lan_hints));
        let (blobs_proto, auth_task) = spawn_provider_gate(&authorizer, &opened.store);
        let ctrl_proto = LightningControlProtocol::new(delegate);

        let router = Router::builder(endpoint)
            .accept(iroh_blobs::ALPN, blobs_proto)
            .accept(CONTROL_ALPN, ctrl_proto)
            .spawn();

        // The short form identifies the node in a log without being enough to dial it: a
        // full node id next to a share's hash is a working ticket for whoever reads the log.
        info!(
            node = %router.endpoint().id().fmt_short(),
            "Lightning P2P node started with data-layer auth"
        );

        Ok(Self {
            router,
            store: opened.store,
            authorizer,
            _fs_store_keepalive: opened.fs,
            _auth_task: auth_task,
            store_lock: Mutex::new(opened.lock),
            store_reset: opened.reset_to,
            dialable: Dialable {
                uses_relay,
                reached: AtomicBool::new(false),
                gave_up_at: Mutex::new(None),
            },
            hints,
            lan,
        })
    }

    pub fn authorizer(&self) -> Arc<DataAccessAuthorizer> {
        self.authorizer.clone()
    }

    pub fn node_id(&self) -> String {
        self.router.endpoint().id().to_string()
    }

    pub fn endpoint(&self) -> &Endpoint {
        self.router.endpoint()
    }

    pub fn endpoint_addr(&self) -> EndpointAddr {
        self.router.endpoint().addr()
    }

    /// Where `node_id` can be reached, as far as this node knows from talking to it lately:
    /// its relay and its direct addresses. `None` when it has not been in touch for a while.
    /// Worth keeping (see [`remember_address`](Self::remember_address)) for peers that are
    /// dialled by id, so they are found again without asking n0's lookup.
    pub async fn known_address(&self, node_id: &str) -> Option<PeerAddr> {
        let id: iroh::EndpointId = node_id.parse().ok()?;
        let info = self.router.endpoint().remote_info(id).await?;
        let mut known = PeerAddr::default();
        // The ones in use first: iroh also lists addresses it was only told about (by the
        // local network, where anyone can announce anything), and only a few are kept.
        let mut addrs: Vec<_> = info.into_addrs().collect();
        addrs.sort_by_key(|addr| !matches!(addr.usage(), TransportAddrUsage::Active));
        for addr in addrs {
            match addr.into_addr() {
                TransportAddr::Ip(socket) if known.direct.len() < MAX_REMEMBERED_ADDRS => {
                    known.direct.push(socket)
                }
                TransportAddr::Relay(url) => known.relay_url = Some(url.to_string()),
                _ => {}
            }
        }
        (known.relay_url.is_some() || !known.direct.is_empty()).then_some(known)
    }

    /// Tell this node where a peer may be found (an address saved from an earlier run). A
    /// hint, used next to the other ways of finding the peer; the connection itself is
    /// always authenticated by the peer's node id. `false` when `node_id` is no node id.
    pub fn remember_address(&self, node_id: &str, addr: &PeerAddr) -> bool {
        let Ok(id) = node_id.parse::<iroh::EndpointId>() else {
            return false;
        };
        let mut hint = EndpointAddr::new(id);
        if let Some(relay) = addr
            .relay_url
            .as_deref()
            .and_then(|url| url.parse::<RelayUrl>().ok())
        {
            hint = hint.with_relay_url(relay);
        }
        for socket in addr.direct.iter().take(MAX_REMEMBERED_ADDRS) {
            hint = hint.with_ip_addr(*socket);
        }
        self.hints.add_endpoint_info(hint);
        true
    }

    /// Where the blob store that was found here at startup has been moved to, when it could
    /// not be opened and this node started with an empty one instead. Everything that was
    /// seeded is gone from the store: the caller re-seeds what it can and tells the user.
    pub fn store_reset(&self) -> Option<&Path> {
        self.store_reset.as_deref()
    }

    /// This node's address for a ticket, taken once the endpoint is reachable from outside
    /// the local network where that can be had within [`ONLINE_WAIT`].
    pub(crate) async fn ticket_addr(&self) -> EndpointAddr {
        self.wait_until_dialable().await;
        self.router.endpoint().addr()
    }

    async fn wait_until_dialable(&self) {
        let state = &self.dialable;
        if !state.uses_relay || state.reached.load(Ordering::Relaxed) {
            return;
        }
        let gave_up_recently = state
            .gave_up_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|at| at.elapsed() < ONLINE_RETRY_AFTER);
        if gave_up_recently {
            return;
        }
        let online = tokio::time::timeout(ONLINE_WAIT, self.router.endpoint().online()).await;
        if online.is_ok() {
            state.reached.store(true, Ordering::Relaxed);
        } else {
            debug!("no relay yet; the ticket carries the addresses known so far");
            *state
                .gave_up_at
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        }
    }

    /// Verify whether a previously seeded collection hash is still intact in the local blob store.
    pub async fn has_collection(&self, hash_str: &str) -> bool {
        let Ok(hash) = hash_str.parse::<Hash>() else {
            return false;
        };
        Collection::load(hash, &self.store).await.is_ok()
    }

    pub async fn send_control(
        &self,
        target: EndpointAddr,
        msg: &ControlMessage,
    ) -> Result<ControlMessage, NetError> {
        // Whatever broke, the other side did not give an answer that could be used.
        send_control_request(self.router.endpoint(), target, msg)
            .await
            .map_err(|err| NetError::Other(err.into()))
    }

    /// Send a control message to a peer known only by its NodeID (resolved via address lookup).
    pub async fn send_control_to_node(
        &self,
        node_id: &str,
        msg: &ControlMessage,
    ) -> Result<ControlMessage, NetError> {
        self.send_control(addr_for_node(node_id)?, msg).await
    }

    /// [`send_control_to_node`](Self::send_control_to_node), but only if the connection to
    /// the peer runs over a direct path on the local network ([`connection_on_lan`]);
    /// otherwise nothing is sent and the error is [`crate::ControlError::NotOnLan`]. For the
    /// clipboard, which syncs only on the same local network.
    pub async fn send_control_to_node_on_lan(
        &self,
        node_id: &str,
        msg: &ControlMessage,
    ) -> Result<ControlMessage, NetError> {
        send_control_request_on_lan(
            self.router.endpoint(),
            addr_for_node(node_id)?,
            msg,
            ControlTimeouts::default(),
            connection_on_lan,
        )
        .await
        .map_err(|err| NetError::Other(err.into()))
    }

    /// Check that a peer is reachable and how: LAN, direct over the internet, or via relay.
    pub async fn ping_node(
        &self,
        node_id: &str,
        timeout: std::time::Duration,
    ) -> Result<(ChannelKind, Option<u32>), NetError> {
        let reply = self.ping_node_reply(node_id, timeout).await?;
        Ok((reply.channel, reply.rtt_ms))
    }

    /// [`ping_node`](Self::ping_node) with all the answer says, including whether the peer
    /// has this node as one of its own devices. `timeout` covers the whole ping, the wait
    /// for a direct path ([`crate::PING_SETTLE`]) included.
    pub async fn ping_node_reply(
        &self,
        node_id: &str,
        timeout: std::time::Duration,
    ) -> Result<PingReply, NetError> {
        let target = addr_for_node(node_id)?;
        tokio::time::timeout(timeout, ping_peer(self.router.endpoint(), target))
            .await
            .map_err(|_| NetError::Timeout(NetStage::Connect))?
            .map_err(|err| NetError::Other(err.into()))
    }

    /// Gracefully close the iroh endpoint and all protocol handlers. The iroh-blobs handler
    /// also shuts down the blob store, so the next start sees a clean shutdown.
    /// Idempotent: calling it again after shutdown is a no-op.
    ///
    /// Bounded by [`SHUTDOWN_BOUND`]: iroh can wait for a connection to close forever (seen
    /// with two dials to one peer at once just after start, iroh 1.5), and quitting the app
    /// must not hang on that. Cut short, the store is still closed and released.
    pub async fn shutdown(&self) -> Result<(), NetError> {
        self.shutdown_within(SHUTDOWN_BOUND).await
    }

    pub(crate) async fn shutdown_within(&self, bound: Duration) -> Result<(), NetError> {
        if self.router.is_shutdown() {
            return Ok(());
        }
        let res = match tokio::time::timeout(bound, self.router.shutdown()).await {
            Ok(res) => res.map_err(|e| NetError::Iroh(e.to_string())),
            Err(_) => {
                // Dropping the wait aborted the router's task wherever it was stuck. What it
                // may not have reached is done here: the store is closed, so that the next
                // node on this directory opens a consistent one. The endpoint's sockets go
                // when this node is dropped.
                warn!(
                    bound_secs = bound.as_secs_f32(),
                    "the P2P endpoint did not close in time; shutting down without waiting"
                );
                if tokio::time::timeout(STORE_CLOSE_BOUND, self.store.shutdown())
                    .await
                    .is_err()
                {
                    warn!("the blob store did not close in time either");
                }
                Err(NetError::Iroh(format!(
                    "shutdown cut short after {} s",
                    bound.as_secs()
                )))
            }
        };
        self._auth_task.abort();
        if let Some(lan) = &self.lan {
            lan.stop();
        }
        // Only now: the store is closed, so the next node may have the directory.
        self.store_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        res
    }
}

struct OpenedStore {
    store: Store,
    fs: Option<FsStore>,
    lock: Option<std::fs::File>,
    reset_to: Option<PathBuf>,
}

fn gc_config(interval: Duration) -> GcConfig {
    GcConfig {
        interval,
        add_protected: None,
    }
}

/// Why the store at a path did not open.
struct StoreOpenError {
    message: String,
    /// Another process has it open, which says nothing about its health.
    in_use: bool,
}

async fn load_fs_store(dir: &Path, gc_interval: Duration) -> Result<FsStore, StoreOpenError> {
    let mut options = FsStoreOptions::new(dir);
    options.gc = Some(gc_config(gc_interval));
    FsStore::load_with_opts(dir.join("blobs.db"), options)
        .await
        .map_err(|err| {
            // The database's own lock is the last line of defence against moving a store
            // aside under a process that is using it: an instance from before this node took
            // its own lock file (0.1.0) holds only that one. The error arrives as text.
            let detail = format!("{err:#} {err:?}").to_lowercase();
            StoreOpenError {
                message: err.to_string(),
                in_use: detail.contains("already open"),
            }
        })
}

/// Open the persistent blob store in `dir`, creating it when there is none.
///
/// The store is a cache: every share can be seeded again from its source files, and nothing
/// else lives in it. So a store that cannot be opened (a damaged database, one written by an
/// incompatible version) must not keep the app from starting. It is moved aside and an
/// empty one takes its place. The one case where that would be a disaster is a store that
/// is merely busy, held by another running instance: that is an error, and nothing is moved.
async fn open_persistent_store(dir: &Path, gc_interval: Duration) -> Result<OpenedStore, NetError> {
    // Without a trailing separator, so the names derived from it are siblings.
    let dir: PathBuf = dir.components().collect();
    let lock = lock_store(&dir)?;
    let opened = |fs: FsStore, reset_to| OpenedStore {
        store: fs.clone().into(),
        fs: Some(fs),
        lock: Some(lock),
        reset_to,
    };

    let first = match std::fs::create_dir_all(&dir) {
        Ok(()) => load_fs_store(&dir, gc_interval).await,
        // Something that is not a directory sits where the store belongs.
        Err(err) => Err(StoreOpenError {
            message: err.to_string(),
            in_use: false,
        }),
    };
    let damage = match first {
        Ok(fs) => return Ok(opened(fs, None)),
        Err(err) if err.in_use => return Err(NetError::StoreInUse),
        Err(err) => err.message,
    };

    let backup = move_aside(&dir).map_err(|err| {
        NetError::Iroh(format!(
            "the blob store cannot be opened ({damage}) and could not be moved aside: {err}"
        ))
    })?;
    warn!(
        error = %damage,
        "the blob store could not be opened; it was moved aside and an empty one is used"
    );
    std::fs::create_dir_all(&dir)?;
    let fs = load_fs_store(&dir, gc_interval)
        .await
        .map_err(|err| NetError::Iroh(format!("failed to create a blob store: {}", err.message)))?;
    Ok(opened(fs, Some(backup)))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Take this node's claim on the store directory: an OS lock on `<dir>.lock`, released when
/// the node shuts down or the process dies.
///
/// The store's database has a lock of its own, but its failure looks like any other failure
/// to open, and "cannot be opened" is answered by moving the store aside. This lock is
/// checked first and can only mean one thing. It lives next to the directory, not in it, so
/// that it does not move with the directory (and does not keep Windows from renaming it).
fn lock_store(dir: &Path) -> Result<std::fs::File, NetError> {
    let path = sibling(dir, ".lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(NetError::StoreInUse),
        // A file system without locks (some network shares). The database lock still
        // stands between two instances; it is just less clearly reported.
        Err(std::fs::TryLockError::Error(err)) => {
            debug!(%err, "the blob store's lock file cannot be locked on this file system");
        }
    }
    Ok(file)
}

const STORE_BACKUP_SUFFIX: &str = ".bad-";

/// Rename a store that cannot be used to `<dir>.bad-<time>`, and return that path.
///
/// Only the newest such copy is kept: a store can be many gigabytes, and one that fails to
/// open on every start must not fill the disk with copies of itself.
fn move_aside(dir: &Path) -> std::io::Result<PathBuf> {
    if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name().and_then(|n| n.to_str())) {
        let prefix = format!("{name}{STORE_BACKUP_SUFFIX}");
        for entry in std::fs::read_dir(parent)?.flatten() {
            if !entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&prefix))
            {
                continue;
            }
            let old = entry.path();
            let removed = match std::fs::symlink_metadata(&old) {
                Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&old),
                Ok(_) => std::fs::remove_file(&old),
                Err(err) => Err(err),
            };
            if let Err(err) = removed {
                warn!(%err, "could not remove an older copy of a damaged blob store");
            }
        }
    }
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let mut backup = sibling(dir, &format!("{STORE_BACKUP_SUFFIX}{stamp}"));
    let mut n = 1;
    while std::fs::symlink_metadata(&backup).is_ok() {
        n += 1;
        backup = sibling(dir, &format!("{STORE_BACKUP_SUFFIX}{stamp}-{n}"));
    }
    std::fs::rename(dir, &backup)?;
    Ok(backup)
}

pub(crate) fn addr_for_node(node_id: &str) -> Result<EndpointAddr, NetError> {
    let id: iroh::EndpointId = node_id
        .parse()
        .map_err(|e| NetError::InvalidTicket(format!("invalid node id: {e}")))?;
    Ok(EndpointAddr::from(id))
}

/// Inspect active `iroh` QUIC paths to classify LAN Direct vs Public P2P Direct vs Relay.
pub fn classify_connection(conn: &Connection) -> (ChannelKind, Option<u32>) {
    let paths = conn.paths();
    let selected = paths
        .iter()
        .find(|p| p.is_selected())
        .or_else(|| paths.iter().next());

    let Some(path) = selected else {
        return (ChannelKind::Unknown, None);
    };

    let rtt_ms = Some(path.rtt().as_millis().min(u32::MAX as u128) as u32);

    if path.is_relay() {
        return (ChannelKind::Relay, rtt_ms);
    }

    if let TransportAddr::Ip(sock_addr) = path.remote_addr() {
        if is_local_ip(sock_addr.ip()) || on_own_subnet(sock_addr.ip()) {
            return (ChannelKind::LanDirect, rtt_ms);
        }
        return (ChannelKind::P2pDirect, rtt_ms);
    }

    (ChannelKind::Unknown, rtt_ms)
}

/// Whether `conn` runs, right now, over a direct path to an address on the local network:
/// the only way the clipboard may travel ("剪贴板只在同一局域网内生效").
///
/// Stricter than [`ChannelKind::LanDirect`]: only the selected path counts (never the first
/// one listed when none is selected), and the shared address space 100.64.0.0/10 does not
/// count, since that is a VPN overlay (Tailscale, ZeroTier) or a carrier's network, not the
/// room the user is in.
pub fn connection_on_lan(conn: &Connection) -> bool {
    let paths = conn.paths();
    let Some(path) = paths.iter().find(|p| p.is_selected()) else {
        return false;
    };
    match path.remote_addr() {
        TransportAddr::Ip(addr) if !path.is_relay() => is_lan_address(addr.ip(), on_own_subnet),
        _ => false,
    }
}

/// Whether a direct path to `ip` stays on the local network: loopback, private and
/// link-local IPv4, IPv6 unique-local and link-local, or an address in the subnet of one of
/// this machine's interfaces (`on_subnet`, injectable for tests). Never the shared
/// 100.64.0.0/10 space, whatever an interface claims.
pub(crate) fn is_lan_address(ip: IpAddr, on_subnet: impl Fn(IpAddr) -> bool) -> bool {
    // An IPv4 peer seen on a dual-stack socket.
    let ip = ip.to_canonical();
    if let IpAddr::V4(v4) = ip {
        let [a, b, ..] = v4.octets();
        if a == 100 && (b & 0xc0) == 64 {
            return false;
        }
    }
    is_local_ip(ip) || on_subnet(ip)
}

fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                // 100.64.0.0/10 (RFC 6598 shared/CGNAT space): Tailscale / ZeroTier overlays
                // and carrier-internal networks, never the public internet. Tailscale's IPv6
                // (fd7a::/48) already counts as local via the ULA check below.
                || (a == 100 && (b & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Whether `ip` is in the subnet of one of this machine's interfaces: the same LAN, also for
/// global IPv6 addresses (a home network hands every device one), which [`is_local_ip`]
/// cannot tell from the internet.
fn on_own_subnet(ip: IpAddr) -> bool {
    /// Interfaces change rarely, and paths are classified several times a second.
    const FRESH_FOR: Duration = Duration::from_secs(30);
    /// Each interface's address and prefix length, and when they were read.
    type Subnets = Option<(Instant, Vec<(IpAddr, u8)>)>;
    static SUBNETS: Mutex<Subnets> = Mutex::new(None);

    let mut cached = SUBNETS.lock().unwrap_or_else(PoisonError::into_inner);
    if cached
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() >= FRESH_FOR)
    {
        let subnets = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|interface| !interface.is_loopback())
            .map(|interface| match interface.addr {
                if_addrs::IfAddr::V4(v4) => (IpAddr::V4(v4.ip), v4.prefixlen),
                if_addrs::IfAddr::V6(v6) => (IpAddr::V6(v6.ip), v6.prefixlen),
            })
            .collect();
        *cached = Some((Instant::now(), subnets));
    }
    let subnets = cached
        .as_ref()
        .map(|(_, s)| s.as_slice())
        .unwrap_or_default();
    subnets
        .iter()
        .any(|(own, prefix)| same_subnet(*own, *prefix, ip))
}

fn same_subnet(own: IpAddr, prefix: u8, other: IpAddr) -> bool {
    match (own, other) {
        // A prefix this short is no LAN, whatever an interface claims.
        (IpAddr::V4(own), IpAddr::V4(other)) if (8..=32).contains(&prefix) => {
            let mask = u32::MAX << (32 - u32::from(prefix));
            u32::from(own) & mask == u32::from(other) & mask
        }
        (IpAddr::V6(own), IpAddr::V6(other)) if (32..=128).contains(&prefix) => {
            let mask = u128::MAX << (128 - u32::from(prefix));
            u128::from(own) & mask == u128::from(other) & mask
        }
        _ => false,
    }
}

/// This device's identity: the key in `path`, or a new one when there is no file yet.
///
/// A file that is there but does not hold a key is an error ([`NetError::KeyDamaged`]),
/// never a reason to make a new key: a new key is a new node id, which silently breaks
/// every pairing and every link this device has handed out. A caller that wants to carry on
/// with a new identity says so with [`load_or_reset_secret_key`].
pub fn load_or_create_secret_key(path: &Path) -> Result<SecretKey, NetError> {
    loop {
        match std::fs::read(path) {
            Ok(bytes) => {
                let key: [u8; 32] =
                    bytes
                        .as_slice()
                        .try_into()
                        .map_err(|_| NetError::KeyDamaged {
                            found: bytes.len() as u64,
                        })?;
                // A key written by 0.1.0 has whatever the umask gave it.
                if let Err(err) = restrict_to_owner(path) {
                    warn!(%err, "could not restrict the node key file to its owner");
                }
                return Ok(SecretKey::from_bytes(&key));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            // Unreadable is not the same as absent: retrying later may well work, a new
            // identity cannot be taken back.
            Err(err) => return Err(err.into()),
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let key = SecretKey::generate();
        if place_new_key(path, &key.to_bytes())? {
            return Ok(key);
        }
        // Another process created the file in the meantime: its key is the identity.
    }
}

/// Like [`load_or_create_secret_key`], but a damaged key file is moved aside
/// (`node.key.bad-<time>`) and replaced by a new identity. Returns where the damaged file
/// went, which is the caller's cue to tell the user that this device has a new identity and
/// has to be paired again.
pub fn load_or_reset_secret_key(path: &Path) -> Result<(SecretKey, Option<PathBuf>), NetError> {
    match load_or_create_secret_key(path) {
        Ok(key) => Ok((key, None)),
        Err(NetError::KeyDamaged { found }) => {
            let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
            let backup = sibling(path, &format!("{STORE_BACKUP_SUFFIX}{stamp}"));
            std::fs::rename(path, &backup)?;
            warn!(
                found,
                "the node key file was damaged; it was moved aside and this device has a new identity"
            );
            Ok((load_or_create_secret_key(path)?, Some(backup)))
        }
        Err(err) => Err(err),
    }
}

/// Put a freshly generated key at `path` unless a key file appeared there meanwhile.
/// Returns whether this key is now the one on disk.
///
/// Written to a temporary file first and then linked into place: a crash leaves no file or
/// the whole key, never part of one (which the next start would have to call damaged), and
/// of two processes starting at once exactly one wins and the other reads the winner's key
/// instead of running under an identity that is not the one on disk.
fn place_new_key(path: &Path, key: &[u8; 32]) -> std::io::Result<bool> {
    use std::io::Write;

    let tmp = sibling(path, &format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // On Windows the file inherits the ACL of the data directory, which is inside the
    // user's profile and not readable by other accounts.
    let written = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(key)?;
        file.sync_all()
    })();
    let placed = written.and_then(|()| match std::fs::hard_link(&tmp, path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        // No hard links here (FAT, some network shares): fall back to a rename, which is
        // still atomic but lets the later of two simultaneous first starts win.
        Err(_) => std::fs::rename(&tmp, path).map(|()| true),
    });
    let _ = std::fs::remove_file(&tmp);
    placed
}

#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode();
    if mode & 0o077 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn local_ip_classification() {
        let local = |s: &str| is_local_ip(s.parse().unwrap());
        for ip in [
            "127.0.0.1",
            "192.168.0.60",
            "10.1.2.3",
            "172.17.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "100.109.120.90", // Tailscale
            "100.127.255.254",
            "::1",
            "fe80::1",
            "fd7a:115c:a1e0::1", // Tailscale IPv6 (ULA)
        ] {
            assert!(local(ip), "{ip} should be local");
        }
        for ip in [
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.1",
            "2001:4860::8888",
        ] {
            assert!(!local(ip), "{ip} should be public");
        }
    }

    #[test]
    fn only_local_network_addresses_carry_the_clipboard() {
        let no_subnet = |_: IpAddr| false;
        let lan = |s: &str| is_lan_address(s.parse().unwrap(), no_subnet);
        for ip in [
            "127.0.0.1",
            "192.168.1.20",
            "10.0.0.5",
            "172.16.4.4",
            "169.254.10.10",
            "::1",
            "fe80::1",
            "fd12:3456::1",
            "::ffff:192.168.1.20", // IPv4 on a dual-stack socket
        ] {
            assert!(lan(ip), "{ip} is on the local network");
        }
        for ip in [
            "8.8.8.8",
            "1.1.1.1",
            "100.64.0.1",     // carrier-grade NAT
            "100.109.120.90", // Tailscale
            "2001:4860::8888",
            "::ffff:8.8.8.8",
        ] {
            assert!(!lan(ip), "{ip} is not the local network");
        }
        // A global address is on the LAN when it is in one of this machine's subnets...
        let home = |ip: IpAddr| ip.to_string().starts_with("2001:db8:1:2:");
        assert!(is_lan_address("2001:db8:1:2::10".parse().unwrap(), home));
        assert!(!is_lan_address("2001:db8:9::10".parse().unwrap(), home));
        // ...but the shared space is never, whatever an interface claims.
        assert!(!is_lan_address("100.64.0.9".parse().unwrap(), |_| true));
    }

    #[test]
    fn a_peer_in_one_of_our_subnets_is_on_the_lan() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        // A home network's global IPv6 prefix: same /64 is the same LAN.
        assert!(same_subnet(
            ip("2001:db8:1:2::10"),
            64,
            ip("2001:db8:1:2::99")
        ));
        assert!(!same_subnet(
            ip("2001:db8:1:2::10"),
            64,
            ip("2001:db8:1:3::99")
        ));
        assert!(same_subnet(ip("203.0.113.10"), 24, ip("203.0.113.77")));
        assert!(!same_subnet(ip("203.0.113.10"), 24, ip("203.0.114.77")));
        // Never across families, and never for a prefix that would take in the world.
        assert!(!same_subnet(
            ip("203.0.113.10"),
            24,
            ip("::ffff:203.0.113.77")
        ));
        assert!(!same_subnet(ip("203.0.113.10"), 0, ip("8.8.8.8")));
        assert!(!same_subnet(ip("2001:db8::1"), 0, ip("2001:4860::8888")));
    }

    #[test]
    fn the_node_key_is_created_once_and_read_back() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested").join("node.key");
        let first = load_or_create_secret_key(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), first.to_bytes());
        let again = load_or_create_secret_key(&path).unwrap();
        assert_eq!(first.public(), again.public());
        // No temporary file is left next to it.
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["node.key"]);
    }

    #[cfg(unix)]
    #[test]
    fn the_node_key_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let dir = tempdir().unwrap();
        let path = dir.path().join("node.key");
        load_or_create_secret_key(&path).unwrap();
        assert_eq!(mode(&path), 0o600);

        // A key file as 0.1.0 wrote it (umask default) is tightened when it is loaded, and
        // stays the same key.
        let old = dir.path().join("old.key");
        let key = SecretKey::generate();
        std::fs::write(&old, key.to_bytes()).unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o664)).unwrap();
        let loaded = load_or_create_secret_key(&old).unwrap();
        assert_eq!(loaded.public(), key.public());
        assert_eq!(mode(&old), 0o600);
    }

    /// 0.1.0 answered a key file of the wrong length by writing a new key over it: a new
    /// node id, every pairing and link broken, and nothing said.
    #[test]
    fn a_damaged_key_file_is_an_error_and_is_left_as_it_is() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("node.key");
        for damaged in [
            &b""[..],
            &[7u8; 31][..],
            &[7u8; 33][..],
            b"not a key at all",
        ] {
            std::fs::write(&path, damaged).unwrap();
            let err = load_or_create_secret_key(&path).unwrap_err();
            assert!(
                matches!(err, NetError::KeyDamaged { found } if found == damaged.len() as u64),
                "{err}"
            );
            assert_eq!(
                std::fs::read(&path).unwrap(),
                damaged,
                "the file was touched"
            );
        }
    }

    #[test]
    fn resetting_a_damaged_key_keeps_the_damaged_file_and_reports_it() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("node.key");

        // A healthy key is simply loaded.
        let (key, backup) = load_or_reset_secret_key(&path).unwrap();
        assert!(backup.is_none());
        let (again, backup) = load_or_reset_secret_key(&path).unwrap();
        assert!(backup.is_none());
        assert_eq!(key.public(), again.public());

        std::fs::write(&path, b"truncated").unwrap();
        let (fresh, backup) = load_or_reset_secret_key(&path).unwrap();
        let backup = backup.expect("the reset is reported");
        assert_eq!(std::fs::read(&backup).unwrap(), b"truncated");
        assert!(backup
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("node.key.bad-"));
        assert_ne!(fresh.public(), key.public());
        // The new identity is on disk and stable from here on.
        let (stable, backup) = load_or_reset_secret_key(&path).unwrap();
        assert!(backup.is_none());
        assert_eq!(stable.public(), fresh.public());
    }

    /// Two processes starting for the first time at the same moment must end up with one
    /// identity, the one on disk.
    #[test]
    fn simultaneous_first_starts_agree_on_one_key() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("node.key");
        let keys: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| load_or_create_secret_key(&path).unwrap().public()))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let on_disk = load_or_create_secret_key(&path).unwrap().public();
        for key in keys {
            assert_eq!(key, on_disk);
        }
    }

    #[test]
    fn only_the_newest_copy_of_a_damaged_store_is_kept() {
        let dir = tempdir().unwrap();
        let store = dir.path().join("blobs");
        let backups = || {
            let mut names: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|n| n.starts_with("blobs.bad-"))
                .collect();
            names.sort();
            names
        };

        std::fs::create_dir(&store).unwrap();
        std::fs::write(store.join("blobs.db"), b"first").unwrap();
        let first = move_aside(&store).unwrap();
        assert!(!store.exists());
        assert_eq!(std::fs::read(first.join("blobs.db")).unwrap(), b"first");

        std::fs::create_dir(&store).unwrap();
        std::fs::write(store.join("blobs.db"), b"second").unwrap();
        let second = move_aside(&store).unwrap();
        assert_eq!(std::fs::read(second.join("blobs.db")).unwrap(), b"second");
        assert_eq!(backups().len(), 1, "{:?}", backups());
        // Unrelated neighbours are not touched.
        std::fs::write(dir.path().join("blobs.lock"), b"").unwrap();
        std::fs::create_dir(&store).unwrap();
        move_aside(&store).unwrap();
        assert!(dir.path().join("blobs.lock").exists());
    }
}
