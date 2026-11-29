use crate::control::{ping_peer, send_control_request, ControlDelegate, LightningControlProtocol};
use iroh::{
    address_lookup::MemoryLookup,
    endpoint::{presets, Connection},
    protocol::Router,
    Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey, TransportAddr,
};
use iroh_blobs::{
    api::Store,
    format::collection::Collection,
    provider::events::{
        AbortReason, ConnectMode, EventMask, EventSender, ObserveMode, ProviderMessage,
        RequestMode, ThrottleMode,
    },
    store::{fs::FsStore, mem::MemStore},
    ticket::BlobTicket,
    BlobsProtocol, Hash, HashAndFormat,
};
use lightning_proto::{ChannelKind, ControlMessage, CONTROL_ALPN};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tracing::{debug, info, warn};
use walkdir::WalkDir;

#[derive(Debug, Error)]
pub enum NetError {
    #[error("iroh error: {0}")]
    Iroh(String),
    #[error("invalid ticket: {0}")]
    InvalidTicket(String),
    #[error("share authorization rejected: {0}")]
    Unauthorized(String),
    #[error("invalid path in collection: {0}")]
    InvalidPath(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("anyhow error: {0}")]
    Other(#[from] anyhow::Error),
}

#[derive(Debug, Clone)]
pub struct SeededContent {
    pub blob_ticket: String,
    pub hash: String,
    pub name: String,
    pub total_bytes: u64,
    pub file_count: u32,
    pub is_dir: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadedContent {
    pub exported_paths: Vec<PathBuf>,
    pub total_bytes: u64,
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
}

pub enum StoreConfig {
    Persistent(PathBuf),
    InMemory,
}

pub enum DiscoveryConfig {
    /// Production: N0 preset (DNS + pkarr + Relay), with optional custom Relay URL.
    Production { custom_relay_url: Option<String> },
    /// Offline / unit test loopback with explicit MemoryLookup.
    LocalLoopback(MemoryLookup),
}

/// Data-transfer-layer authorizer enforced directly on `iroh-blobs` `ProviderMessage` events.
/// Prevents bypassing `lightning/ctrl/1` guest share policies (password / TTL / max_downloads /
/// revocation) by dialing `iroh_blobs::ALPN` directly with a raw `BlobTicket`.
#[derive(Debug, Default)]
pub struct DataAccessAuthorizer {
    /// `(remote_node_id, root_blob_hash) -> lease_expiry`
    leases: Mutex<HashMap<(String, Hash), Instant>>,
    /// Trusted peer NodeIDs allowed to connect without guest leases.
    trusted_nodes: Mutex<HashSet<String>>,
}

impl DataAccessAuthorizer {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Grant a time-bounded data-layer lease allowing `remote_node_id` to fetch `root_hash`.
    pub fn grant_lease(&self, remote_node_id: &str, root_hash: Hash, ttl: Duration) {
        let mut leases = self.leases.lock().expect("authorizer lease lock");
        let now = Instant::now();
        leases.retain(|_, exp| *exp > now);
        leases.insert((remote_node_id.to_string(), root_hash), now + ttl);
    }

    /// Grant a lease by string hash representation.
    pub fn grant_lease_str(
        &self,
        remote_node_id: &str,
        root_hash_str: &str,
        ttl: Duration,
    ) -> bool {
        let Ok(hash) = root_hash_str.parse::<Hash>() else {
            return false;
        };
        self.grant_lease(remote_node_id, hash, ttl);
        true
    }

    /// Immediately revoke all active guest leases for a revoked/expired share hash.
    pub fn revoke_hash_str(&self, root_hash_str: &str) {
        if let Ok(hash) = root_hash_str.parse::<Hash>() {
            let mut leases = self.leases.lock().expect("authorizer lease lock");
            leases.retain(|(_, h), _| *h != hash);
        }
    }

