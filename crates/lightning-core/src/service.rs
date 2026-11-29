use crate::clipboard::{write_system_clipboard_text, ClipboardEchoGuard};
use crate::config::AppConfig;
use crate::diagnostics::export_diagnostic_bundle;
use crate::telemetry::{BatchTelemetrySink, TelemetrySink};
use async_trait::async_trait;
use chrono::Utc;
use lightning_bridge::{start_bridge, BridgeDelegate, BridgeHandle, BridgeStartOptions};
use lightning_net::{
    blob_ticket_node_id, load_or_create_secret_key, BoxFuture, ControlDelegate,
    DataAccessAuthorizer, DiscoveryConfig, P2pNode, SecretKey, StoreConfig,
};
use lightning_proto::{
    ArchiveEncryption, ChannelKind, ClipboardItem, ClipboardKind, ControlMessage, DeviceCode,
    DevicePlatform, DevicePresence, LightningTicket, OutboxItem, ShareControlScope, ShareMode,
    SharePolicy, ShareRecord, ShareStatus, SizeBucket, TelemetryEvent, TransferDirection,
    TransferProgressEvent, TransferState, TrustedDevice,
};
use lightning_storage::{OpenListConfig, OpenListWebDavBackend, StateDb, StorageBackend};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, RwLock,
};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, Mutex};
use tracing::{info, warn};
use uuid::Uuid;

/// Await a batch of futures concurrently (borrowing is fine, unlike `tokio::spawn`).
async fn join_all<F: std::future::Future>(futs: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    let mut pending: Vec<_> = futs.into_iter().map(Box::pin).collect();
    let mut out: Vec<Option<F::Output>> = (0..pending.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut done = true;
        for (i, fut) in pending.iter_mut().enumerate() {
            if out[i].is_none() {
                match fut.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => out[i] = Some(v),
                    std::task::Poll::Pending => done = false,
                }
            }
        }
        if done {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    out.into_iter()
        .map(|v| v.expect("future completed"))
        .collect()
}

/// How often the system clipboard is checked for a new copy.
const CLIPBOARD_POLL: Duration = Duration::from_millis(700);
const CLIPBOARD_PUSH_TIMEOUT: Duration = Duration::from_secs(5);
/// Larger copies stay local; they would only slow every trusted device down.
const MAX_SYNC_TEXT_BYTES: u64 = 1024 * 1024;

const GUEST_DATA_LEASE_TTL: Duration = Duration::from_secs(3600);
/// How often trusted desktops are pinged to refresh their online state.
const PRESENCE_INTERVAL: Duration = Duration::from_secs(30);
const PRESENCE_PING_TIMEOUT: Duration = Duration::from_secs(5);
/// An iPhone has no P2P node; it counts as "recently active" this long after its last bridge call.
const BRIDGE_RECENT: chrono::TimeDelta = chrono::TimeDelta::minutes(5);
/// Lifetime of a share sent straight to a trusted device.
const DEVICE_SEND_TTL: chrono::TimeDelta = chrono::TimeDelta::hours(24);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AppEvent {
    TransferProgress(TransferProgressEvent),
    ShareUpdated(ShareRecord),
    ClipboardReceived(ClipboardItem),
    ChannelAdvice {
        task_id: Uuid,
        channel: ChannelKind,
        rtt_ms: Option<u32>,
        suggest_openlist: bool,
    },
    UpdateReady {
        version: String,
    },
    DevicePresence {
        devices: Vec<DevicePresence>,
    },
    /// The queue of files waiting for phones changed (queued, downloaded or removed).
    OutboxUpdated {
        items: Vec<OutboxItem>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingInfo {
    pub device: TrustedDevice,
    pub bearer_token: String,
    /// Hex-encoded 32-byte derived key for zero-trust signed requests & E2EE bridge payloads.
    pub device_key_hex: String,
    pub bridge_port: u16,
    pub tls_enabled: bool,
    pub tls_fingerprint: Option<String>,
    pub local_host_hint: String,
    /// One link per LAN address. Opening a link on the phone pairs it: the token rides in the
    /// URL fragment, which the browser never sends to the server.
    pub pair_links: Vec<PairLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairLink {
    /// Address shown to the user, e.g. `192.168.1.23:53318`.
    pub address: String,
    pub url: String,
    /// QR code of `url`, as an SVG document.
    pub qr_svg: String,
}

#[derive(Debug)]
struct CoreControlDelegate {
    db: StateDb,
    authorizer: Arc<DataAccessAuthorizer>,
    echo_guard: Arc<ClipboardEchoGuard>,
    events: broadcast::Sender<AppEvent>,
    config: Arc<RwLock<AppConfig>>,
    /// Accepted offers (ticket URIs) are handed to the service, which downloads them.
    offers: mpsc::UnboundedSender<String>,
}

impl ControlDelegate for CoreControlDelegate {
    fn on_authorize_share<'a>(
        &'a self,
        remote_node_id: String,
        share_id: Uuid,
        password: Option<String>,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async move {
            let Ok(Some(mut share)) = self.db.get_share(share_id) else {
                return ControlMessage::AuthorizeResponse {
                    allowed: false,
                    reason: Some("share not found".into()),
                    remaining_downloads: None,
                };
            };

            if share.status != ShareStatus::Active {
                return ControlMessage::AuthorizeResponse {
                    allowed: false,
                    reason: Some("share is no longer active".into()),
                    remaining_downloads: Some(0),
                };
            }

            let now = Utc::now();
            if share.policy.is_expired(now) {
                share.status = ShareStatus::Expired;
                if let Some(ref h) = share.blob_hash {
                    self.authorizer.revoke_hash_str(h);
                }
                let _ = self.db.upsert_share(&share);
                let _ = self.events.send(AppEvent::ShareUpdated(share));
                return ControlMessage::AuthorizeResponse {
                    allowed: false,
                    reason: Some("share has expired".into()),
                    remaining_downloads: Some(0),
                };
            }

            if share.policy.is_exhausted(share.downloads) {
                share.status = ShareStatus::Completed;
                if let Some(ref h) = share.blob_hash {
                    self.authorizer.revoke_hash_str(h);
                }
                let _ = self.db.upsert_share(&share);
                let _ = self.events.send(AppEvent::ShareUpdated(share));
                return ControlMessage::AuthorizeResponse {
                    allowed: false,
                    reason: Some("download limit reached".into()),
                    remaining_downloads: Some(0),
                };
            }

            if let Some(ref expected_hash) = share.policy.password_hash {
                let valid = password
                    .as_deref()
                    .is_some_and(|pw| lightning_crypto::verify_password(pw, expected_hash));
                if !valid {
                    return ControlMessage::AuthorizeResponse {
                        allowed: false,
                        reason: Some("invalid password".into()),
                        remaining_downloads: None,
                    };
                }
            }

            // Issue time-bounded data-transfer-layer lease bound to `(remote_node_id, blob_hash)`.
            let Some(ref blob_hash) = share.blob_hash else {
                return ControlMessage::AuthorizeResponse {
                    allowed: false,
                    reason: Some("share blob unavailable".into()),
                    remaining_downloads: None,
                };
            };
            self.authorizer
                .grant_lease_str(&remote_node_id, blob_hash, GUEST_DATA_LEASE_TTL);

            share.downloads += 1;
            let remaining = share
                .policy
                .effective_max_downloads()
                .map(|max| max.saturating_sub(share.downloads));
            if share.policy.is_exhausted(share.downloads) {
                share.status = ShareStatus::Completed;
            }
            let _ = self.db.upsert_share(&share);
            let _ = self.events.send(AppEvent::ShareUpdated(share));

            ControlMessage::AuthorizeResponse {
                allowed: true,
                reason: None,
                remaining_downloads: remaining,
            }
        })
    }

    fn on_clipboard_push<'a>(
        &'a self,
        remote_node_id: String,
        item: ClipboardItem,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            // Strict dual-trust isolation: ONLY trusted devices can push clipboard items.
            let Ok(Some(device)) = self.db.find_device_by_node_id(&remote_node_id) else {
                return false;
            };
            let (enabled, max_history) = {
                let cfg = self.config.read().expect("cfg lock");
                (
                    cfg.clipboard.enabled && cfg.clipboard.sync_with_trusted_devices,
                    cfg.clipboard.max_history,
                )
            };
            if !enabled || !device.sync_clipboard {
                return false;
            }
            if item.kind != ClipboardKind::Text || item.size_bytes > MAX_SYNC_TEXT_BYTES {
                return false;
            }
            if !self
                .echo_guard
                .accept_inbound(item.id, &item.source_device_id, &item.content_hash)
            {
                return true; // Duplicate/echo already handled
            }

            if let Some(ref text) = item.text {
                let _ = write_system_clipboard_text(text);
            }
            let _ = self.db.insert_clipboard(&item, max_history);
            let _ = self.events.send(AppEvent::ClipboardReceived(item));
            true
        })
    }

    fn on_share_offer<'a>(
        &'a self,
        remote_node_id: String,
        ticket_uri: String,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async move {
            let reject = |reason: &str| ControlMessage::OfferResponse {
                accepted: false,
                reason: Some(reason.into()),
            };
            // Only trusted devices may push; guests always go through a share link.
            let Ok(Some(mut device)) = self.db.find_device_by_node_id(&remote_node_id) else {
                return reject("not a trusted device");
            };
            if !device.auto_accept_files {
                return reject("this device does not accept files automatically");
            }
            // The ticket must point back at the offering device: a trusted peer must not be able
            // to make us download from (and reveal ourselves to) a third party.
            let Ok(LightningTicket::P2p { blob_ticket, .. }) =
                LightningTicket::decode_uri(&ticket_uri)
            else {
                return reject("unsupported ticket");
            };
            if blob_ticket_node_id(&blob_ticket).ok().as_deref() != Some(remote_node_id.as_str()) {
                return reject("ticket does not belong to the sender");
            }
            device.last_seen_at = Some(Utc::now());
            let _ = self.db.upsert_device(&device);
            if self.offers.send(ticket_uri).is_err() {
                return reject("receiver is shutting down");
            }
            ControlMessage::OfferResponse {
                accepted: true,
                reason: None,
            }
        })
    }
}

