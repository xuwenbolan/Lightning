//! Who may fetch what from this node's blob store, enforced where the data leaves it.
//!
//! The only way to data is a lease: permission for one node to fetch one root hash until a
//! deadline, granted by the application after it has checked a share's policy on the control
//! channel. There is no other way in. Trusted devices get no exception: they authorise like
//! everyone else, so a device that merely knows a hash (it is in every share link) cannot read
//! a password-protected, used-up or revoked share.
//!
//! A lease belongs to a scope, the share it was granted for. Ending the scope takes the leases
//! with it and cuts the transfers that were running on them, which is what makes "revoke"
//! mean something for a download that has already started.

use crate::control::{LogLimiter, REFUSAL_LOG_INTERVAL};
use crate::node::classify_connection;
use crate::serve::{
    asks_for_file_bytes, ConnectionEnd, Meter, RequestStarts, ServeAbort, ServeEvent, ServeInfo,
    ServeObserver, BLOBS_CLOSE_REVOKED, BLOBS_CLOSE_STALLED,
};
use iroh::{
    endpoint::{Connection, ConnectionError},
    protocol::{AcceptError, ProtocolHandler},
};
use iroh_blobs::{
    api::Store,
    provider::events::{
        AbortReason, ConnectMode, EventMask, EventSender, ObserveMode, ProviderMessage,
        RequestMode, RequestUpdate, ThrottleMode,
    },
    Hash,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{error, warn};
use uuid::Uuid;

/// Leases held at once, over all nodes. Each successful authorisation adds one until it
/// lapses, and node ids cost nothing to make, so without a bound an open share would let
/// anyone grow this map at will. When it is full of live leases, the share holding the most
/// gives up its oldest (see [`Leases::grant`]).
const MAX_LEASES: usize = 4096;

/// A download whose provider has sent nothing for this long is cut: the receiver stopped
/// reading, and keep-alives would otherwise hold it, and the sender's Activity row and its
/// active-transfer count with it, for good.
const SEND_STALL: Duration = Duration::from_secs(2 * 60);
/// After everything was sent, how long the receiver has to say whether it got it. It keeps
/// the connection open while it writes the files out, which for a large share takes a while.
const VERDICT_WAIT: Duration = Duration::from_secs(30 * 60);
/// How often the gate looks for downloads that went quiet.
const STALL_CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// How long after its last GET ended a download whose lease ran out still counts as under
/// way. A parallel download's pieces often end together, and the next ones arrive a round
/// trip (and a look into the receiver's store) later.
const PIECE_GAP: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(10)
};

#[derive(Debug, Clone, Copy)]
struct Lease {
    root: Hash,
    scope: Uuid,
    deadline: Instant,
}

/// The leases, by the node that holds them: connecting and fetching both ask "what may this
/// node have", and must not have to look through everyone else's.
#[derive(Debug, Default)]
struct Leases {
    by_node: HashMap<String, Vec<Lease>>,
    count: usize,
}

impl Leases {
    fn retain(&mut self, mut keep: impl FnMut(&str, &Lease) -> bool) {
        self.by_node.retain(|node, leases| {
            leases.retain(|lease| keep(node, lease));
            !leases.is_empty()
        });
        self.count = self.by_node.values().map(Vec::len).sum();
    }

    fn grant(&mut self, node: &str, lease: Lease, now: Instant) {
        if let Some(held) = self.by_node.get_mut(node).and_then(|leases| {
            leases
                .iter_mut()
                .find(|l| l.root == lease.root && l.scope == lease.scope)
        }) {
            held.deadline = lease.deadline;
            return;
        }
        if self.count >= MAX_LEASES {
            self.retain(|_, lease| lease.deadline > now);
        }
        if self.count >= MAX_LEASES {
            self.evict_some(lease.scope);
        }
        self.by_node.entry(node.to_owned()).or_default().push(lease);
        self.count += 1;
    }

    /// Make room in a table full of live leases. Whoever filled it did so through the shares
    /// they hold links to, so the share holding the most leases gives up its oldest ones, and
    /// a flood of node ids against one open link pushes out its own leases instead of locking
    /// every other share out. A sixteenth of that share's leases go at once, so that a flood
    /// does not cost a scan of the table per lease. An evicted lease stops nothing that is
    /// running; its node can authorise again (a counted node is not counted twice).
    fn evict_some(&mut self, asking: Uuid) {
        let mut per_scope: HashMap<Uuid, usize> = HashMap::new();
        for lease in self.by_node.values().flatten() {
            *per_scope.entry(lease.scope).or_default() += 1;
        }
        // Ties go against the share that is asking: it does not get to push out another.
        let Some((largest, held)) = per_scope
            .into_iter()
            .max_by_key(|(scope, held)| (*held, *scope == asking))
        else {
            return;
        };
        let mut deadlines: Vec<Instant> = self
            .by_node
            .values()
            .flatten()
            .filter(|lease| lease.scope == largest)
            .map(|lease| lease.deadline)
            .collect();
        let evict = (held / 16).clamp(1, deadlines.len());
        let (_, cutoff, _) = deadlines.select_nth_unstable(evict - 1);
        let cutoff = *cutoff;
        self.retain(|_, lease| lease.scope != largest || lease.deadline > cutoff);
    }

    fn live<'a>(&'a self, node: &str, now: Instant) -> impl Iterator<Item = &'a Lease> {
        self.by_node
            .get(node)
            .into_iter()
            .flatten()
            .filter(move |lease| lease.deadline > now)
    }

    /// The scopes under which `node` may fetch `root` right now.
    fn scopes(&self, node: &str, root: Hash, now: Instant) -> HashSet<Uuid> {
        self.live(node, now)
            .filter(|lease| lease.root == root)
            .map(|lease| lease.scope)
            .collect()
    }
}

/// A download in progress on one connection, for one root hash.
#[derive(Debug)]
struct Serve {
    info: ServeInfo,
    meter: Meter,
    /// Requests for this root that are still being answered.
    in_flight: usize,
    /// Whether every request that ended so far sent everything it was asked for. Several
    /// run at once in a parallel download, and one that broke off is not made good by
    /// another that finished after it.
    sent_all: bool,
    /// When the provider last reported anything about this download.
    last_activity: Instant,
}

impl Serve {
    fn is_stalled(&self, now: Instant) -> bool {
        let patience = if self.in_flight > 0 {
            SEND_STALL
        } else {
            VERDICT_WAIT
        };
        now.saturating_duration_since(self.last_activity) >= patience
    }
}

/// A connection on the blobs ALPN, from when it is accepted until everything about it is
/// settled. Holding the connection is what lets a revocation close it.
#[derive(Debug)]
struct ProviderConn {
    conn: Connection,
    /// The peer, once the gate has let it in.
    peer: Option<String>,
    /// For each hash requested on this connection, the scopes that allowed it. A request
    /// stays legitimate while one of them is left.
    allowed_by: HashMap<Hash, HashSet<Uuid>>,
    serves: HashMap<Hash, Serve>,
    /// This node closed it, and why.
    cut: Option<ServeAbort>,
    /// Set when the connection is over, with how it ended.
    ended: Option<ConnectionEnd>,
}

impl ProviderConn {
    /// Close the connection because the lease it ran on is gone.
    fn cut(&mut self) {
        self.close_as(ServeAbort::Revoked, BLOBS_CLOSE_REVOKED, b"revoked");
    }