    pub fn set_trusted_nodes(&self, nodes: impl IntoIterator<Item = String>) {
        let mut guard = self.trusted_nodes.lock().expect("trusted nodes lock");
        *guard = nodes.into_iter().collect();
    }

    pub fn add_trusted_node(&self, node_id: String) {
        self.trusted_nodes
            .lock()
            .expect("trusted nodes lock")
            .insert(node_id);
    }

    pub fn remove_trusted_node(&self, node_id: &str) {
        self.trusted_nodes
            .lock()
            .expect("trusted nodes lock")
            .remove(node_id);
    }

    pub fn is_peer_allowed_connect(&self, remote_node_id: &str) -> bool {
        if self
            .trusted_nodes
            .lock()
            .expect("trusted nodes lock")
            .contains(remote_node_id)
        {
            return true;
        }
        let now = Instant::now();
        let mut leases = self.leases.lock().expect("authorizer lease lock");
        leases.retain(|_, exp| *exp > now);
        leases.keys().any(|(peer, _)| peer == remote_node_id)
    }

    pub fn is_hash_authorized(&self, remote_node_id: &str, hash: Hash) -> bool {
        if self
            .trusted_nodes
            .lock()
            .expect("trusted nodes lock")
            .contains(remote_node_id)
        {
            return true;
        }
        let now = Instant::now();
        let mut leases = self.leases.lock().expect("authorizer lease lock");
        leases.retain(|_, exp| *exp > now);
        leases
            .get(&(remote_node_id.to_string(), hash))
            .is_some_and(|exp| *exp > now)
    }
}

pub struct P2pNode {
    router: Router,
    store: Store,
    authorizer: Arc<DataAccessAuthorizer>,
    _fs_store_keepalive: Option<FsStore>,
    _auth_task: tokio::task::JoinHandle<()>,
}

impl P2pNode {
    pub async fn start(
        secret_key: SecretKey,
        store_cfg: StoreConfig,
        discovery: DiscoveryConfig,
        delegate: Arc<dyn ControlDelegate>,
        authorizer: Arc<DataAccessAuthorizer>,
    ) -> Result<Self, NetError> {
        let endpoint = match discovery {
            DiscoveryConfig::Production { custom_relay_url } => {
                let mut builder = Endpoint::builder(presets::N0).secret_key(secret_key);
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
            DiscoveryConfig::LocalLoopback(lookup) => Endpoint::builder(presets::Minimal)
                .secret_key(secret_key)
                .relay_mode(RelayMode::Disabled)
                .address_lookup(lookup)
                .bind()
                .await
                .map_err(|e| NetError::Iroh(e.to_string()))?,
        };

        let (store, fs_keepalive): (Store, Option<FsStore>) = match store_cfg {
            StoreConfig::Persistent(dir) => {
                std::fs::create_dir_all(&dir)?;
                let fs = FsStore::load(&dir)
                    .await
                    .map_err(|e| NetError::Iroh(format!("failed to load FsStore: {e}")))?;
                let s: Store = fs.clone().into();
                (s, Some(fs))
            }
            StoreConfig::InMemory => (MemStore::new().into(), None),
        };

        // Intercept EVERY incoming connection and blob GET right at the iroh-blobs data layer.
        let mask = EventMask {
            connected: ConnectMode::Intercept,
            get: RequestMode::Intercept,
            get_many: RequestMode::Intercept,
            push: RequestMode::Disabled,
            observe: ObserveMode::Disabled,
            throttle: ThrottleMode::None,
        };
        let (events_tx, mut events_rx) = EventSender::channel(64, mask);
        let auth_clone = authorizer.clone();
        let auth_task = tokio::spawn(async move {
            let mut conn_peers: HashMap<u64, String> = HashMap::new();
            while let Some(event) = events_rx.recv().await {
                match event {
                    ProviderMessage::ClientConnected(msg) => {
                        let decision = match msg.endpoint_id {
                            Some(ep) => {
                                let id_str = ep.to_string();
                                if auth_clone.is_peer_allowed_connect(&id_str) {
                                    conn_peers.insert(msg.connection_id, id_str);
                                    Ok(())
                                } else {
                                    warn!(peer = %id_str, "blocked unauthorized direct iroh-blobs connection");
                                    Err(AbortReason::Permission)
                                }
                            }
                            None => Err(AbortReason::Permission),
                        };
                        let _ = msg.tx.send(decision).await;
                    }
                    ProviderMessage::GetRequestReceived(msg) => {
                        let decision = match conn_peers.get(&msg.connection_id) {
                            Some(peer) if auth_clone.is_hash_authorized(peer, msg.request.hash) => {
                                Ok(())
                            }
                            other => {
                                warn!(
                                    peer = ?other,
                                    hash = %msg.request.hash,
                                    "blocked unauthorized blob GET at data layer"
                                );
                                Err(AbortReason::Permission)
                            }
                        };
                        let _ = msg.tx.send(decision).await;
                    }
                    ProviderMessage::GetManyRequestReceived(msg) => {
                        let decision = match conn_peers.get(&msg.connection_id) {
                            Some(peer)
                                if msg
                                    .request
                                    .hashes
                                    .iter()
                                    .all(|h| auth_clone.is_hash_authorized(peer, *h)) =>
                            {
                                Ok(())
                            }
                            other => {
                                warn!(
                                    peer = ?other,
                                    "blocked unauthorized blob GET_MANY at data layer"
                                );
                                Err(AbortReason::Permission)
                            }
                        };
                        let _ = msg.tx.send(decision).await;
                    }
                    ProviderMessage::ConnectionClosed(msg) => {
                        conn_peers.remove(&msg.connection_id);
                    }
                    _ => {}
                }
            }
        });

        let blobs_proto = BlobsProtocol::new(&store, Some(events_tx));
        let ctrl_proto = LightningControlProtocol::new(delegate);

        let router = Router::builder(endpoint)
            .accept(iroh_blobs::ALPN, blobs_proto)
            .accept(CONTROL_ALPN, ctrl_proto)
            .spawn();

        info!(node_id = %router.endpoint().id(), "Lightning P2P node started with data-layer auth");

        Ok(Self {
            router,
            store,
            authorizer,
            _fs_store_keepalive: fs_keepalive,
            _auth_task: auth_task,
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

    pub async fn wait_online(&self) {
        self.router.endpoint().online().await;
    }

    /// Verify whether a previously seeded collection hash is still intact in the local blob store.
    pub async fn has_collection(&self, hash_str: &str) -> bool {
        let Ok(hash) = hash_str.parse::<Hash>() else {
            return false;
        };
        Collection::load(hash, &self.store).await.is_ok()
    }

    /// Seed one or more files/directories into `iroh-blobs` as a verifiable Collection.
    /// Preserves directory hierarchy without creating duplicate ZIP files.
    pub async fn seed_paths(&self, paths: &[PathBuf]) -> Result<SeededContent, NetError> {
        if paths.is_empty() {
            return Err(NetError::InvalidPath("no paths provided".into()));
        }

        let mut named_entries: Vec<(String, Hash)> = Vec::new();
        let mut total_bytes: u64 = 0;
        let mut file_count: u32 = 0;
        let mut is_dir = paths.len() > 1;

        let display_name = if paths.len() == 1 {
            paths[0]
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "share".into())
        } else {
            format!("{} items", paths.len())
        };

        let mut temp_tags = Vec::new();

        for raw_path in paths {
            let abs = std::path::absolute(raw_path)?;
            let meta = tokio::fs::metadata(&abs).await?;
            let root_name = abs
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "item".into());

            if meta.is_file() {
                let tag = self
                    .store
                    .blobs()
                    .add_path(&abs)
                    .await
                    .map_err(|e| NetError::Iroh(format!("add_path failed: {e}")))?;
                total_bytes += meta.len();
                file_count += 1;
                named_entries.push((root_name, tag.hash));
                temp_tags.push(tag);
            } else if meta.is_dir() {
                is_dir = true;
                for entry in WalkDir::new(&abs) {
                    let entry = entry.map_err(|e| NetError::InvalidPath(e.to_string()))?;
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let file_path = entry.path();
                    let rel = file_path
                        .strip_prefix(&abs)
                        .map_err(|e| NetError::InvalidPath(e.to_string()))?;
                    let rel_slash = path_to_slash(rel);
                    let col_name = format!("{root_name}/{rel_slash}");
                    let file_meta = tokio::fs::metadata(file_path).await?;

                    let tag = self
                        .store
                        .blobs()
                        .add_path(file_path)
                        .await
                        .map_err(|e| NetError::Iroh(format!("add_path failed: {e}")))?;
                    total_bytes += file_meta.len();
                    file_count += 1;
                    named_entries.push((col_name, tag.hash));
                    temp_tags.push(tag);
                }
            }
        }

        if named_entries.is_empty() {
            return Err(NetError::InvalidPath(
                "target directory contains no files".into(),
            ));
        }

        let collection = Collection::from_iter(named_entries);
        let col_tag = collection
            .store(&self.store)
            .await
            .map_err(|e| NetError::Iroh(format!("failed to store collection: {e}")))?;

        // Persist a permanent tag so GC will not reap the seeded blobs while active.
        self.store
            .tags()
            .create(col_tag.hash_and_format())
            .await
            .map_err(|e| NetError::Iroh(format!("failed to pin collection tag: {e}")))?;

        drop(temp_tags);

        let addr = self.router.endpoint().addr();
        let ticket = BlobTicket::new(addr, col_tag.hash(), col_tag.format());
        let hash_str = col_tag.hash().to_string();

        debug!(%hash_str, file_count, total_bytes, "seeded collection ready");

        Ok(SeededContent {
            blob_ticket: ticket.to_string(),
            hash: hash_str,
            name: display_name,
            total_bytes,
            file_count,
            is_dir,
        })
    }

    /// Authorize with the peer over `lightning/ctrl/1` (which issues a short-lived data-layer
    /// lease on the sender) and download + verify + export the collection via `iroh-blobs`.
    pub async fn download_share(
        &self,
        share_id: uuid::Uuid,
        blob_ticket_str: &str,
        password: Option<String>,
        dest_dir: &Path,
    ) -> Result<DownloadedContent, NetError> {
        let ticket: BlobTicket = blob_ticket_str
            .parse()
            .map_err(|e| NetError::InvalidTicket(format!("{e}")))?;
        let target_addr = ticket.addr().clone();

        // Step 1: Authorize against sender's SharePolicy via control ALPN.
        let auth_reply = send_control_request(
            self.router.endpoint(),
            target_addr.clone(),
            &ControlMessage::AuthorizeShare { share_id, password },
        )
        .await
        .map_err(|e| NetError::Iroh(format!("control auth failed: {e}")))?;

        match auth_reply {
            ControlMessage::AuthorizeResponse { allowed: true, .. } => {}
            ControlMessage::AuthorizeResponse {
                allowed: false,
                reason,
                ..
            } => {
                return Err(NetError::Unauthorized(
                    reason.unwrap_or_else(|| "denied by sender".into()),
                ));
            }
            _ => {
                return Err(NetError::Unauthorized("invalid auth response".into()));
            }
        }

        // Step 2: Connect via iroh-blobs ALPN (enforced by sender's DataAccessAuthorizer).
        let conn = self
            .router
            .endpoint()
            .connect(target_addr, iroh_blobs::ALPN)
            .await
            .map_err(|e| NetError::Iroh(format!("connect blobs failed: {e}")))?;

        let (channel, rtt_ms) = classify_connection(&conn);
        let req = HashAndFormat::new(ticket.hash(), ticket.format());
        let stats = self
            .store
            .remote()
            .fetch(conn, req)
            .await
            .map_err(|e| NetError::Iroh(format!("blob fetch failed: {e}")))?;

        // Step 3: Load Collection and safely export all files into dest_dir.
        tokio::fs::create_dir_all(dest_dir).await?;
        let collection = Collection::load(ticket.hash(), &self.store)
            .await
            .map_err(|e| NetError::Iroh(format!("failed to load collection: {e}")))?;

        let mut exported_paths = Vec::new();
        for (name, hash) in collection.iter() {
            let safe_rel = sanitize_relative_path(name)?;
            let out_path = dest_dir.join(&safe_rel);
            if let Some(parent) = out_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let abs_out = std::path::absolute(&out_path)?;
            self.store
                .blobs()
                .export(*hash, &abs_out)
                .await
                .map_err(|e| NetError::Iroh(format!("export failed for {name}: {e}")))?;
            exported_paths.push(out_path);
        }

        Ok(DownloadedContent {
            exported_paths,
            total_bytes: stats.payload_bytes_read,
            channel,
            rtt_ms,
        })
    }

    pub async fn send_control(
        &self,
        target: EndpointAddr,
        msg: &ControlMessage,
    ) -> Result<ControlMessage, NetError> {
        send_control_request(self.router.endpoint(), target, msg)
            .await
            .map_err(NetError::Other)
    }

    /// Send a control message to a peer known only by its NodeID (resolved via address lookup).
    pub async fn send_control_to_node(
        &self,
        node_id: &str,
        msg: &ControlMessage,
    ) -> Result<ControlMessage, NetError> {
        self.send_control(addr_for_node(node_id)?, msg).await
    }

    /// Check that a peer is reachable and how: LAN, direct over the internet, or via relay.
    pub async fn ping_node(
        &self,
        node_id: &str,
        timeout: std::time::Duration,
    ) -> Result<(ChannelKind, Option<u32>), NetError> {
        let target = addr_for_node(node_id)?;
        tokio::time::timeout(timeout, ping_peer(self.router.endpoint(), target))
            .await
            .map_err(|_| NetError::Iroh("ping timed out".into()))?
            .map_err(NetError::Other)
    }

    /// Gracefully close the iroh endpoint and all protocol handlers. The iroh-blobs handler
    /// also shuts down the blob store, so the next start sees a clean shutdown.
    /// Idempotent: calling it again after shutdown is a no-op.
    pub async fn shutdown(&self) -> Result<(), NetError> {
        if self.router.is_shutdown() {
            return Ok(());
        }
        let res = self
            .router
            .shutdown()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()));
        self._auth_task.abort();
        res
    }
}

fn addr_for_node(node_id: &str) -> Result<EndpointAddr, NetError> {
    let id: iroh::EndpointId = node_id
        .parse()
        .map_err(|e| NetError::InvalidTicket(format!("invalid node id: {e}")))?;
    Ok(EndpointAddr::from(id))
}

/// The NodeID a blob ticket would make us download from.
pub fn blob_ticket_node_id(blob_ticket_str: &str) -> Result<String, NetError> {
    let ticket: BlobTicket = blob_ticket_str
        .parse()
        .map_err(|e| NetError::InvalidTicket(format!("{e}")))?;
    Ok(ticket.addr().id.to_string())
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
        if is_local_ip(sock_addr.ip()) {
            return (ChannelKind::LanDirect, rtt_ms);
        }
        return (ChannelKind::P2pDirect, rtt_ms);
    }