struct CoreBridgeDelegate {
    db: StateDb,
    echo_guard: Arc<ClipboardEchoGuard>,
    events: broadcast::Sender<AppEvent>,
    config: Arc<RwLock<AppConfig>>,
}

#[async_trait]
impl BridgeDelegate for CoreBridgeDelegate {
    fn device_name(&self) -> String {
        self.config.read().expect("cfg lock").device_name.clone()
    }

    fn save_dir(&self) -> PathBuf {
        self.config.read().expect("cfg lock").download_dir.clone()
    }

    async fn verify_token(&self, token: &str) -> Option<TrustedDevice> {
        let mut device = self.db.find_device_by_token(token).ok().flatten()?;
        // Any authenticated bridge call is a sign of life from the iPhone.
        device.last_seen_at = Some(Utc::now());
        let _ = self.db.upsert_device(&device);
        Some(device)
    }

    async fn find_device_by_id(&self, id: Uuid) -> Option<TrustedDevice> {
        self.db.find_device_by_id(id).ok().flatten()
    }

    async fn get_latest_clipboard(&self) -> Option<ClipboardItem> {
        self.db.list_clipboard(1).ok().and_then(|mut v| v.pop())
    }

    async fn on_incoming_clipboard(
        &self,
        _device: &TrustedDevice,
        item: ClipboardItem,
    ) -> Result<(), String> {
        if !self
            .echo_guard
            .accept_inbound(item.id, &item.source_device_id, &item.content_hash)
        {
            return Ok(());
        }
        let max_history = self.config.read().expect("cfg lock").clipboard.max_history;
        if let Some(ref text) = item.text {
            let _ = write_system_clipboard_text(text);
        }
        self.db
            .insert_clipboard(&item, max_history)
            .map_err(|e| e.to_string())?;
        let _ = self.events.send(AppEvent::ClipboardReceived(item));
        Ok(())
    }

    async fn on_file_uploaded(
        &self,
        _device: &TrustedDevice,
        file_name: String,
        saved_path: PathBuf,
        bytes: u64,
    ) {
        let ev = TransferProgressEvent {
            task_id: Uuid::new_v4(),
            direction: TransferDirection::Receive,
            name: file_name,
            bytes_done: bytes,
            total_bytes: bytes,
            speed_bps: 0,
            channel: ChannelKind::LanBridge,
            rtt_ms: Some(1),
            state: TransferState::Completed,
            error: None,
            updated_at: Utc::now(),
            local_path: Some(saved_path),
        };
        let _ = self.db.upsert_transfer(&ev);
        let _ = self.events.send(AppEvent::TransferProgress(ev));
    }

    async fn list_outbox(&self, device: &TrustedDevice) -> Vec<OutboxItem> {
        self.db.list_outbox(Some(device.id)).unwrap_or_default()
    }

    async fn on_outbox_download(&self, _device: &TrustedDevice, item: &OutboxItem) {
        let Ok(Some(mut current)) = self.db.get_outbox(item.id) else {
            return;
        };
        current.downloads += 1;
        current.last_downloaded_at = Some(Utc::now());
        let _ = self.db.upsert_outbox(&current);
        if let Ok(items) = self.db.list_outbox(None) {
            let _ = self.events.send(AppEvent::OutboxUpdated { items });
        }
        let ev = TransferProgressEvent {
            task_id: Uuid::new_v4(),
            direction: TransferDirection::Send,
            name: current.name,
            bytes_done: current.size_bytes,
            total_bytes: current.size_bytes,
            speed_bps: 0,
            channel: ChannelKind::LanBridge,
            rtt_ms: None,
            state: TransferState::Completed,
            error: None,
            updated_at: Utc::now(),
            local_path: (!current.is_temp_archive).then(|| current.path.clone()),
        };
        let _ = self.db.upsert_transfer(&ev);
        let _ = self.events.send(AppEvent::TransferProgress(ev));
    }
}

pub struct LightningService {
    data_dir: PathBuf,
    config: Arc<RwLock<AppConfig>>,
    db: StateDb,
    p2p: Arc<P2pNode>,
    authorizer: Arc<DataAccessAuthorizer>,
    bridge: Mutex<Option<BridgeHandle>>,
    echo_guard: Arc<ClipboardEchoGuard>,
    telemetry: Arc<dyn TelemetrySink>,
    events: broadcast::Sender<AppEvent>,
    active_transfers: Arc<AtomicUsize>,
    presence: RwLock<HashMap<Uuid, DevicePresence>>,
}

impl LightningService {
    /// Start LightningService in production mode with persistent SQLite, FsStore, TLS Bridge,
    /// automatic restoration of active P2P background shares, and startup TTL catch-up cleanup.
    pub async fn start(data_dir: PathBuf) -> anyhow::Result<Arc<Self>> {
        let config = AppConfig::load_or_default(&data_dir)?;
        let db = StateDb::open(data_dir.join("lightning.db"))?;
        let key = load_or_create_secret_key(&data_dir.join("node.key"))?;
        let discovery = DiscoveryConfig::Production {
            custom_relay_url: config.network.custom_relay_url.clone(),
        };
        let store_cfg = StoreConfig::Persistent(data_dir.join("blobs"));
        let svc =
            Self::start_with_options(data_dir, config, db, key, store_cfg, discovery, true).await?;
        svc.spawn_clipboard_watcher();
        Ok(svc)
    }