    fn close_as(&mut self, cause: ServeAbort, code: u32, reason: &[u8]) {
        if self.cut.is_none() && self.ended.is_none() {
            self.cut = Some(cause);
            self.conn.close(code.into(), reason);
        }
    }
}

#[derive(Debug, Default)]
struct State {
    leases: Leases,
    conns: HashMap<u64, ProviderConn>,
}

type Notice = (ServeInfo, ServeEvent);

/// Data-transfer-layer authorizer enforced directly on `iroh-blobs` `ProviderMessage` events.
/// Prevents bypassing `lightning/ctrl/1` share policies (password / TTL / max_downloads /
/// revocation) by dialing `iroh_blobs::ALPN` directly with a raw `BlobTicket`.
#[derive(Debug)]
pub struct DataAccessAuthorizer {
    state: Mutex<State>,
    /// Serve events on their way to the observer. Sent with `state` locked, which is what
    /// keeps the events of one download in order.
    notices: mpsc::UnboundedSender<Notice>,
    /// Taken by the provider gate, which delivers the notices.
    notice_rx: Mutex<Option<mpsc::UnboundedReceiver<Notice>>>,
    observer: RwLock<Option<Arc<dyn ServeObserver>>>,
    refusals: LogLimiter,
}

impl DataAccessAuthorizer {
    pub fn new() -> Arc<Self> {
        let (notices, notice_rx) = mpsc::unbounded_channel();
        Arc::new(Self {
            state: Mutex::default(),
            notices,
            notice_rx: Mutex::new(Some(notice_rx)),
            observer: RwLock::new(None),
            refusals: LogLimiter::new(REFUSAL_LOG_INTERVAL),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic with this lock held leaves nothing half done that would be worse than
        // refusing every transfer for the rest of the process.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Let `remote_node_id` fetch `root_hash` on behalf of `scope` until `deadline`. Granting
    /// again for the same node, hash and scope replaces the deadline.
    pub fn grant_lease(
        &self,
        remote_node_id: &str,
        root_hash: Hash,
        scope: Uuid,
        deadline: Instant,
    ) {
        let lease = Lease {
            root: root_hash,
            scope,
            deadline,
        };
        self.state()
            .leases
            .grant(remote_node_id, lease, Instant::now())
    }

    /// [`grant_lease`](Self::grant_lease) for a hash in its string form. `false`, and no
    /// lease, when the string is not a hash.
    pub fn grant_lease_str(
        &self,
        remote_node_id: &str,
        root_hash_str: &str,
        scope: Uuid,
        deadline: Instant,
    ) -> bool {
        root_hash_str
            .parse::<Hash>()
            .map(|hash| self.grant_lease(remote_node_id, hash, scope, deadline))
            .is_ok()
    }

    /// Everything `scope` allowed ends now: its leases are gone, and transfers that were
    /// running on nothing else are cut.
    pub fn revoke_scope(&self, scope: Uuid) {
        let mut state = self.state();
        state.leases.retain(|_, lease| lease.scope != scope);
        for conn in state.conns.values_mut() {
            Self::withdraw(conn, scope);
        }
    }

    /// One node's lease under `scope` ends, and with it that node's transfers that were
    /// running on nothing else.
    pub fn revoke_lease(&self, scope: Uuid, remote_node_id: &str) {
        let mut state = self.state();
        state
            .leases
            .retain(|node, lease| !(lease.scope == scope && node == remote_node_id));
        for conn in state.conns.values_mut() {
            if conn.peer.as_deref() == Some(remote_node_id) {
                Self::withdraw(conn, scope);
            }
        }
    }

    /// Everything `remote_node_id` was allowed ends now, whatever the scope.
    pub fn revoke_node(&self, remote_node_id: &str) {
        let mut state = self.state();
        state.leases.retain(|node, _| node != remote_node_id);
        for conn in state.conns.values_mut() {
            if conn.peer.as_deref() == Some(remote_node_id) {
                conn.cut();
            }
        }
    }

    /// Take `scope` away from what allowed the requests on `conn`, and cut the connection if
    /// that leaves one of them allowed by nothing.
    fn withdraw(conn: &mut ProviderConn, scope: Uuid) {
        let mut orphaned = false;
        for scopes in conn.allowed_by.values_mut() {
            orphaned |= scopes.remove(&scope) && scopes.is_empty();
        }
        if orphaned {
            conn.cut();
        }
    }

    /// Until when `remote_node_id` holds a lease under `scope`, if it holds one now.
    pub fn lease_deadline(&self, scope: Uuid, remote_node_id: &str) -> Option<Instant> {
        let state = self.state();
        let deadline = state
            .leases
            .live(remote_node_id, Instant::now())
            .filter(|lease| lease.scope == scope)
            .map(|lease| lease.deadline)
            .max();
        deadline
    }

    /// Whether a download allowed by `scope` is being served right now.
    pub fn is_serving(&self, scope: Uuid) -> bool {
        self.state().conns.values().any(|conn| {
            conn.ended.is_none()
                && conn
                    .serves
                    .values()
                    .any(|serve| serve.info.scopes.contains(&scope))
        })
    }

    pub fn is_peer_allowed_connect(&self, remote_node_id: &str) -> bool {
        let state = self.state();
        let allowed = state
            .leases
            .live(remote_node_id, Instant::now())
            .next()
            .is_some();
        allowed
    }

    /// Whether this content may still be wanted by a peer: someone holds an unexpired lease
    /// for it (authorised, and may not have started yet), or an open connection was allowed
    /// to fetch it (the transfer may be running, whether or not its lease has run out).
    pub fn is_content_in_use(&self, root_hash_str: &str) -> bool {
        let Ok(hash) = root_hash_str.parse::<Hash>() else {
            return false;
        };
        let now = Instant::now();
        let state = self.state();
        let leased = state
            .leases
            .by_node
            .values()
            .flatten()
            .any(|lease| lease.root == hash && lease.deadline > now);
        leased
            || state
                .conns
                .values()
                .any(|conn| conn.ended.is_none() && conn.allowed_by.contains_key(&hash))
    }

    pub fn is_hash_authorized(&self, remote_node_id: &str, hash: Hash) -> bool {
        !self
            .state()
            .leases
            .scopes(remote_node_id, hash, Instant::now())
            .is_empty()
    }

    /// [`is_hash_authorized`](Self::is_hash_authorized) for a hash in its string form.
    pub fn is_hash_authorized_str(&self, remote_node_id: &str, hash_str: &str) -> bool {
        hash_str
            .parse::<Hash>()
            .is_ok_and(|hash| self.is_hash_authorized(remote_node_id, hash))
    }

    /// Have `observer` told about the downloads this node serves. Events from before it was
    /// set are not kept.
    pub fn set_serve_observer(&self, observer: Arc<dyn ServeObserver>) {
        *self
            .observer
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(observer);
    }

    fn notify(&self, info: &ServeInfo, event: ServeEvent) {
        // Fails only when nothing delivers notices (no gate running): nobody to tell.
        let _ = self.notices.send((info.clone(), event));
    }

    /// A blocked attempt is routine for anyone who has a link and no lease, and free to
    /// repeat, so it is worth a line now and then, without the peer's id.
    fn log_blocked(&self, what: &'static str) {
        if let Some(held_back) = self.refusals.admit() {
            warn!(
                what,
                held_back, "blocked an unauthorized request at the data layer"
            );
        }
    }

    fn connection_opened(&self, id: u64, conn: Connection) {
        self.state().conns.insert(
            id,
            ProviderConn {
                conn,
                peer: None,
                allowed_by: HashMap::new(),
                serves: HashMap::new(),
                cut: None,
                ended: None,
            },
        );
    }

    /// The gate's answer to a connection: only a node that holds a lease gets in.
    fn admit(&self, id: u64, remote_node_id: &str) -> bool {
        let mut state = self.state();
        let allowed = state
            .leases
            .live(remote_node_id, Instant::now())
            .next()
            .is_some();
        // A connection the handler did not announce cannot be closed later, so it is not
        // let in either.
        let Some(conn) = state.conns.get_mut(&id).filter(|_| allowed) else {
            return false;
        };
        conn.peer = Some(remote_node_id.to_owned());
        true
    }

    /// The gate's answer to a GET for `root`. `true` starts (or continues) a served download,
    /// and the caller must report the request's end with [`get_ended`](Self::get_ended).
    fn get_started(&self, id: u64, root: Hash) -> bool {
        let mut state = self.state();
        let State { leases, conns } = &mut *state;
        let Some(conn) = conns.get_mut(&id) else {
            return false;
        };
        let Some(peer) = conn.peer.clone() else {
            return false;
        };
        let scopes = leases.scopes(&peer, root, Instant::now());
        // A lease that runs out stops new downloads, not the one under way: a GET that began
        // under it runs to its end. A parallel download is many GETs on one connection, one
        // after another for as long as it takes, so while one of them still runs (or the
        // last ended a moment ago) the next ones go on under the scopes that let the first
        // in. Revoking those still cuts them all.
        let running = conn
            .serves
            .get(&root)
            .is_some_and(|serve| serve.in_flight > 0 || serve.last_activity.elapsed() < PIECE_GAP);
        if (scopes.is_empty() && !running) || conn.cut.is_some() {
            return false;
        }
        conn.allowed_by.entry(root).or_default().extend(&scopes);
        match conn.serves.get_mut(&root) {
            Some(serve) => {
                serve.in_flight += 1;
                serve.last_activity = Instant::now();
            }
            None => {
                let (channel, rtt_ms) = classify_connection(&conn.conn);
                let mut scopes: Vec<Uuid> = scopes.into_iter().collect();
                scopes.sort();
                let info = ServeInfo {
                    id: Uuid::new_v4(),
                    remote_node_id: peer,
                    root_hash: root.to_string(),
                    scopes,
                    channel,
                    rtt_ms,
                };
                self.notify(&info, ServeEvent::Started);
                conn.serves.insert(
                    root,
                    Serve {
                        info,
                        meter: Meter::default(),
                        in_flight: 1,
                        sent_all: true,
                        last_activity: Instant::now(),
                    },
                );
            }
        }
        true
    }

    /// The gate's answer to a GET_MANY: every hash needs a lease of its own.
    fn get_many_started(&self, id: u64, hashes: &[Hash]) -> bool {
        let mut state = self.state();
        let State { leases, conns } = &mut *state;
        let Some(conn) = conns.get_mut(&id) else {
            return false;
        };
        let Some(peer) = conn.peer.as_deref() else {
            return false;
        };
        let now = Instant::now();
        let allowed: Vec<(Hash, HashSet<Uuid>)> = hashes
            .iter()
            .map(|hash| (*hash, leases.scopes(peer, *hash, now)))
            .collect();
        if conn.cut.is_some() || allowed.iter().any(|(_, scopes)| scopes.is_empty()) {
            return false;
        }
        for (hash, scopes) in allowed {
            conn.allowed_by.entry(hash).or_default().extend(scopes);
        }
        true
    }

    /// What the provider reports about a GET it is answering. A GET that is not `metered`
    /// sends no file content and only keeps the download alive.
    /// `starts` is `None` for a GET that sends no file content (a size check), which only
    /// keeps the download alive.
    fn get_update(
        &self,
        id: u64,
        request: u64,
        root: Hash,
        update: &RequestUpdate,
        starts: Option<&RequestStarts>,
    ) {
        let mut state = self.state();
        let Some(conn) = state.conns.get_mut(&id) else {
            return;
        };
        let Some(serve) = conn.serves.get_mut(&root) else {
            return;
        };
        let conn = &conn.conn;
        serve.last_activity = Instant::now();
        let Some(starts) = starts else {
            if let RequestUpdate::Started(blob) = update {
                serve.meter.probed(blob.index, blob.size);
            }
            return;
        };
        match update {
            RequestUpdate::Started(blob) => {
                let start = starts.at(blob.index);
                serve
                    .meter
                    .blob_started(request, blob.index, blob.size, start)
            }
            RequestUpdate::Progress(progress) => {
                serve.meter.position(request, progress.end_offset);
                // The lists before the files move nothing the meter counts: reporting them
                // would hold the first real figure back by a whole interval.
                let bytes_sent = serve.meter.bytes_sent();
                if bytes_sent > 0 && serve.meter.report_due(Instant::now()) {
                    // A connection starts on the relay and usually goes direct a moment
                    // later: each report says which way it runs now, not which way it began.
                    (serve.info.channel, serve.info.rtt_ms) = classify_connection(conn);
                    self.notify(&serve.info, ServeEvent::Progress { bytes_sent });
                }
            }
            RequestUpdate::Completed(_) | RequestUpdate::Aborted(_) => {}
        }
    }

    fn get_ended(&self, id: u64, request: u64, root: Hash, sent_all: bool, metered: bool) {
        let mut state = self.state();
        if let Some(serve) = state
            .conns
            .get_mut(&id)
            .and_then(|conn| conn.serves.get_mut(&root))
        {
            serve.in_flight = serve.in_flight.saturating_sub(1);
            serve.sent_all &= sent_all;
            serve.last_activity = Instant::now();
            if metered {
                serve.meter.request_ended(request, sent_all);
            }
        }
        self.settle(&mut state, id);
    }

    /// Cut the downloads that went quiet (see [`SEND_STALL`] and [`VERDICT_WAIT`]).
    fn cut_stalled(&self, now: Instant) {
        for conn in self.state().conns.values_mut() {
            if conn.serves.values().any(|serve| serve.is_stalled(now)) {
                conn.close_as(ServeAbort::Stalled, BLOBS_CLOSE_STALLED, b"stalled");
            }
        }
    }

    fn connection_closed(&self, id: u64, reason: Option<&ConnectionError>) {
        let mut state = self.state();
        if let Some(conn) = state.conns.get_mut(&id) {
            conn.ended = Some(ConnectionEnd::of(reason));
        }
        self.settle(&mut state, id);
    }

    /// Once a connection is over, say how each of its downloads ended, as soon as the last
    /// request of that download has reported in. The two can come in either order: the
    /// provider's handlers outlive the connection by a moment.
    fn settle(&self, state: &mut State, id: u64) {
        let Some(conn) = state.conns.get_mut(&id) else {
            return;
        };
        let Some(ended) = conn.ended else {
            return;
        };
        let cut = conn.cut;
        conn.serves.retain(|_, serve| {
            if serve.in_flight > 0 {
                return true;
            }
            let bytes_sent = serve.meter.bytes_sent();
            let event = match (ended, serve.sent_all, cut) {
                (ConnectionEnd::Done, true, None) => ServeEvent::Delivered { bytes_sent },
                (_, _, Some(cause)) => ServeEvent::Aborted { bytes_sent, cause },
                (ConnectionEnd::Done | ConnectionEnd::Abandoned, _, _) => ServeEvent::Aborted {
                    bytes_sent,
                    cause: ServeAbort::ClosedByPeer,
                },
                (ConnectionEnd::Lost, _, _) => ServeEvent::Aborted {
                    bytes_sent,
                    cause: ServeAbort::ConnectionLost,
                },
            };
            self.notify(&serve.info, event);
            false
        });
        if conn.serves.is_empty() {
            state.conns.remove(&id);
        }
    }
}

/// The blobs protocol handler behind the gate. It is iroh-blobs' own connection handler,
/// plus one thing that handler has no use for: every connection is made known to the
/// authorizer for as long as it lives, so that it can be closed when its lease goes.
#[derive(Debug, Clone)]
pub(crate) struct GatedBlobs {
    store: Store,
    events: EventSender,
    authorizer: Arc<DataAccessAuthorizer>,
}

/// Reports the connection closed when the handler's future ends, however it ends: the
/// router aborts these futures at shutdown.
struct OpenConnection<'a> {
    authorizer: &'a DataAccessAuthorizer,
    id: u64,
    conn: Connection,
}

impl Drop for OpenConnection<'_> {
    fn drop(&mut self) {
        self.authorizer
            .connection_closed(self.id, self.conn.close_reason().as_ref());
    }
}

impl ProtocolHandler for GatedBlobs {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        // The id iroh-blobs puts in its provider events.
        let id = conn.stable_id() as u64;
        self.authorizer.connection_opened(id, conn.clone());
        let _open = OpenConnection {
            authorizer: &self.authorizer,
            id,
            conn: conn.clone(),
        };
        iroh_blobs::provider::handle_connection(conn, self.store.clone(), self.events.clone())
            .await;
        Ok(())
    }