    (ChannelKind::Unknown, rtt_ms)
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

pub fn load_or_create_secret_key(path: &Path) -> Result<SecretKey, NetError> {
    if path.exists() {
        let bytes = std::fs::read(path)?;
        if bytes.len() == 32 {
            let arr: [u8; 32] = bytes.try_into().unwrap();
            return Ok(SecretKey::from_bytes(&arr));
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let key = SecretKey::generate();
    std::fs::write(path, key.to_bytes())?;
    Ok(key)
}

fn path_to_slash(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn sanitize_relative_path(raw: &str) -> Result<PathBuf, NetError> {
    let mut clean = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(p) => clean.push(p),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(NetError::InvalidPath(format!(
                    "rejected unsafe relative path: {raw}"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(NetError::InvalidPath("empty path in collection".into()));
    }
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{BoxFuture, NoopControlDelegate};
    use lightning_proto::ClipboardItem;
    use std::sync::atomic::{AtomicU32, Ordering};
    use tempfile::tempdir;
    use uuid::Uuid;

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
        ) -> BoxFuture<'a, ControlMessage> {
            Box::pin(async move {
                if password.as_deref() != Some(self.expected_password.as_str()) {
                    return ControlMessage::AuthorizeResponse {
                        allowed: false,
                        reason: Some("wrong password".into()),
                        remaining_downloads: None,
                    };
                }
                let prev = self.downloads.fetch_add(1, Ordering::SeqCst);
                if prev >= self.max_downloads {
                    return ControlMessage::AuthorizeResponse {
                        allowed: false,
                        reason: Some("download limit exceeded".into()),
                        remaining_downloads: Some(0),
                    };
                }
                if let Some(h) = self.share_hashes.lock().unwrap().get(&share_id) {
                    self.authorizer
                        .grant_lease_str(&remote_node_id, h, Duration::from_secs(60));
                }
                ControlMessage::AuthorizeResponse {
                    allowed: true,
                    reason: None,
                    remaining_downloads: Some(self.max_downloads - prev - 1),
                }
            })
        }

        fn on_clipboard_push<'a>(
            &'a self,
            _remote_node_id: String,
            _item: ClipboardItem,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async { true })
        }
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

        let sender = P2pNode::start(
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            policy.clone(),
            authorizer.clone(),
        )
        .await
        .expect("start sender");

        let receiver = P2pNode::start(
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            Arc::new(NoopControlDelegate),
            DataAccessAuthorizer::new(),
        )
        .await
        .expect("start receiver");

        lookup.add_endpoint_info(sender.endpoint_addr());
        lookup.add_endpoint_info(receiver.endpoint_addr());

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
        let direct_bypass = async {
            let conn = receiver
                .endpoint()
                .connect(ticket_a.addr().clone(), iroh_blobs::ALPN)
                .await?;
            receiver
                .store
                .remote()
                .fetch(conn, HashAndFormat::new(ticket_a.hash(), ticket_a.format()))
                .await
                .map_err(anyhow::Error::from)
        }
        .await;
        assert!(
            direct_bypass.is_err(),
            "unauthorized direct iroh-blobs fetch must be rejected at data layer"
        );

        let out_dir = tempdir().unwrap();

        // Wrong password rejected
        let err = receiver
            .download_share(
                share_a_id,
                &seeded_a.blob_ticket,
                Some("nope".into()),
                out_dir.path(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::Unauthorized(_)));

        // Correct password grants data-layer lease for Share A ONLY and succeeds
        let res = receiver
            .download_share(
                share_a_id,
                &seeded_a.blob_ticket,
                Some("secret".into()),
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
        let cross_share_bypass = async {
            let conn = receiver
                .endpoint()
                .connect(ticket_b.addr().clone(), iroh_blobs::ALPN)
                .await?;
            receiver
                .store
                .remote()
                .fetch(conn, HashAndFormat::new(ticket_b.hash(), ticket_b.format()))
                .await
                .map_err(anyhow::Error::from)
        }
        .await;
        assert!(
            cross_share_bypass.is_err(),
            "peer with lease for Share A must NOT be able to fetch Share B"
        );

        // Second download rejected by max_downloads=1
        let out_dir2 = tempdir().unwrap();
        let err2 = receiver
            .download_share(
                share_a_id,
                &seeded_a.blob_ticket,
                Some("secret".into()),
                out_dir2.path(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err2, NetError::Unauthorized(_)));

        sender.shutdown().await.unwrap();
        receiver.shutdown().await.unwrap();
    }
}