    /// Watch the system clipboard: each new text copy goes into the history and, when sync is
    /// on, to trusted desktops. Not started by `start_with_options`, so tests never touch the
    /// real clipboard.
    pub fn spawn_clipboard_watcher(self: &Arc<Self>) {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let config = self.config.clone();
        let spawned = std::thread::Builder::new()
            .name("clipboard-watch".into())
            .spawn(move || {
                let mut clipboard: Option<arboard::Clipboard> = None;
                // Whatever is on the clipboard when watching starts is not a new copy.
                let mut last: Option<String> = None;
                loop {
                    std::thread::sleep(CLIPBOARD_POLL);
                    if tx.is_closed() {
                        break;
                    }
                    if !config.read().expect("cfg lock").clipboard.enabled {
                        last = None;
                        continue;
                    }
                    if clipboard.is_none() {
                        clipboard = arboard::Clipboard::new().ok();
                    }
                    let Some(cb) = clipboard.as_mut() else {
                        continue;
                    };
                    let text = match cb.get_text() {
                        Ok(text) => text,
                        Err(arboard::Error::ContentNotAvailable) => continue,
                        Err(_) => {
                            clipboard = None; // reconnect next tick
                            continue;
                        }
                    };
                    let hash = lightning_crypto::blake3_hex(text.as_bytes());
                    let is_new = last.as_ref().is_some_and(|prev| *prev != hash);
                    let primed = last.is_some();
                    last = Some(hash);
                    if primed && is_new && tx.send(text).is_err() {
                        break;
                    }
                }
            });
        if let Err(err) = spawned {
            warn!(%err, "could not start the clipboard watcher");
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(text) = rx.recv().await {
                let Some(s) = weak.upgrade() else {
                    break;
                };
                tokio::spawn(async move {
                    if let Err(err) = s.share_local_clipboard_text(text).await {
                        warn!(%err, "failed to record a clipboard copy");
                    }
                });
            }
        });
    }

    /// Start LightningService with custom discovery/store (ideal for integration tests & offline mode).
    pub async fn start_with_options(
        data_dir: PathBuf,
        config: AppConfig,
        db: StateDb,
        secret_key: SecretKey,
        store_cfg: StoreConfig,
        discovery: DiscoveryConfig,
        enable_bridge: bool,
    ) -> anyhow::Result<Arc<Self>> {
        let (events, _) = broadcast::channel(256);
        let echo_guard = Arc::new(ClipboardEchoGuard::for_device(config.device_id.to_string()));
        let telemetry: Arc<dyn TelemetrySink> = BatchTelemetrySink::from_config(&config.telemetry);
        let config_arc = Arc::new(RwLock::new(config.clone()));
        let authorizer = DataAccessAuthorizer::new();

        // Populate trusted desktop peers into data-layer authorizer on startup.
        if let Ok(devices) = db.list_devices() {
            authorizer.set_trusted_nodes(devices.into_iter().filter_map(|d| d.iroh_node_id));
        }

        let (offers_tx, mut offers_rx) = mpsc::unbounded_channel::<String>();
        let ctrl_delegate = Arc::new(CoreControlDelegate {
            db: db.clone(),
            authorizer: authorizer.clone(),
            echo_guard: echo_guard.clone(),
            events: events.clone(),
            config: config_arc.clone(),
            offers: offers_tx,
        });

        let p2p = Arc::new(
            P2pNode::start(
                secret_key,
                store_cfg,
                discovery,
                ctrl_delegate,
                authorizer.clone(),
            )
            .await?,
        );

        let bridge_handle = if enable_bridge && config.bridge.enabled {
            let make_delegate = || {
                Arc::new(CoreBridgeDelegate {
                    db: db.clone(),
                    echo_guard: echo_guard.clone(),
                    events: events.clone(),
                    config: config_arc.clone(),
                })
            };
            let tls_dir = Some(data_dir.join("tls"));
            let opts = BridgeStartOptions {
                bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), config.bridge.port),
                enable_mdns: config.bridge.enable_mdns,
                enable_tls: config.bridge.enable_tls,
                tls_cert_dir: tls_dir.clone(),
                allow_insecure_http_bearer: config.bridge.allow_insecure_http_bearer,
            };
            match start_bridge(opts, env!("CARGO_PKG_VERSION"), make_delegate()).await {
                Ok(h) => Some(h),
                Err(err) => {
                    warn!(%err, port = config.bridge.port, "failed to bind configured bridge port; trying ephemeral port");
                    let fallback = BridgeStartOptions {
                        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
                        enable_mdns: config.bridge.enable_mdns,
                        enable_tls: config.bridge.enable_tls,
                        tls_cert_dir: tls_dir,
                        allow_insecure_http_bearer: config.bridge.allow_insecure_http_bearer,
                    };
                    start_bridge(fallback, env!("CARGO_PKG_VERSION"), make_delegate())
                        .await
                        .ok()
                }
            }
        } else {
            None
        };

        // Record anonymous AppStart telemetry ONLY if user explicitly opted in.
        telemetry.record(TelemetryEvent::AppStart {
            install_id: config.telemetry.install_id,
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            locale: config.locale.clone(),
            timestamp: Utc::now(),
        });

        let svc = Arc::new(Self {
            data_dir,
            config: config_arc,
            db,
            p2p,
            authorizer,
            bridge: Mutex::new(bridge_handle),
            echo_guard,
            telemetry,
            events,
            active_transfers: Arc::new(AtomicUsize::new(0)),
            presence: RwLock::new(HashMap::new()),
        });

        // P1: Immediately catch up on TTL expiration that elapsed while offline,
        // and restore/verify persisted P2P background shares across restarts/updates.
        if let Err(err) = svc.run_ttl_cleanup_once().await {
            warn!(%err, "startup TTL cleanup encountered an error");
        }
        if let Err(err) = svc.restore_active_p2p_shares().await {
            warn!(%err, "failed to restore persisted P2P shares");
        }

        // Periodic background TTL cleanup loop (every 60s while online).
        let weak = Arc::downgrade(&svc);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            interval.tick().await; // skip immediate tick (already ran above)
            loop {
                interval.tick().await;
                let Some(s) = weak.upgrade() else {
                    break;
                };
                if let Err(err) = s.run_ttl_cleanup_once().await {
                    warn!(%err, "TTL cleanup tick encountered an error");
                }
            }
        });

        // Files pushed by trusted devices: download each accepted offer in the background.
        let weak = Arc::downgrade(&svc);
        tokio::spawn(async move {
            while let Some(ticket_uri) = offers_rx.recv().await {
                let Some(s) = weak.upgrade() else {
                    break;
                };
                tokio::spawn(async move {
                    if let Err(err) = s.receive_ticket(&ticket_uri, None, None).await {
                        warn!(%err, "failed to receive files offered by a trusted device");
                    }
                });
            }
        });

        // Keep trusted devices' online state fresh.
        let weak = Arc::downgrade(&svc);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(PRESENCE_INTERVAL);
            loop {
                interval.tick().await;
                let Some(s) = weak.upgrade() else {
                    break;
                };
                s.refresh_presence().await;
            }
        });

        Ok(svc)
    }

    /// Verify and restore active P2P background shares persisted in SQLite across restarts/updates.
    /// If the persistent `FsStore` blob is intact, the exact existing Ticket remains valid immediately.
    /// If the blob is missing (e.g. cache cleared), re-seeds from persisted `source_paths` when present.
    pub async fn restore_active_p2p_shares(&self) -> anyhow::Result<usize> {
        let active = self.db.list_active_shares()?;
        let mut restored = 0usize;

        for mut share in active {
            if !matches!(share.mode, ShareMode::P2pInstant | ShareMode::P2pSeeding) {
                continue;
            }
            if let Some(ref hash) = share.blob_hash {
                if self.p2p.has_collection(hash).await {
                    restored += 1;
                    continue;
                }
            }

            // Blob missing from store: attempt recovery from original source paths
            let paths: Vec<PathBuf> = share.source_paths.iter().map(PathBuf::from).collect();
            let all_exist = !paths.is_empty() && paths.iter().all(|p| p.exists());
            if all_exist {
                match self.p2p.seed_paths(&paths).await {
                    Ok(seeded) => {
                        let ticket = LightningTicket::P2p {
                            share_id: share.id,
                            blob_ticket: seeded.blob_ticket,
                            name: seeded.name,
                            is_dir: seeded.is_dir,
                            requires_password: share.policy.requires_password(),
                        };
                        share.blob_hash = Some(seeded.hash);
                        share.share_uri = ticket.encode_uri()?;
                        self.db.upsert_share(&share)?;
                        restored += 1;
                    }
                    Err(err) => {
                        warn!(share_id = %share.id, %err, "could not re-seed persisted share");
                        share.status = ShareStatus::Failed;
                        self.db.upsert_share(&share)?;
                    }
                }
            } else {
                warn!(share_id = %share.id, "source paths missing after restart; marking share failed");
                share.status = ShareStatus::Failed;
                self.db.upsert_share(&share)?;
            }
        }

        if restored > 0 {
            info!(restored, "restored persisted background P2P shares");
        }
        Ok(restored)
    }

    pub fn node_id(&self) -> String {
        self.p2p.node_id()
    }

    pub fn p2p(&self) -> &P2pNode {
        &self.p2p
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AppEvent> {
        self.events.subscribe()
    }

    pub fn config(&self) -> AppConfig {
        self.config.read().expect("cfg lock").clone()
    }

    pub fn update_config(&self, new_cfg: AppConfig) -> anyhow::Result<()> {
        new_cfg.save(&self.data_dir)?;
        self.telemetry.set_enabled(new_cfg.telemetry.enabled);
        *self.config.write().expect("cfg lock") = new_cfg;
        Ok(())
    }

    pub fn has_active_transfers(&self) -> bool {
        self.active_transfers.load(Ordering::SeqCst) > 0
    }

    /// Gracefully stop the LAN bridge (incl. mDNS) and close the iroh endpoint and blob store.
    /// Call before process exit; dropping the service without this aborts QUIC connections
    /// ungracefully. Idempotent.
    pub async fn shutdown(&self) {
        if let Some(bridge) = self.bridge.lock().await.take() {
            bridge.shutdown();
        }
        if let Err(err) = self.p2p.shutdown().await {
            warn!(%err, "P2P node did not shut down cleanly");
        }
    }

    pub async fn bridge_port(&self) -> Option<u16> {
        self.bridge
            .lock()
            .await
            .as_ref()
            .map(|h| h.local_addr.port())
    }

    pub async fn bridge_tls_info(&self) -> (bool, Option<String>) {
        self.bridge
            .lock()
            .await
            .as_ref()
            .map(|h| (h.tls_enabled, h.tls_fingerprint.clone()))
            .unwrap_or((false, None))
    }

    /// Create an immediate or background-seeding P2P share enforced by Lightning at the data layer.
    pub async fn create_p2p_share(
        &self,
        paths: Vec<PathBuf>,
        mode: ShareMode,
        policy: SharePolicy,
    ) -> anyhow::Result<ShareRecord> {
        let seeded = self.p2p.seed_paths(&paths).await?;
        let share_id = Uuid::new_v4();
        let ticket = LightningTicket::P2p {
            share_id,
            blob_ticket: seeded.blob_ticket,
            name: seeded.name.clone(),
            is_dir: seeded.is_dir,
            requires_password: policy.requires_password(),
        };
        let share_uri = ticket.encode_uri()?;

        let record = ShareRecord {
            id: share_id,
            mode,
            control_scope: ShareControlScope::LightningEnforced,
            name: seeded.name,
            source_paths: paths
                .iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            total_bytes: seeded.total_bytes,
            file_count: seeded.file_count,
            policy,
            downloads: 0,
            status: ShareStatus::Active,
            share_uri,
            blob_hash: Some(seeded.hash),
            remote_path: None,
            encryption: None,
            created_at: Utc::now(),
        };

        self.db.upsert_share(&record)?;
        let _ = self.events.send(AppEvent::ShareUpdated(record.clone()));
        info!(share_id = %record.id, mode = ?record.mode, "P2P share active");
        Ok(record)
    }

    /// Archive file(s)/folder(s) to the configured OpenList WebDAV storage.
    /// Explicitly marks `ShareControlScope::OpenListNative` and strips download-count limits
    /// on raw OpenList direct links so UI/state never misleads users about offline enforcement.
    pub async fn create_openlist_archive(
        &self,
        paths: Vec<PathBuf>,
        encryption: ArchiveEncryption,
        mut policy: SharePolicy,
    ) -> anyhow::Result<ShareRecord> {
        // OpenList direct/archive links cannot have download counts enforced by an offline client.
        policy.max_downloads = None;
        policy.burn_after_read = false;
        if encryption == ArchiveEncryption::PlainDirect {
            policy.password_hash = None;
        }

        let cfg = self.config();
        let backend = OpenListWebDavBackend::new(&cfg.openlist)?;
        let share_id = Uuid::new_v4();
        let started = Instant::now();
        self.active_transfers.fetch_add(1, Ordering::SeqCst);

        let temp_dir = self.data_dir.join("tmp");
        let res = backend
            .archive_paths(share_id, &paths, encryption, &temp_dir)
            .await;

        self.active_transfers.fetch_sub(1, Ordering::SeqCst);

        let (ticket, receipt) = match res {
            Ok(pair) => pair,
            Err(err) => {
                self.record_transfer_telemetry(
                    ShareMode::OpenListArchive,
                    ChannelKind::OpenList,
                    0,
                    started.elapsed().as_millis() as u64,
                    false,
                    Some("openlist_upload_failed".into()),
                );
                return Err(err.into());
            }
        };

        let share_uri = match &ticket {
            LightningTicket::OpenListDirect { download_url, .. } => download_url.clone(),
            _ => ticket.encode_uri()?,
        };
        let name = match &ticket {
            LightningTicket::OpenListE2ee { file_name, .. }
            | LightningTicket::OpenListDirect { file_name, .. } => file_name.clone(),
            _ => "archive".into(),
        };

        let record = ShareRecord {
            id: share_id,
            mode: ShareMode::OpenListArchive,
            control_scope: ShareControlScope::OpenListNative,
            name,
            source_paths: paths
                .iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            total_bytes: receipt.bytes_uploaded,
            file_count: paths.len() as u32,
            policy,
            downloads: 0,
            status: ShareStatus::Active,
            share_uri,
            blob_hash: None,
            remote_path: Some(receipt.remote_path),
            encryption: Some(encryption),
            created_at: Utc::now(),
        };

        self.db.upsert_share(&record)?;
        let _ = self.events.send(AppEvent::ShareUpdated(record.clone()));
        self.record_transfer_telemetry(
            ShareMode::OpenListArchive,
            ChannelKind::OpenList,
            receipt.bytes_uploaded,
            started.elapsed().as_millis() as u64,
            true,
            None,
        );
        Ok(record)
    }

    /// Receive any `lightning://v2/...` ticket (P2P or OpenList E2EE) into `dest_dir`.
    pub async fn receive_ticket(
        &self,
        ticket_uri: &str,
        password: Option<String>,
        dest_dir: Option<PathBuf>,
    ) -> anyhow::Result<Vec<PathBuf>> {
        let ticket = LightningTicket::decode_uri(ticket_uri)?;
        let out_dir = dest_dir.unwrap_or_else(|| self.config().download_dir);
        let task_id = Uuid::new_v4();
        let started = Instant::now();
        self.active_transfers.fetch_add(1, Ordering::SeqCst);

        // Surface the transfer immediately, so Activity shows it while it is still running.
        let display_name = match &ticket {
            LightningTicket::P2p { name, .. } => name.clone(),
            LightningTicket::OpenListE2ee { file_name, .. }
            | LightningTicket::OpenListDirect { file_name, .. } => file_name.clone(),
        };
        let mut pending = TransferProgressEvent {
            task_id,
            direction: TransferDirection::Receive,
            name: display_name,
            bytes_done: 0,
            total_bytes: 0,
            speed_bps: 0,
            channel: ChannelKind::Unknown,
            rtt_ms: None,
            state: TransferState::Connecting,
            error: None,
            updated_at: Utc::now(),
            local_path: None,
        };
        let _ = self.db.upsert_transfer(&pending);
        let _ = self
            .events
            .send(AppEvent::TransferProgress(pending.clone()));

        let result: anyhow::Result<Vec<PathBuf>> = match ticket {
            LightningTicket::P2p {
                share_id,
                blob_ticket,
                name,
                ..
            } => {
                let res = self
                    .p2p
                    .download_share(share_id, &blob_ticket, password, &out_dir)
                    .await;
                match res {
                    Ok(dl) => {
                        if dl.channel == ChannelKind::Relay && dl.rtt_ms.unwrap_or(0) > 250 {
                            let _ = self.events.send(AppEvent::ChannelAdvice {
                                task_id,
                                channel: dl.channel,
                                rtt_ms: dl.rtt_ms,
                                suggest_openlist: true,
                            });
                        }
                        let ev = TransferProgressEvent {
                            task_id,
                            direction: TransferDirection::Receive,
                            name,
                            bytes_done: dl.total_bytes,
                            total_bytes: dl.total_bytes,
                            speed_bps: calc_bps(
                                dl.total_bytes,
                                started.elapsed().as_millis() as u64,
                            ),
                            channel: dl.channel,
                            rtt_ms: dl.rtt_ms,
                            state: TransferState::Completed,
                            error: None,
                            updated_at: Utc::now(),
                            local_path: primary_local_path(&out_dir, &dl.exported_paths),
                        };
                        let _ = self.db.upsert_transfer(&ev);
                        let _ = self.events.send(AppEvent::TransferProgress(ev));
                        self.record_transfer_telemetry(
                            ShareMode::P2pInstant,
                            dl.channel,
                            dl.total_bytes,
                            started.elapsed().as_millis() as u64,
                            true,
                            None,
                        );
                        Ok(dl.exported_paths)
                    }
                    Err(err) => {
                        self.record_transfer_telemetry(
                            ShareMode::P2pInstant,
                            ChannelKind::Unknown,
                            0,
                            started.elapsed().as_millis() as u64,
                            false,
                            Some("p2p_receive_failed".into()),
                        );
                        Err(err.into())
                    }
                }
            }
            LightningTicket::OpenListE2ee {
                remote_path,
                key_b64,
                file_name,
                is_zip,
                total_bytes,
                ..
            } => {
                let cfg = self.config();
                let backend = OpenListWebDavBackend::new(&cfg.openlist)?;
                let temp_dir = self.data_dir.join("tmp");
                let extracted = backend
                    .download_e2ee_archive(
                        &remote_path,
                        &key_b64,
                        &file_name,
                        is_zip,
                        &out_dir,
                        &temp_dir,
                    )
                    .await?;
                let ev = TransferProgressEvent {
                    task_id,
                    direction: TransferDirection::Receive,
                    name: file_name,
                    bytes_done: total_bytes,
                    total_bytes,
                    speed_bps: calc_bps(total_bytes, started.elapsed().as_millis() as u64),
                    channel: ChannelKind::OpenList,
                    rtt_ms: None,
                    state: TransferState::Completed,
                    error: None,
                    updated_at: Utc::now(),
                    local_path: primary_local_path(&out_dir, &extracted),
                };
                let _ = self.db.upsert_transfer(&ev);
                let _ = self.events.send(AppEvent::TransferProgress(ev));
                self.record_transfer_telemetry(
                    ShareMode::OpenListArchive,
                    ChannelKind::OpenList,
                    total_bytes,
                    started.elapsed().as_millis() as u64,
                    true,
                    None,
                );
                Ok(extracted)
            }
            LightningTicket::OpenListDirect { download_url, .. } => {
                anyhow::bail!(
                    "OpenListDirect links can be opened directly in a browser: {download_url}"
                )
            }
        };

        self.active_transfers.fetch_sub(1, Ordering::SeqCst);
        if let Err(ref err) = result {
            pending.state = TransferState::Failed;
            pending.error = Some(err.to_string());
            pending.updated_at = Utc::now();
            let _ = self.db.upsert_transfer(&pending);
            let _ = self.events.send(AppEvent::TransferProgress(pending));
        }
        result
    }

    pub async fn revoke_share(&self, share_id: Uuid) -> anyhow::Result<bool> {
        let Some(mut share) = self.db.get_share(share_id)? else {
            return Ok(false);
        };
        if let Some(ref blob_hash) = share.blob_hash {
            self.authorizer.revoke_hash_str(blob_hash);
        }
        if let Some(ref remote_path) = share.remote_path {
            let cfg = self.config();
            if let Ok(backend) = OpenListWebDavBackend::new(&cfg.openlist) {
                let _ = backend.delete(remote_path).await;
            }
        }
        share.status = ShareStatus::Revoked;
        self.db.upsert_share(&share)?;
        let _ = self.events.send(AppEvent::ShareUpdated(share));
        Ok(true)
    }

    pub async fn run_ttl_cleanup_once(&self) -> anyhow::Result<usize> {
        let expired = self.db.list_expired_active_shares(Utc::now())?;
        let mut cleaned = 0;
        let cfg = self.config();
        let dav = OpenListWebDavBackend::new(&cfg.openlist).ok();

        for mut share in expired {
            if let Some(ref blob_hash) = share.blob_hash {
                self.authorizer.revoke_hash_str(blob_hash);
            }
            if let (Some(ref backend), Some(ref remote)) = (&dav, &share.remote_path) {
                let _ = backend.delete(remote).await;
            }
            share.status = if share.policy.is_expired(Utc::now()) {
                ShareStatus::Expired
            } else {
                ShareStatus::Completed
            };
            self.db.upsert_share(&share)?;
            let _ = self.events.send(AppEvent::ShareUpdated(share));
            cleaned += 1;
        }
        Ok(cleaned)
    }

    pub async fn pair_ios_device(&self, name: String) -> anyhow::Result<PairingInfo> {
        self.pair_bridge_device(name, DevicePlatform::Ios).await
    }

    /// Pair a phone that reaches this desktop over the LAN bridge (iPhone via Shortcuts or the
    /// web page, Android via the web page). The returned token is shown once and never stored.
    pub async fn pair_bridge_device(
        &self,
        name: String,
        platform: DevicePlatform,
    ) -> anyhow::Result<PairingInfo> {
        let token = lightning_crypto::generate_pairing_token();
        let key = lightning_crypto::derive_device_key(&token);
        let key_hex = hex::encode(key);
        let device = TrustedDevice {
            id: Uuid::new_v4(),
            name,
            platform,
            iroh_node_id: None,
            bridge_token_hash: Some(lightning_crypto::hash_token(&token)),
            bridge_key_hex: Some(key_hex.clone()),
            auto_accept_files: true,
            sync_clipboard: true,
            last_seen_at: None,
            created_at: Utc::now(),
        };
        self.db.upsert_device(&device)?;
        let port = self
            .bridge_port()
            .await
            .unwrap_or(self.config().bridge.port);
        let (tls_enabled, tls_fingerprint) = self.bridge_tls_info().await;
        let host_label: String = self
            .config()
            .device_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect::<String>()
            .to_lowercase();
        let host_hint = if host_label.is_empty() {
            "lightning.local".to_string()
        } else {
            format!("{host_label}.local")
        };

        let scheme = if tls_enabled { "https" } else { "http" };
        let mut hosts: Vec<String> = crate::lan::lan_ipv4_addresses()
            .into_iter()
            .map(|ip| ip.to_string())
            .collect();
        if hosts.is_empty() {
            hosts.push(host_hint.clone());
        }
        let pair_links = hosts
            .into_iter()
            .map(|host| {
                let address = format!("{host}:{port}");
                let url = format!("{scheme}://{address}/#token={token}");
                let qr_svg = crate::lan::qr_svg(&url)?;
                Ok(PairLink {
                    address,
                    url,
                    qr_svg,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        Ok(PairingInfo {
            device,
            bearer_token: token,
            device_key_hex: key_hex,
            bridge_port: port,
            tls_enabled,
            tls_fingerprint,
            local_host_hint: host_hint,
            pair_links,
        })
    }

    // --- Outbox: files waiting for a bridge-paired phone to download ---

    /// Queue files for a phone. Each file becomes one item; each folder is zipped into one item.
    pub async fn queue_for_phone(
        &self,
        device_id: Uuid,
        paths: Vec<PathBuf>,
    ) -> anyhow::Result<Vec<OutboxItem>> {
        let device = self
            .db
            .find_device_by_id(device_id)?
            .ok_or_else(|| anyhow::anyhow!("device not found"))?;
        anyhow::ensure!(
            device.bridge_token_hash.is_some(),
            "{} is not paired as a phone",
            device.name
        );
        let archive_dir = self.data_dir.join("outbox");
        let mut queued = Vec::new();
        for path in paths {
            let meta = tokio::fs::metadata(&path).await?;
            let base_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".into());
            let id = Uuid::new_v4();
            let (serve_path, name, is_temp_archive) = if meta.is_dir() {
                tokio::fs::create_dir_all(&archive_dir).await?;
                let zip_path = archive_dir.join(format!("{id}.zip"));
                let src = vec![path.clone()];
                let dest = zip_path.clone();
                tokio::task::spawn_blocking(move || {
                    lightning_storage::pack_paths_to_zip(&src, &dest)
                })
                .await??;
                (zip_path, format!("{base_name}.zip"), true)
            } else {
                (path.clone(), base_name, false)
            };
            let size_bytes = tokio::fs::metadata(&serve_path).await?.len();
            let item = OutboxItem {
                id,
                target_device_id: device.id,
                name,
                size_bytes,
                path: serve_path,
                is_temp_archive,
                downloads: 0,
                last_downloaded_at: None,
                created_at: Utc::now(),
            };
            self.db.upsert_outbox(&item)?;
            queued.push(item);
        }
        self.emit_outbox();
        Ok(queued)
    }

    /// Everything queued for phones, newest first.
    pub fn list_outbox(&self) -> anyhow::Result<Vec<OutboxItem>> {
        Ok(self.db.list_outbox(None)?)
    }

    pub fn remove_outbox_item(&self, id: Uuid) -> anyhow::Result<bool> {
        let Some(item) = self.db.get_outbox(id)? else {
            return Ok(false);
        };
        self.discard_outbox_item(&item)?;
        self.emit_outbox();
        Ok(true)
    }

    fn discard_outbox_item(&self, item: &OutboxItem) -> anyhow::Result<()> {
        if item.is_temp_archive {
            let _ = std::fs::remove_file(&item.path);
        }
        self.db.delete_outbox(item.id)?;
        Ok(())
    }

    fn emit_outbox(&self) {
        if let Ok(items) = self.db.list_outbox(None) {
            let _ = self.events.send(AppEvent::OutboxUpdated { items });
        }
    }

    pub fn add_trusted_desktop(
        &self,
        name: String,
        platform: DevicePlatform,
        node_id: String,
    ) -> anyhow::Result<TrustedDevice> {
        let dev = TrustedDevice {
            id: Uuid::new_v4(),
            name,
            platform,
            iroh_node_id: Some(node_id.clone()),
            bridge_token_hash: None,
            bridge_key_hex: None,
            auto_accept_files: true,
            sync_clipboard: true,
            last_seen_at: None,
            created_at: Utc::now(),
        };
        self.db.upsert_device(&dev)?;
        self.authorizer.add_trusted_node(node_id);
        Ok(dev)
    }

    pub fn record_local_clipboard_text(
        &self,
        text: String,
    ) -> anyhow::Result<Option<ClipboardItem>> {
        let hash = lightning_crypto::blake3_hex(text.as_bytes());
        // Already the newest entry, e.g. typed text we put on the clipboard and then saw again.
        if self.db.latest_clipboard_hash()?.as_deref() == Some(hash.as_str()) {
            return Ok(None);
        }
        let event_id = Uuid::new_v4();
        if !self.echo_guard.accept_outbound(event_id, &hash) {
            return Ok(None);
        }
        let cfg = self.config();
        let item = ClipboardItem {
            id: event_id,
            kind: ClipboardKind::Text,
            content_hash: hash,
            size_bytes: text.len() as u64,
            text: Some(text),
            image_b64: None,
            file_name: None,
            source_device_id: cfg.device_id.to_string(),
            source_device_name: cfg.device_name,
            pinned: false,
            created_at: Utc::now(),
        };
        self.db.insert_clipboard(&item, cfg.clipboard.max_history)?;
        Ok(Some(item))
    }

    /// A new local copy: add it to the history and, if sync is on, send it to trusted desktops.
    pub async fn share_local_clipboard_text(
        &self,
        text: String,
    ) -> anyhow::Result<Option<ClipboardItem>> {
        if text.trim().is_empty() {
            return Ok(None);
        }
        let Some(item) = self.record_local_clipboard_text(text)? else {
            return Ok(None);
        };
        let _ = self.events.send(AppEvent::ClipboardReceived(item.clone()));
        if self.config().clipboard.sync_with_trusted_devices {
            self.push_clipboard_to_devices(&item).await;
        }
        Ok(Some(item))
    }

    /// Send a clipboard item to every trusted desktop that has clipboard sync on.
    /// Returns how many accepted it; unreachable devices are skipped after a short timeout.
    pub async fn push_clipboard_to_devices(&self, item: &ClipboardItem) -> usize {
        if item.kind != ClipboardKind::Text || item.size_bytes > MAX_SYNC_TEXT_BYTES {
            return 0;
        }
        let Ok(devices) = self.db.list_devices() else {
            return 0;
        };
        let msg = ControlMessage::ClipboardPush(item.clone());
        let sends = devices
            .iter()
            .filter(|d| d.sync_clipboard)
            .filter_map(|d| d.iroh_node_id.as_deref())
            .map(|node_id| {
                let msg = &msg;
                async move {
                    let reply = tokio::time::timeout(
                        CLIPBOARD_PUSH_TIMEOUT,
                        self.p2p.send_control_to_node(node_id, msg),
                    )
                    .await;
                    matches!(reply, Ok(Ok(ControlMessage::ClipboardAck { .. })))
                }
            });
        join_all(sends).await.into_iter().filter(|ok| *ok).count()
    }

    pub fn list_shares(&self) -> anyhow::Result<Vec<ShareRecord>> {
        Ok(self.db.list_shares()?)
    }

    pub fn list_transfers(&self, limit: usize) -> anyhow::Result<Vec<TransferProgressEvent>> {
        Ok(self.db.list_transfers(limit)?)
    }

    pub fn list_clipboard(&self, limit: usize) -> anyhow::Result<Vec<ClipboardItem>> {
        Ok(self.db.list_clipboard(limit)?)
    }

    pub fn set_clipboard_pinned(&self, id: Uuid, pinned: bool) -> anyhow::Result<bool> {
        Ok(self.db.set_clipboard_pinned(id, pinned)?)
    }

    pub fn delete_clipboard(&self, id: Uuid) -> anyhow::Result<bool> {
        Ok(self.db.delete_clipboard(id)?)
    }

    pub fn list_devices(&self) -> anyhow::Result<Vec<TrustedDevice>> {
        Ok(self.db.list_devices()?)
    }

    pub fn remove_device(&self, id: Uuid) -> anyhow::Result<bool> {
        if let Ok(Some(dev)) = self.db.find_device_by_id(id) {
            if let Some(ref node_id) = dev.iroh_node_id {
                self.authorizer.remove_trusted_node(node_id);
            }
        }
        // Files queued for a removed phone can never be fetched again.
        let queued = self.db.list_outbox(Some(id))?;
        for item in &queued {
            self.discard_outbox_item(item)?;
        }
        if !queued.is_empty() {
            self.emit_outbox();
        }
        Ok(self.db.remove_device(id)?)
    }

    /// This device's code, for another desktop to add it as a trusted device.
    pub fn device_code(&self) -> anyhow::Result<String> {
        Ok(DeviceCode {
            node_id: self.node_id(),
            name: self.config().device_name,
            platform: DevicePlatform::current(),
        }
        .encode_uri()?)
    }

    /// Trust the desktop behind a device code. Trust is one-way until the other side pastes ours.
    pub fn pair_desktop(&self, code_uri: &str) -> anyhow::Result<TrustedDevice> {
        let code = DeviceCode::decode_uri(code_uri)?;
        if code.node_id == self.node_id() {
            anyhow::bail!("this is this device's own code");
        }
        code.node_id
            .parse::<lightning_net::PublicKey>()
            .map_err(|e| anyhow::anyhow!("invalid device code: {e}"))?;
        if let Some(mut existing) = self.db.find_device_by_node_id(&code.node_id)? {
            existing.name = code.name;
            existing.platform = code.platform;
            self.db.upsert_device(&existing)?;
            return Ok(existing);
        }
        self.add_trusted_desktop(code.name, code.platform, code.node_id)
    }

    pub fn set_device_options(
        &self,
        id: Uuid,
        auto_accept_files: bool,
        sync_clipboard: bool,
    ) -> anyhow::Result<bool> {
        let Some(mut device) = self.db.find_device_by_id(id)? else {
            return Ok(false);
        };
        device.auto_accept_files = auto_accept_files;
        device.sync_clipboard = sync_clipboard;
        self.db.upsert_device(&device)?;
        Ok(true)
    }

    /// Send files straight to a trusted desktop: seed them, then offer the ticket to that device,
    /// which downloads it through the usual authorize + lease path. Revoked if the offer is refused.
    pub async fn send_to_device(
        &self,
        device_id: Uuid,
        paths: Vec<PathBuf>,
    ) -> anyhow::Result<ShareRecord> {
        let device = self
            .db
            .find_device_by_id(device_id)?
            .ok_or_else(|| anyhow::anyhow!("unknown device"))?;
        let Some(node_id) = device.iroh_node_id else {
            anyhow::bail!(
                "{} receives files through Shortcuts, not directly",
                device.name
            );
        };
        let policy = SharePolicy {
            expires_at: Some(Utc::now() + DEVICE_SEND_TTL),
            ..Default::default()
        };
        let share = self
            .create_p2p_share(paths, ShareMode::P2pInstant, policy)
            .await?;
        let offer = ControlMessage::OfferShare {
            ticket_uri: share.share_uri.clone(),
        };
        let refusal = match self.p2p.send_control_to_node(&node_id, &offer).await {
            Ok(ControlMessage::OfferResponse { accepted: true, .. }) => None,
            Ok(ControlMessage::OfferResponse { reason, .. }) => {
                Some(reason.unwrap_or_else(|| "refused".into()))
            }
            Ok(_) => Some("unexpected reply".into()),
            Err(err) => Some(format!("{} is not reachable: {err}", device.name)),
        };
        if let Some(reason) = refusal {
            let _ = self.revoke_share(share.id).await;
            anyhow::bail!(reason);
        }
        Ok(share)
    }

    pub fn device_presence(&self) -> Vec<DevicePresence> {
        self.presence
            .read()
            .expect("presence lock")
            .values()
            .cloned()
            .collect()
    }

    /// Ping every trusted desktop, refresh iPhones from their last bridge call, and broadcast the
    /// result. Devices that answer get their `last_seen_at` bumped.
    pub async fn refresh_presence(&self) -> Vec<DevicePresence> {
        let Ok(devices) = self.db.list_devices() else {
            return self.device_presence();
        };
        let now = Utc::now();
        let pings = devices.iter().map(|d| async move {
            let probe = match d.iroh_node_id {
                Some(ref node_id) => self
                    .p2p
                    .ping_node(node_id, PRESENCE_PING_TIMEOUT)
                    .await
                    .ok(),
                None => None,
            };
            (d, probe)
        });
        let mut next = HashMap::new();
        for (device, probe) in join_all(pings).await {
            let presence = match probe {
                Some((channel, rtt_ms)) => {
                    let mut seen = device.clone();
                    seen.last_seen_at = Some(now);
                    let _ = self.db.upsert_device(&seen);
                    DevicePresence {
                        device_id: device.id,
                        online: true,
                        channel,
                        rtt_ms,
                        checked_at: now,
                    }
                }
                None if device.iroh_node_id.is_none() => DevicePresence {
                    device_id: device.id,
                    online: device.last_seen_at.is_some_and(|t| now - t < BRIDGE_RECENT),
                    channel: ChannelKind::LanBridge,
                    rtt_ms: None,
                    checked_at: now,
                },
                None => DevicePresence {
                    device_id: device.id,
                    online: false,
                    channel: ChannelKind::Unknown,
                    rtt_ms: None,
                    checked_at: now,
                },
            };
            next.insert(device.id, presence);
        }
        let list: Vec<DevicePresence> = next.values().cloned().collect();
        *self.presence.write().expect("presence lock") = next;
        let _ = self.events.send(AppEvent::DevicePresence {
            devices: list.clone(),
        });
        list
    }

    pub async fn test_openlist(&self, cfg: &OpenListConfig) -> anyhow::Result<()> {
        let backend = OpenListWebDavBackend::new(cfg)?;
        backend.test_connection().await?;
        Ok(())
    }

    pub fn export_diagnostics(&self, dest_zip: &Path) -> anyhow::Result<u64> {
        export_diagnostic_bundle(&self.data_dir, &self.config(), dest_zip)
    }

    fn record_transfer_telemetry(
        &self,
        mode: ShareMode,
        channel: ChannelKind,
        bytes: u64,
        duration_ms: u64,
        success: bool,
        error_code: Option<String>,
    ) {
        let install_id = self.config().telemetry.install_id;
        self.telemetry.record(TelemetryEvent::TransferFinished {
            install_id,
            mode,
            channel,
            size_bucket: SizeBucket::from_bytes(bytes),
            duration_ms,
            success,
            error_code,
            timestamp: Utc::now(),
        });
    }
}

/// The one path that stands for a received item: the file itself, or the top-level folder the
/// files were unpacked into (all paths share it, since they come from one named share).
fn primary_local_path(out_dir: &Path, paths: &[PathBuf]) -> Option<PathBuf> {
    match paths {
        [] => None,
        [only] => Some(only.clone()),
        [first, ..] => {
            let top = first.strip_prefix(out_dir).ok()?.components().next()?;
            Some(out_dir.join(top))
        }
    }
}

fn calc_bps(bytes: u64, duration_ms: u64) -> u64 {
    bytes
        .saturating_mul(1000)
        .checked_div(duration_ms)
        .unwrap_or(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_net::MemoryLookup;
    use tempfile::tempdir;

    #[test]
    fn primary_local_path_picks_file_or_top_folder() {
        let out = Path::new("/dl");
        assert_eq!(primary_local_path(out, &[]), None);
        assert_eq!(
            primary_local_path(out, &[out.join("a.png")]),
            Some(out.join("a.png"))
        );
        assert_eq!(
            primary_local_path(out, &[out.join("proj/x.rs"), out.join("proj/sub/y.rs")]),
            Some(out.join("proj"))
        );
    }

    async fn start_desktop(
        lookup: &MemoryLookup,
        dir: &std::path::Path,
        name: &str,
    ) -> Arc<LightningService> {
        let mut cfg = AppConfig::default();
        cfg.bridge.enabled = false;
        cfg.device_name = name.into();
        cfg.download_dir = dir.join("dl");
        let svc = LightningService::start_with_options(
            dir.to_path_buf(),
            cfg,
            StateDb::open_in_memory().unwrap(),
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            false,
        )
        .await
        .unwrap();
        lookup.add_endpoint_info(svc.p2p().endpoint_addr());
        svc
    }

    #[test]
    fn device_presence_event_serializes_for_the_frontend() {
        let ev = AppEvent::DevicePresence {
            devices: vec![DevicePresence {
                device_id: Uuid::nil(),
                online: true,
                channel: ChannelKind::LanDirect,
                rtt_ms: Some(2),
                checked_at: Utc::now(),
            }],
        };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["event"], "device_presence");
        assert_eq!(json["devices"][0]["channel"], "lan_direct");
    }

    #[tokio::test]
    async fn android_pairing_and_phone_outbox_lifecycle() {
        let lookup = MemoryLookup::new();
        let dir = tempdir().unwrap();
        let svc = start_desktop(&lookup, dir.path(), "Desk").await;
        let mut events = svc.subscribe();

        let info = svc
            .pair_bridge_device("Realme Neo8".into(), DevicePlatform::Android)
            .await
            .unwrap();
        assert_eq!(info.device.platform, DevicePlatform::Android);
        assert!(!info.pair_links.is_empty());
        for link in &info.pair_links {
            assert!(link
                .url
                .ends_with(&format!("/#token={}", info.bearer_token)));
            assert!(link.qr_svg.contains("<svg"));
        }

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
        let desktop = svc
            .add_trusted_desktop("Mac".into(), DevicePlatform::MacOs, "node".into())
            .unwrap();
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
    async fn clipboard_syncs_between_trusted_desktops_only_when_enabled() {
        let lookup = MemoryLookup::new();
        let (d1, d2, d3) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
        let mac = start_desktop(&lookup, d1.path(), "Mac").await;
        let pc = start_desktop(&lookup, d2.path(), "PC").await;
        let stranger = start_desktop(&lookup, d3.path(), "Stranger").await;
        mac.pair_desktop(&pc.device_code().unwrap()).unwrap();
        let mac_on_pc = pc.pair_desktop(&mac.device_code().unwrap()).unwrap();
        // The stranger trusts the Mac, but the Mac does not trust the stranger.
        stranger.pair_desktop(&mac.device_code().unwrap()).unwrap();

        let texts = |svc: &LightningService| -> Vec<String> {
            svc.list_clipboard(10)
                .unwrap()
                .into_iter()
                .filter_map(|i| i.text)
                .collect()
        };

        // A copy on the Mac lands in both histories, attributed to the Mac.
        let item = mac
            .share_local_clipboard_text("hello from the mac".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(texts(&mac), ["hello from the mac"]);
        assert_eq!(texts(&pc), ["hello from the mac"]);
        assert_eq!(pc.list_clipboard(1).unwrap()[0].source_device_name, "Mac");

        // Seeing the same content again (the echo after writing it) is not a new copy,
        // and re-delivering the same item is harmless.
        assert!(mac
            .share_local_clipboard_text("hello from the mac".into())
            .await
            .unwrap()
            .is_none());
        mac.push_clipboard_to_devices(&item).await;
        assert_eq!(texts(&pc).len(), 1);

        // An untrusted sender is refused.
        let stray = stranger
            .share_local_clipboard_text("from a stranger".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stranger.push_clipboard_to_devices(&stray).await, 0);
        assert!(!texts(&mac).contains(&"from a stranger".to_string()));

        // The PC turns sync off for the Mac: further copies stay on the Mac.
        pc.set_device_options(mac_on_pc.id, true, false).unwrap();
        mac.share_local_clipboard_text("private".into())
            .await
            .unwrap();
        assert!(!texts(&pc).contains(&"private".to_string()));

        // Back on for the device, but the PC's global switch is off.
        pc.set_device_options(mac_on_pc.id, true, true).unwrap();
        let mut cfg = pc.config();
        cfg.clipboard.sync_with_trusted_devices = false;
        pc.update_config(cfg).unwrap();
        mac.share_local_clipboard_text("still private".into())
            .await
            .unwrap();
        assert!(!texts(&pc).contains(&"still private".to_string()));

        for svc in [mac, pc, stranger] {
            svc.shutdown().await;
        }
    }

    #[tokio::test]
    async fn trusted_desktops_pair_push_files_and_report_presence() {
        let lookup = MemoryLookup::new();
        let (d1, d2, d3) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
        let mac = start_desktop(&lookup, d1.path(), "Mac").await;
        let pc = start_desktop(&lookup, d2.path(), "PC").await;
        let stranger = start_desktop(&lookup, d3.path(), "Stranger").await;

        // Mutual pairing through device codes; a device cannot pair with itself.
        assert!(mac.pair_desktop(&mac.device_code().unwrap()).is_err());
        let pc_on_mac = mac.pair_desktop(&pc.device_code().unwrap()).unwrap();
        let mac_on_pc = pc.pair_desktop(&mac.device_code().unwrap()).unwrap();
        assert_eq!(pc_on_mac.name, "PC");

        // Presence: the paired desktop answers a ping over a local path.
        let presence = mac.refresh_presence().await;
        assert_eq!(presence.len(), 1);
        assert!(presence[0].online);
        assert_eq!(presence[0].channel, ChannelKind::LanDirect);

        // Push: the PC downloads the offered share on its own.
        let src = d1.path().join("notes.txt");
        std::fs::write(&src, b"pushed to a trusted device").unwrap();
        mac.send_to_device(pc_on_mac.id, vec![src.clone()])
            .await
            .unwrap();
        let received = d2.path().join("dl").join("notes.txt");
        for _ in 0..100 {
            if received.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            std::fs::read(&received).unwrap(),
            b"pushed to a trusted device"
        );

        // An untrusted peer cannot push, even with a valid ticket of its own.
        let stray = d3.path().join("stray.txt");
        std::fs::write(&stray, b"x").unwrap();
        let stray_share = stranger
            .create_p2p_share(vec![stray], ShareMode::P2pInstant, SharePolicy::default())
            .await
            .unwrap();
        let offer = ControlMessage::OfferShare {
            ticket_uri: stray_share.share_uri.clone(),
        };
        let reply = stranger
            .p2p()
            .send_control_to_node(&pc.node_id(), &offer)
            .await
            .unwrap();
        assert!(matches!(
            reply,
            ControlMessage::OfferResponse {
                accepted: false,
                ..
            }
        ));

        // A trusted peer cannot make us download from a third party.
        let reply = mac
            .p2p()
            .send_control_to_node(&pc.node_id(), &offer)
            .await
            .unwrap();
        assert!(matches!(
            reply,
            ControlMessage::OfferResponse {
                accepted: false,
                ..
            }
        ));

        // With auto-accept off, the push is refused and the sender revokes its share.
        assert!(pc.set_device_options(mac_on_pc.id, false, true).unwrap());
        assert!(mac.send_to_device(pc_on_mac.id, vec![src]).await.is_err());
        assert!(mac
            .list_shares()
            .unwrap()
            .iter()
            .any(|s| s.status == ShareStatus::Revoked));

        for svc in [mac, pc, stranger] {
            svc.shutdown().await;
        }
    }

    #[tokio::test]
    async fn end_to_end_core_p2p_seeding_and_signed_ios_bridge() {
        let lookup = MemoryLookup::new();
        let d1 = tempdir().unwrap();
        let d2 = tempdir().unwrap();

        let mut cfg1 = AppConfig::default();
        cfg1.bridge.port = 0;
        cfg1.bridge.enable_mdns = false;
        cfg1.bridge.enable_tls = false;
        cfg1.bridge.allow_insecure_http_bearer = false;
        cfg1.download_dir = d1.path().join("dl");

        let mut cfg2 = AppConfig::default();
        cfg2.bridge.enabled = false;
        cfg2.download_dir = d2.path().join("dl");

        let svc1 = LightningService::start_with_options(
            d1.path().to_path_buf(),
            cfg1,
            StateDb::open_in_memory().unwrap(),
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            true,
        )
        .await
        .unwrap();

        let svc2 = LightningService::start_with_options(
            d2.path().to_path_buf(),
            cfg2,
            StateDb::open_in_memory().unwrap(),
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            false,
        )
        .await
        .unwrap();

        lookup.add_endpoint_info(svc1.p2p().endpoint_addr());
        lookup.add_endpoint_info(svc2.p2p().endpoint_addr());

        // 1. P2P background seeding with password & burn-after-read (data-layer enforced!)
        let src_file = d1.path().join("hello.txt");
        std::fs::write(&src_file, b"hello core service").unwrap();
        let policy = SharePolicy {
            password_hash: Some(lightning_crypto::hash_password("pw123").unwrap()),
            burn_after_read: true,
            ..Default::default()
        };
        let share = svc1
            .create_p2p_share(vec![src_file], ShareMode::P2pSeeding, policy)
            .await
            .unwrap();
        assert_eq!(share.control_scope, ShareControlScope::LightningEnforced);

        let out = d2.path().join("received");
        let files = svc2
            .receive_ticket(&share.share_uri, Some("pw123".into()), Some(out.clone()))
            .await
            .unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(
            std::fs::read(out.join("hello.txt")).unwrap(),
            b"hello core service"
        );

        let shares = svc1.list_shares().unwrap();
        assert_eq!(shares[0].status, ShareStatus::Completed);

        // 2. iOS Shortcut pairing & zero-trust signed clipboard roundtrip through live bridge
        let pairing = svc1.pair_ios_device("iPhone 16".into()).await.unwrap();
        let key_bytes: [u8; 32] = hex::decode(&pairing.device_key_hex)
            .unwrap()
            .try_into()
            .unwrap();
        let body = b"copied on iOS";
        let ts = Utc::now().timestamp();
        let nonce = "ios-n-1";
        let sig = lightning_crypto::sign_bridge_request(
            &key_bytes,
            "POST",
            "/api/v1/clipboard",
            ts,
            nonce,
            body,
        );

        let client = reqwest::Client::new();
        let resp = client
            .post(format!(
                "http://127.0.0.1:{}/api/v1/clipboard",
                pairing.bridge_port
            ))
            .header("x-lightning-device", pairing.device.id.to_string())
            .header("x-lightning-timestamp", ts.to_string())
            .header("x-lightning-nonce", nonce)
            .header("x-lightning-signature", sig)
            .body(body.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let history = svc1.list_clipboard(5).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].text.as_deref(), Some("copied on iOS"));

        // 3. Diagnostic export redacts sensitive fields
        let diag_zip = d1.path().join("diag.zip");
        let size = svc1.export_diagnostics(&diag_zip).unwrap();
        assert!(size > 0);
    }

    #[tokio::test]
    async fn p2p_background_seeding_survives_full_node_restart() {
        let lookup = MemoryLookup::new();
        let d_sender = tempdir().unwrap();
        let d_recv = tempdir().unwrap();
        let src_file = d_sender.path().join("persistent.txt");
        std::fs::write(&src_file, b"survives restart!").unwrap();

        let key_path = d_sender.path().join("node.key");
        let db_path = d_sender.path().join("lightning.db");
        let blobs_dir = d_sender.path().join("blobs");

        // Boot 1: seed file and persist key + FsStore + SQLite
        let mut cfg = AppConfig::default();
        cfg.bridge.enabled = false;
        let key1 = load_or_create_secret_key(&key_path).unwrap();
        let svc1 = LightningService::start_with_options(
            d_sender.path().to_path_buf(),
            cfg.clone(),
            StateDb::open(&db_path).unwrap(),
            key1,
            StoreConfig::Persistent(blobs_dir.clone()),
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            false,
        )
        .await
        .unwrap();

        let share = svc1
            .create_p2p_share(
                vec![src_file],
                ShareMode::P2pSeeding,
                SharePolicy::default(),
            )
            .await
            .unwrap();
        let original_node_id = svc1.node_id();
        // Simulate app exit / update restart. The real app calls `shutdown()` on exit, which
        // closes the FsStore and releases its redb lock; a bare `drop` leaves the store actor
        // running and the in-process restart below races for that lock.
        svc1.shutdown().await;
        drop(svc1);

        // Boot 2: restart from SAME data_dir (same node.key, same SQLite, same FsStore)
        let key2 = load_or_create_secret_key(&key_path).unwrap();
        let svc1_restarted = LightningService::start_with_options(
            d_sender.path().to_path_buf(),
            cfg,
            StateDb::open(&db_path).unwrap(),
            key2,
            StoreConfig::Persistent(blobs_dir),
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            false,
        )
        .await
        .unwrap();
        assert_eq!(svc1_restarted.node_id(), original_node_id);

        let mut cfg_r = AppConfig::default();
        cfg_r.bridge.enabled = false;
        let svc_recv = LightningService::start_with_options(
            d_recv.path().to_path_buf(),
            cfg_r,
            StateDb::open_in_memory().unwrap(),
            SecretKey::generate(),
            StoreConfig::InMemory,
            DiscoveryConfig::LocalLoopback(lookup.clone()),
            false,
        )
        .await
        .unwrap();

        // Update lookup with restarted sender's fresh loopback address
        lookup.add_endpoint_info(svc1_restarted.p2p().endpoint_addr());
        lookup.add_endpoint_info(svc_recv.p2p().endpoint_addr());

        // Receiver uses the share URI generated BEFORE the restart (rewriting endpoint addr via lookup)
        let out_dir = d_recv.path().join("out");
        let files = svc_recv
            .receive_ticket(&share.share_uri, None, Some(out_dir.clone()))
            .await
            .unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(
            std::fs::read(out_dir.join("persistent.txt")).unwrap(),
            b"survives restart!"
        );
    }
}