    // What `BlobsProtocol` does, and what releases the store's lock for the next start.
    async fn shutdown(&self) {
        if let Err(cause) = self.store.shutdown().await {
            error!("error shutting down store: {cause:?}");
        }
    }
}

/// Stops the task it holds when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Start the gate that enforces `authorizer` on the `iroh-blobs` provider. Returns the
/// protocol handler to register for `iroh_blobs::ALPN` and the task that answers its connect
/// and GET requests.
pub(crate) fn spawn_provider_gate(
    authorizer: &Arc<DataAccessAuthorizer>,
    store: &Store,
) -> (GatedBlobs, tokio::task::JoinHandle<()>) {
    // Intercept EVERY incoming connection and blob GET right at the iroh-blobs data layer.
    // GETs also report their progress: that is how the sender sees a download happen.
    let mask = EventMask {
        connected: ConnectMode::Intercept,
        get: RequestMode::InterceptLog,
        get_many: RequestMode::Intercept,
        push: RequestMode::Disabled,
        observe: ObserveMode::Disabled,
        throttle: ThrottleMode::None,
    };
    let (events_tx, mut events_rx) = EventSender::channel(64, mask);

    // The observer is called from a task of its own: it writes to the database, and the gate
    // below has to keep answering connects and GETs meanwhile.
    let notice_rx = authorizer
        .notice_rx
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let reporter = notice_rx.map(|mut notices| {
        let authorizer = Arc::downgrade(authorizer);
        AbortOnDrop(tokio::spawn(async move {
            while let Some((info, event)) = notices.recv().await {
                let Some(authorizer) = authorizer.upgrade() else {
                    break;
                };
                let observer = authorizer
                    .observer
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                if let Some(observer) = observer {
                    observer.on_serve_event(&info, event);
                }
            }
        }))
    });

    let gate = authorizer.clone();
    let auth_task = tokio::spawn(async move {
        let _reporter = reporter;
        let mut stall_check = tokio::time::interval(STALL_CHECK_INTERVAL);
        stall_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let event = tokio::select! {
                event = events_rx.recv() => event,
                _ = stall_check.tick() => {
                    gate.cut_stalled(Instant::now());
                    continue;
                }
            };
            let Some(event) = event else {
                break;
            };
            match event {
                ProviderMessage::ClientConnected(msg) => {
                    let allowed = msg
                        .endpoint_id
                        .is_some_and(|peer| gate.admit(msg.connection_id, &peer.to_string()));
                    if !allowed {
                        gate.log_blocked("connection");
                    }
                    let _ = msg.tx.send(decision(allowed)).await;
                }
                ProviderMessage::GetRequestReceived(msg) => {
                    let id = msg.inner.connection_id;
                    let request = msg.inner.request_id;
                    let root = msg.inner.request.hash;
                    let metered = asks_for_file_bytes(&msg.inner.request.ranges);
                    let ranges = metered.then(|| msg.inner.request.ranges.clone());
                    let allowed = gate.get_started(id, root);
                    if !allowed {
                        gate.log_blocked("get");
                    }
                    let _ = msg.tx.send(decision(allowed)).await;
                    if allowed {
                        // Drained in a task of its own: the provider waits on this channel
                        // when it fills, and the gate must not wait on a transfer.
                        let mut updates = msg.rx;
                        let gate = gate.clone();
                        tokio::spawn(async move {
                            let starts = ranges.as_ref().map(RequestStarts::of);
                            let mut sent_all = false;
                            while let Ok(Some(update)) = updates.recv().await {
                                sent_all = matches!(update, RequestUpdate::Completed(_));
                                gate.get_update(id, request, root, &update, starts.as_ref());
                            }
                            gate.get_ended(id, request, root, sent_all, metered);
                        });
                    }
                }
                ProviderMessage::GetManyRequestReceived(msg) => {
                    let allowed =
                        gate.get_many_started(msg.inner.connection_id, &msg.inner.request.hashes);
                    if !allowed {
                        gate.log_blocked("get_many");
                    }
                    let _ = msg.tx.send(decision(allowed)).await;
                }
                // The handler reports a closed connection itself, with how it closed; push
                // and observe requests are disabled in the mask and never get here.
                _ => {}
            }
        }
    });

    let blobs = GatedBlobs {
        store: store.clone(),
        events: events_tx,
        authorizer: authorizer.clone(),
    };
    (blobs, auth_task)
}

fn decision(allowed: bool) -> Result<(), AbortReason> {
    if allowed {
        Ok(())
    } else {
        Err(AbortReason::Permission)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{BoxFuture, ControlDelegate, NoopControlDelegate};
    use crate::error::NetError;
    use crate::node::{DiscoveryConfig, P2pNode, StoreConfig};
    use crate::serve::DeliveryGuard;
    use crate::{ContentLimits, ContentRejected, ExpectedContent};
    use iroh::{address_lookup::MemoryLookup, SecretKey};
    use iroh_blobs::{ticket::BlobTicket, HashAndFormat};
    use lightning_proto::{refusal, ChannelKind, ClipboardItem, ControlMessage};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;
    use tempfile::tempdir;

    const MINUTE: Duration = Duration::from_secs(60);

    #[derive(Debug)]
    struct PolicyTestDelegate {
        expected_password: String,
        max_downloads: u32,
        downloads: AtomicU32,
        share_hashes: Mutex<HashMap<Uuid, String>>,
        authorizer: Arc<DataAccessAuthorizer>,
    }

    impl ControlDelegate for PolicyTestDelegate {
        fn on_authorize_share<'a>(
            &'a self,
            remote_node_id: String,
            share_id: Uuid,
            password: Option<String>,
            _requester: Option<lightning_proto::PeerInfo>,
        ) -> BoxFuture<'a, ControlMessage> {
            Box::pin(async move {
                if password.as_deref() != Some(self.expected_password.as_str()) {
                    return ControlMessage::refused(refusal::WRONG_PASSWORD, "wrong password");
                }
                let prev = self.downloads.fetch_add(1, Ordering::SeqCst);
                if prev >= self.max_downloads {
                    return ControlMessage::refused(
                        refusal::DOWNLOAD_LIMIT_REACHED,
                        "download limit exceeded",
                    );
                }
                if let Some(h) = self.share_hashes.lock().unwrap().get(&share_id) {
                    self.authorizer.grant_lease_str(
                        &remote_node_id,
                        h,
                        share_id,
                        Instant::now() + MINUTE,
                    );
                }
                ControlMessage::authorized(Some(self.max_downloads - prev - 1), 0, 0)
            })
        }

        fn on_clipboard_push<'a>(
            &'a self,
            _remote_node_id: String,
            _item: ClipboardItem,
            _ephemeral: bool,
            _on_lan: bool,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async { true })
        }
    }

    async fn start_node(
        lookup: &MemoryLookup,
        delegate: Arc<dyn ControlDelegate>,
        authorizer: Arc<DataAccessAuthorizer>,
    ) -> P2pNode {
        let node = P2pNode::start(
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            delegate,
            authorizer,
        )
        .await
        .expect("start node");
        lookup.add_endpoint_info(node.endpoint_addr());
        node
    }

    /// Fetch a ticket's content straight from the blobs ALPN, the way someone who has a link
    /// and skips the control channel would.
    async fn raw_fetch(receiver: &P2pNode, ticket: &BlobTicket) -> anyhow::Result<()> {
        let conn = receiver
            .endpoint()
            .connect(ticket.addr().clone(), iroh_blobs::ALPN)
            .await?;
        receiver
            .store
            .remote()
            .fetch(conn, HashAndFormat::new(ticket.hash(), ticket.format()))
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn p2p_directory_transfer_and_data_layer_bypass_protection() {
        let lookup = MemoryLookup::new();
        let authorizer = DataAccessAuthorizer::new();
        let policy = Arc::new(PolicyTestDelegate {
            expected_password: "secret".into(),
            max_downloads: 1,
            downloads: AtomicU32::new(0),
            share_hashes: Mutex::new(HashMap::new()),
            authorizer: authorizer.clone(),
        });

        let sender = start_node(&lookup, policy.clone(), authorizer.clone()).await;
        let receiver = start_node(
            &lookup,
            Arc::new(NoopControlDelegate),
            DataAccessAuthorizer::new(),
        )
        .await;

        // Seed two separate shares: Share A and Share B
        let src_dir = tempdir().unwrap();
        let proj_a = src_dir.path().join("demo_project");
        std::fs::create_dir_all(proj_a.join("nested")).unwrap();
        std::fs::write(proj_a.join("readme.md"), b"# Lightning P2P").unwrap();
        let large_blob = vec![0x42u8; 256 * 1024];
        std::fs::write(proj_a.join("nested/data.bin"), &large_blob).unwrap();

        let file_b = src_dir.path().join("private_b.txt");
        std::fs::write(&file_b, b"top secret B").unwrap();

        let seeded_a = sender.seed_paths(&[proj_a]).await.expect("seed A");
        let seeded_b = sender.seed_paths(&[file_b]).await.expect("seed B");

        let share_a_id = Uuid::new_v4();
        policy
            .share_hashes
            .lock()
            .unwrap()
            .insert(share_a_id, seeded_a.hash.clone());

        // P0 Security Check 1: Bypassing control channel by dialing iroh_blobs::ALPN directly MUST fail!
        let ticket_a: BlobTicket = seeded_a.blob_ticket.parse().unwrap();
        assert!(
            raw_fetch(&receiver, &ticket_a).await.is_err(),
            "unauthorized direct iroh-blobs fetch must be rejected at data layer"
        );

        let out_dir = tempdir().unwrap();

        // Wrong password rejected
        let err = receiver
            .download_share(
                share_a_id,
                &seeded_a.blob_ticket,
                Some("nope".into()),
                None,
                out_dir.path(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::Refused { .. }));

        // Correct password grants data-layer lease for Share A ONLY and succeeds
        let res = receiver
            .download_share(
                share_a_id,
                &seeded_a.blob_ticket,
                Some("secret".into()),
                None,
                out_dir.path(),
            )
            .await
            .expect("download A");
        assert_eq!(res.exported_paths.len(), 2);
        assert_eq!(res.channel, ChannelKind::LanDirect);
        assert_eq!(
            std::fs::read(out_dir.path().join("demo_project/nested/data.bin")).unwrap(),
            large_blob
        );

        // P0 Security Check 2: Peer authorized for Share A STILL CANNOT fetch Share B directly!
        let ticket_b: BlobTicket = seeded_b.blob_ticket.parse().unwrap();
        assert!(
            raw_fetch(&receiver, &ticket_b).await.is_err(),
            "peer with lease for Share A must NOT be able to fetch Share B"
        );

        // Second download rejected by max_downloads=1
        let out_dir2 = tempdir().unwrap();
        let err2 = receiver
            .download_share(
                share_a_id,
                &seeded_a.blob_ticket,
                Some("secret".into()),
                None,
                out_dir2.path(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err2, NetError::Refused { .. }));

        sender.shutdown().await.unwrap();
        receiver.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn content_limits_are_checked_before_anything_is_fetched() {
        let lookup = MemoryLookup::new();
        let authorizer = DataAccessAuthorizer::new();
        let policy = Arc::new(PolicyTestDelegate {
            expected_password: "pw".into(),
            max_downloads: 10,
            downloads: AtomicU32::new(0),
            share_hashes: Mutex::new(HashMap::new()),
            authorizer: authorizer.clone(),
        });
        let sender = start_node(&lookup, policy.clone(), authorizer).await;
        let receiver = start_node(
            &lookup,
            Arc::new(NoopControlDelegate),
            DataAccessAuthorizer::new(),
        )
        .await;
        let src = tempdir().unwrap();
        std::fs::write(src.path().join("a.bin"), vec![1u8; 3000]).unwrap();
        std::fs::write(src.path().join("b.bin"), vec![2u8; 70_000]).unwrap();
        let seeded = sender
            .seed_paths(&[src.path().join("a.bin"), src.path().join("b.bin")])
            .await
            .unwrap();
        let share_id = Uuid::new_v4();
        policy
            .share_hashes
            .lock()
            .unwrap()
            .insert(share_id, seeded.hash.clone());

        let out = tempdir().unwrap();
        let fetch = |limits: ContentLimits| {
            let receiver = &receiver;
            let ticket = seeded.blob_ticket.clone();
            let dest = out.path().to_path_buf();
            async move {
                receiver
                    .download_share_limited(
                        share_id,
                        &ticket,
                        Some("pw".into()),
                        None,
                        &dest,
                        &limits,
                    )
                    .await
            }
        };
        let rejected = |result: Result<_, NetError>| match result {
            Err(NetError::Other(err)) => err.downcast::<ContentRejected>().ok(),
            _ => None,
        };
        let exact = ExpectedContent {
            total_bytes: 73_000,
            file_count: 2,
        };

        let too_large = fetch(ContentLimits {
            max_bytes: Some(72_999),
            expect: None,
        })
        .await;
        assert_eq!(
            rejected(too_large),
            Some(ContentRejected::TooLarge {
                total_bytes: 73_000,
                file_count: 2
            })
        );
        for wrong in [
            ExpectedContent {
                total_bytes: 3000,
                ..exact
            },
            ExpectedContent {
                file_count: 1,
                ..exact
            },
        ] {
            let mismatch = fetch(ContentLimits {
                max_bytes: None,
                expect: Some(wrong),
            })
            .await;
            assert_eq!(rejected(mismatch), Some(ContentRejected::Mismatch));
        }
        // Nothing was written for any of them. The sizes were judged on what the first
        // request of a download proves (the names and the last chunk of every file), so
        // that much may be in the store, unpinned, until its next collection.
        assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 0);

        let fits = fetch(ContentLimits {
            max_bytes: Some(73_000),
            expect: Some(exact),
        })
        .await
        .unwrap();
        assert_eq!(fits.exported_paths.len(), 2);

        sender.shutdown().await.unwrap();
        receiver.shutdown().await.unwrap();
    }

    fn hash(byte: u8) -> Hash {
        Hash::from_bytes([byte; 32])
    }

    #[test]
    fn a_lease_is_for_one_node_one_hash_and_one_scope_until_its_deadline() {
        let authorizer = DataAccessAuthorizer::new();
        let (share, other_share) = (Uuid::new_v4(), Uuid::new_v4());
        let now = Instant::now();

        authorizer.grant_lease("alice", hash(1), share, now + MINUTE);
        assert!(authorizer.is_peer_allowed_connect("alice"));
        assert!(authorizer.is_hash_authorized("alice", hash(1)));
        assert!(authorizer.is_hash_authorized_str("alice", &hash(1).to_string()));
        assert!(!authorizer.is_hash_authorized_str("alice", "not a hash"));
        // Not another hash, and not another node.
        assert!(!authorizer.is_hash_authorized("alice", hash(2)));
        assert!(!authorizer.is_peer_allowed_connect("bob"));
        assert!(!authorizer.is_hash_authorized("bob", hash(1)));
        assert_eq!(
            authorizer.lease_deadline(share, "alice"),
            Some(now + MINUTE)
        );
        assert_eq!(authorizer.lease_deadline(other_share, "alice"), None);

        // A lease that has run out allows nothing, without anyone having to purge it.
        authorizer.grant_lease("carol", hash(1), share, now);
        assert!(!authorizer.is_peer_allowed_connect("carol"));
        assert!(!authorizer.is_hash_authorized("carol", hash(1)));
        assert_eq!(authorizer.lease_deadline(share, "carol"), None);

        // Two shares with the same content: ending one leaves the other's lease alone.
        authorizer.grant_lease("alice", hash(1), other_share, now + MINUTE);
        authorizer.revoke_scope(share);
        assert!(authorizer.is_hash_authorized("alice", hash(1)));
        authorizer.revoke_scope(other_share);
        assert!(!authorizer.is_hash_authorized("alice", hash(1)));
        assert!(!authorizer.is_peer_allowed_connect("alice"));

        // One node's lease, and one node altogether.
        for node in ["alice", "bob"] {
            authorizer.grant_lease(node, hash(1), share, now + MINUTE);
            authorizer.grant_lease(node, hash(2), other_share, now + MINUTE);
        }
        authorizer.revoke_lease(share, "alice");
        assert!(!authorizer.is_hash_authorized("alice", hash(1)));
        assert!(authorizer.is_hash_authorized("alice", hash(2)));
        assert!(authorizer.is_hash_authorized("bob", hash(1)));
        authorizer.revoke_node("bob");
        assert!(!authorizer.is_peer_allowed_connect("bob"));
        assert!(authorizer.is_peer_allowed_connect("alice"));
    }

    #[test]
    fn the_lease_table_is_bounded_and_makes_room_from_leases_that_ran_out() {
        let authorizer = DataAccessAuthorizer::new();
        let share = Uuid::new_v4();
        let now = Instant::now();
        // Half of them already over.
        for i in 0..MAX_LEASES {
            let deadline = if i % 2 == 0 { now } else { now + MINUTE };
            authorizer.grant_lease(&format!("node-{i}"), hash(1), share, deadline);
        }
        // Full, but the lapsed half makes room.
        authorizer.grant_lease("late", hash(1), share, now + MINUTE);
        assert!(authorizer.is_hash_authorized("late", hash(1)));
        assert_eq!(authorizer.state().leases.count, MAX_LEASES / 2 + 1);

        // Full of live leases: the table stays at its bound, the oldest leases go.
        for i in 0..MAX_LEASES {
            authorizer.grant_lease(
                &format!("more-{i}"),
                hash(1),
                share,
                now + MINUTE + Duration::from_millis(i as u64 + 1),
            );
        }
        assert!(authorizer.state().leases.count <= MAX_LEASES);
        assert!(authorizer.is_hash_authorized(&format!("more-{}", MAX_LEASES - 1), hash(1)));
        assert!(!authorizer.is_hash_authorized("node-1", hash(1)));
    }

    /// A stranger with one open link makes node ids by the thousand and authorises each one.
    /// Before, the full table then turned away every other share's receivers.
    #[test]
    fn a_flood_against_one_share_pushes_out_its_own_leases_not_another_shares() {
        let authorizer = DataAccessAuthorizer::new();
        let (flooded, other) = (Uuid::new_v4(), Uuid::new_v4());
        let now = Instant::now();
        authorizer.grant_lease("alice", hash(2), other, now + MINUTE);
        for i in 0..MAX_LEASES + 64 {
            authorizer.grant_lease(&format!("bot-{i}"), hash(1), flooded, now + MINUTE);
        }
        assert!(authorizer.state().leases.count <= MAX_LEASES);
        // The other share's receiver kept its lease, and a new one still gets in.
        assert!(authorizer.is_hash_authorized("alice", hash(2)));
        authorizer.grant_lease("bob", hash(2), other, now + MINUTE);
        assert!(authorizer.is_hash_authorized("bob", hash(2)));
        assert!(authorizer.is_hash_authorized("alice", hash(2)));
        assert!(authorizer.state().leases.count <= MAX_LEASES);
        // The latest bots are in; the flood pushed out its own oldest.
        assert!(authorizer.is_hash_authorized(&format!("bot-{}", MAX_LEASES + 63), hash(1)));
    }

    type EventHook = Box<dyn FnMut(&ServeEvent) + Send>;

    /// Records what the observer is told, and lets a test act on an event the moment it
    /// arrives.
    #[derive(Default)]
    struct Recorder {
        events: Mutex<Vec<(ServeInfo, ServeEvent)>>,
        on_event: Mutex<Option<EventHook>>,
    }

    impl std::fmt::Debug for Recorder {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Recorder").finish_non_exhaustive()
        }
    }

    impl ServeObserver for Recorder {
        fn on_serve_event(&self, serve: &ServeInfo, event: ServeEvent) {
            self.events.lock().unwrap().push((serve.clone(), event));
            if let Some(hook) = self.on_event.lock().unwrap().as_mut() {
                hook(&event);
            }
        }
    }

    impl Recorder {
        fn events(&self) -> Vec<ServeEvent> {
            self.events.lock().unwrap().iter().map(|e| e.1).collect()
        }

        /// Wait until the download has ended, and return how.
        async fn outcome(&self) -> ServeEvent {
            for _ in 0..500 {
                if let Some(last @ (ServeEvent::Delivered { .. } | ServeEvent::Aborted { .. })) =
                    self.events().last().copied()
                {
                    return last;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the download never ended: {:?}", self.events());
        }

        /// Do `act` the moment the download is being served, before its data goes out. Unlike
        /// [`once_under_way`](Self::once_under_way) this does not depend on the transfer
        /// lasting long enough to report progress.
        fn once_started(&self, mut act: impl FnMut() + Send + 'static) {
            *self.on_event.lock().unwrap() = Some(Box::new(move |event| {
                if matches!(event, ServeEvent::Started) {
                    act();
                }
            }));
        }

        /// Do `act` as soon as file bytes are on their way.
        fn once_under_way(&self, mut act: impl FnMut() + Send + 'static) {
            *self.on_event.lock().unwrap() = Some(Box::new(move |event| {
                if matches!(event, ServeEvent::Progress { bytes_sent } if *bytes_sent > 0) {
                    act();
                }
            }));
        }
    }

    struct Serving {
        sender: P2pNode,
        receiver: P2pNode,
        recorder: Arc<Recorder>,
        ticket: BlobTicket,
        share: Uuid,
        file_bytes: u64,
        _src: tempfile::TempDir,
    }

    /// A sender seeding one file of `file_bytes`, and a receiver that holds a lease for it.
    async fn serving(file_bytes: usize) -> Serving {
        let lookup = MemoryLookup::new();
        let sender = start_node(
            &lookup,
            Arc::new(NoopControlDelegate),
            DataAccessAuthorizer::new(),
        )
        .await;
        let receiver = start_node(
            &lookup,
            Arc::new(NoopControlDelegate),
            DataAccessAuthorizer::new(),
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        sender.authorizer().set_serve_observer(recorder.clone());

        let src = tempdir().unwrap();
        let file = src.path().join("payload.bin");
        std::fs::write(&file, vec![0x5au8; file_bytes]).unwrap();
        let seeded = sender.seed_paths(&[file]).await.expect("seed");
        let ticket: BlobTicket = seeded.blob_ticket.parse().unwrap();
        let share = Uuid::new_v4();
        sender.authorizer().grant_lease(
            &receiver.node_id(),
            ticket.hash(),
            share,
            Instant::now() + MINUTE,
        );
        Serving {
            sender,
            receiver,
            recorder,
            ticket,
            share,
            file_bytes: file_bytes as u64,
            _src: src,
        }
    }

    impl Serving {
        async fn connect(&self) -> Connection {
            self.receiver
                .endpoint()
                .connect(self.ticket.addr().clone(), iroh_blobs::ALPN)
                .await
                .expect("a node with a lease may connect")
        }

        async fn fetch(&self, conn: Connection) -> anyhow::Result<()> {
            let content = HashAndFormat::new(self.ticket.hash(), self.ticket.format());
            self.receiver.store.remote().fetch(conn, content).await?;
            Ok(())
        }

        async fn shutdown(self) {
            self.sender.shutdown().await.unwrap();
            self.receiver.shutdown().await.unwrap();
        }
    }

    /// The sender has sent everything long before it can know the receiver has it. Only the
    /// receiver closing the connection, saying it is done, makes it a delivery.
    #[tokio::test]
    async fn a_download_is_delivered_when_the_receiver_says_so_and_not_before() {
        let s = serving(512 * 1024).await;
        let conn = s.connect().await;
        let delivery = DeliveryGuard::new(&conn);
        s.fetch(conn).await.expect("fetch");

        // Everything is fetched, and the receiver has not said it is done yet.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let events = s.recorder.events();
        assert_eq!(events.first(), Some(&ServeEvent::Started));
        assert!(
            events
                .iter()
                .all(|e| matches!(e, ServeEvent::Started | ServeEvent::Progress { .. })),
            "ended before the receiver closed: {events:?}"
        );
        assert!(s.sender.authorizer().is_serving(s.share));
        assert!(!s.sender.authorizer().is_serving(Uuid::new_v4()));

        delivery.confirm();
        assert_eq!(
            s.recorder.outcome().await,
            ServeEvent::Delivered {
                bytes_sent: s.file_bytes
            }
        );
        assert!(!s.sender.authorizer().is_serving(s.share));

        // What the events say about the download.
        let (info, _) = s.recorder.events.lock().unwrap()[0].clone();
        assert_eq!(info.remote_node_id, s.receiver.node_id());
        assert_eq!(info.root_hash, s.ticket.hash().to_string());
        assert_eq!(info.scopes, vec![s.share]);
        assert_eq!(info.channel, ChannelKind::LanDirect);
        // Progress never runs backwards and never past the size of the files.
        let mut last = 0;
        for event in s.recorder.events() {
            if let ServeEvent::Progress { bytes_sent } = event {
                assert!(bytes_sent >= last && bytes_sent <= s.file_bytes);
                last = bytes_sent;
            }
        }
        s.shutdown().await;
    }

    /// A receiver that checks the sizes first (an offer's content limits) asks for the last
    /// chunk of every file before the files. That request moves past every file without
    /// sending it, and must not count as sending it: the sender showed 100 % before a byte
    /// of the files had gone out, and twice the share's size at the end.
    #[tokio::test]
    async fn a_size_check_before_the_fetch_is_not_counted_as_sent() {
        let s = serving(512 * 1024).await;
        let conn = s.connect().await;
        let delivery = DeliveryGuard::new(&conn);
        let limits = ContentLimits {
            max_bytes: Some(s.file_bytes),
            expect: None,
        };
        crate::content_check::check_content(&conn, s.ticket.hash(), &limits)
            .await
            .expect("the sizes fit");
        let after_check: Vec<u64> = s
            .recorder
            .events()
            .iter()
            .filter_map(|event| match event {
                ServeEvent::Progress { bytes_sent } => Some(*bytes_sent),
                _ => None,
            })
            .collect();
        assert!(
            after_check.iter().all(|sent| *sent == 0),
            "the size check counted as file bytes: {after_check:?}"
        );
        s.fetch(conn).await.expect("fetch");
        delivery.confirm();
        assert_eq!(
            s.recorder.outcome().await,
            ServeEvent::Delivered {
                bytes_sent: s.file_bytes
            }
        );
        s.shutdown().await;
    }

    #[tokio::test]
    async fn a_download_the_receiver_gives_up_on_is_not_delivered() {
        let s = serving(256 * 1024).await;
        let conn = s.connect().await;
        let delivery = DeliveryGuard::new(&conn);
        s.fetch(conn).await.expect("fetch");
        // The bytes all arrived, and then something went wrong on the receiver's side
        // (the disk filled up while saving, say): the guard is dropped, not confirmed.
        drop(delivery);
        assert_eq!(
            s.recorder.outcome().await,
            ServeEvent::Aborted {
                bytes_sent: s.file_bytes,
                cause: ServeAbort::ClosedByPeer
            }
        );
        s.shutdown().await;
    }

    /// Revoking used to delete map entries and nothing else: a download that had started ran
    /// to its end, minutes or hours later.
    #[tokio::test]
    async fn revoking_a_lease_cuts_the_transfer_running_on_it() {
        let s = serving(16 * 1024 * 1024).await;
        let (authorizer, share) = (s.sender.authorizer(), s.share);
        s.recorder
            .once_under_way(move || authorizer.revoke_scope(share));

        let conn = s.connect().await;
        let fetched = s.fetch(conn).await;
        assert!(
            fetched.is_err(),
            "the fetch ran to its end after the revoke"
        );

        let ServeEvent::Aborted { bytes_sent, cause } = s.recorder.outcome().await else {
            panic!("a cut transfer is not a delivery");
        };
        assert_eq!(cause, ServeAbort::Revoked);
        assert!(bytes_sent > 0 && bytes_sent < s.file_bytes, "{bytes_sent}");
        // And nothing is left to come back with.
        assert!(!s
            .sender
            .authorizer()
            .is_peer_allowed_connect(&s.receiver.node_id()));
        assert!(raw_fetch(&s.receiver, &s.ticket).await.is_err());
        s.shutdown().await;
    }

    /// A receiver that stops reading, or never says how its download went, used to keep the
    /// connection, the sender's row and its active-transfer count alive for good.
    #[tokio::test]
    async fn a_download_that_goes_quiet_is_cut() {
        // Stuck mid-transfer.
        let s = serving(16 * 1024 * 1024).await;
        let authorizer = s.sender.authorizer();
        s.recorder.once_under_way(move || {
            authorizer.cut_stalled(Instant::now() + SEND_STALL);
        });
        let conn = s.connect().await;
        assert!(s.fetch(conn).await.is_err(), "a stalled transfer ran on");
        let ServeEvent::Aborted { cause, .. } = s.recorder.outcome().await else {
            panic!("a stalled transfer is not a delivery");
        };
        assert_eq!(cause, ServeAbort::Stalled);
        s.shutdown().await;

        // Everything sent, and then no word from the receiver.
        let s = serving(64 * 1024).await;
        let conn = s.connect().await;
        let _silent = conn.clone();
        s.fetch(conn).await.expect("fetch");
        let authorizer = s.sender.authorizer();
        // Writing out the files may take long: a while without a word is not yet a stall.
        authorizer.cut_stalled(Instant::now() + SEND_STALL);
        assert!(authorizer.is_serving(s.share));
        authorizer.cut_stalled(Instant::now() + VERDICT_WAIT);
        let ServeEvent::Aborted { cause, .. } = s.recorder.outcome().await else {
            panic!("an unconfirmed download is not a delivery");
        };
        assert_eq!(cause, ServeAbort::Stalled);
        assert!(!authorizer.is_serving(s.share));
        s.shutdown().await;
    }

    #[tokio::test]
    async fn removing_a_node_cuts_its_transfers() {
        let s = serving(16 * 1024 * 1024).await;
        let (authorizer, node) = (s.sender.authorizer(), s.receiver.node_id());
        s.recorder
            .once_under_way(move || authorizer.revoke_node(&node));

        let conn = s.connect().await;
        assert!(s.fetch(conn).await.is_err());
        assert!(matches!(
            s.recorder.outcome().await,
            ServeEvent::Aborted {
                cause: ServeAbort::Revoked,
                ..
            }
        ));
        s.shutdown().await;
    }

    /// A lease running out stops new downloads, not one under way. A parallel download asks
    /// for its pieces one GET after another on its connection, for as long as it takes:
    /// while one of them runs (or one ended a moment ago), the next is let in, as the single
    /// GET of a small share runs to its end. Once none runs, the connection is back to
    /// needing a lease.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_pieces_of_a_download_under_way_outlive_its_lease() {
        use futures::StreamExt;
        use iroh_blobs::api::remote::GetProgressItem;
        use iroh_blobs::protocol::{ChunkRanges, ChunkRangesExt, GetRequest};

        let s = serving(64 * 1024 * 1024).await;
        let conn = s.connect().await;
        let remote = s.receiver.store.remote().clone();
        let root = s.ticket.hash();
        // Offset 2 is the file (0 the list of contents, 1 the names).
        let piece = |chunks: std::ops::Range<u64>| {
            GetRequest::builder()
                .offset(2, ChunkRanges::chunks(chunks))
                .build(root)
        };
        let get = |request: GetRequest| {
            let remote = remote.clone();
            let conn = conn.clone();
            async move { remote.execute_get(conn, request).await }
        };

        // The list of contents first, as every download begins: it says which hash a piece
        // of offset 2 is for.
        get(GetRequest::new(
            root,
            iroh_blobs::protocol::ChunkRangesSeq::from_ranges([
                ChunkRanges::all(),
                ChunkRanges::all(),
            ]),
        ))
        .await
        .expect("the list of contents");
        // A first piece, under the lease: once data flows, it is left unread, so it stays
        // in flight (flow control holds the sender back).
        let first = remote.execute_get(conn.clone(), piece(0..32 * 1024));
        let mut first = Box::pin(first.stream());
        loop {
            match first.next().await {
                Some(GetProgressItem::Progress(bytes)) if bytes > 0 => break,
                Some(GetProgressItem::Progress(_)) => {}
                other => panic!("the first piece did not get under way: {other:?}"),
            }
        }
        // The lease runs out.
        s.sender
            .authorizer()
            .grant_lease(&s.receiver.node_id(), root, s.share, Instant::now());
        assert_eq!(
            s.sender
                .authorizer()
                .lease_deadline(s.share, &s.receiver.node_id()),
            None
        );

        // The next piece of the download under way is let in.
        get(piece(40 * 1024..41 * 1024))
            .await
            .expect("a piece of a running download");

        // The next pieces often come a round trip after the last ones ended.
        drop(first);
        tokio::time::sleep(PIECE_GAP / 6).await;
        get(piece(41 * 1024..42 * 1024))
            .await
            .expect("a piece right after the others ended");

        // With nothing running any more, a GET needs a lease again.
        tokio::time::sleep(PIECE_GAP).await;
        assert!(
            get(piece(50 * 1024..50 * 1024 + 16)).await.is_err(),
            "a GET without a lease or a running download got in"
        );
        // And a fresh connection without a lease gets nothing either.
        assert!(raw_fetch(&s.receiver, &s.ticket).await.is_err());
        s.shutdown().await;
    }

    /// Two shares of the same files have the same hash. Ending one of them must not stop a
    /// download that the other one also allows.
    #[tokio::test]
    async fn a_transfer_another_share_also_allows_survives_the_end_of_one() {
        let s = serving(4 * 1024 * 1024).await;
        let twin = Uuid::new_v4();
        s.sender.authorizer().grant_lease(
            &s.receiver.node_id(),
            s.ticket.hash(),
            twin,
            Instant::now() + MINUTE,
        );
        let (authorizer, share) = (s.sender.authorizer(), s.share);
        // A 4 MiB transfer over loopback can be over before its first progress report.
        s.recorder
            .once_started(move || authorizer.revoke_scope(share));

        let conn = s.connect().await;
        let delivery = DeliveryGuard::new(&conn);
        s.fetch(conn).await.expect("the twin share still allows it");
        delivery.confirm();
        assert_eq!(
            s.recorder.outcome().await,
            ServeEvent::Delivered {
                bytes_sent: s.file_bytes
            }
        );
        let receiver = s.receiver.node_id();
        assert_eq!(s.sender.authorizer().lease_deadline(share, &receiver), None);

        // When the twin ends too, the node is out.
        s.sender.authorizer().revoke_scope(twin);
        assert!(!s.sender.authorizer().is_peer_allowed_connect(&receiver));
        s.shutdown().await;
    }
}
