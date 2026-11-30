//! `LightningService`, the application layer every frontend talks to.
//!
//! This file is wiring: construction, shutdown, config and the small accessors. Each feature
//! has its own file holding its part of the public API (an `impl LightningService` block)
//! and, where the delegates run the same logic, an `impl CoreState` block:
//!
//! - `shares`: creating and restoring P2P shares; revoking, expiring and listing shares
//! - `authorize`: answering a peer that asks to download a share
//! - `openlist`: archiving to OpenList, receiving from it, cleaning up after it
//! - `storage`: the storage backends in Settings, their passwords in the secret store
//! - `transfers`: receiving tickets; the active-transfer count and the Activity rows
//! - `devices`: trusted desktops, sending to them, presence, incoming offers
//! - `contacts`: People (other humans), their suggestions and the identity sent to peers
//! - `contact_presence`: whether People are online
//! - `invites`: pairing a device or adding a person with a one-time invite
//! - `offers`: direct sends to devices and people, and the requests they become
//! - `bridge`: when the LAN bridge listens and what state it is in; transfers through it
//! - `pairing`: pairing phones over the LAN bridge; bridge token sign-in
//! - `ios_setup`: the iPhone setup guide (profile with the bridge's root, Shortcuts)
//! - `outbox`: files queued for phones
//! - `clipboard_sync`: the clipboard watcher, history, and inbound and outbound sync
//! - `background`: the periodic loops
//!
//! Tests that drive whole services are under `tests/`, one file per feature.

// Crate-visible: `CoreState` holds each feature's state, and the delegates and other
// features use them (opening a transfer, for one).
pub(crate) mod authorize;
mod background;
pub(crate) mod bridge;
pub(crate) mod clipboard_sync;
pub(crate) mod cloud;
pub(crate) mod contact_presence;
pub(crate) mod contacts;
mod describe;
pub(crate) mod devices;
mod housekeeping;
pub(crate) mod invites;
pub(crate) mod ios_setup;
mod ios_shortcut_links;
pub(crate) mod network;
pub(crate) mod offers;
pub(crate) mod outbox;
pub(crate) mod pairing;
mod password_throttle;
mod peers;
mod relay_tokens;
mod serving;
pub(crate) mod shares;
pub(crate) mod storage;
pub(crate) mod transfers;

#[cfg(test)]
mod tests;

pub use crate::events::{AppEvent, StartupNotice};
pub use bridge::BridgeStatus;
pub use cloud::StorageCheck;
pub use housekeeping::{
    HousekeepingReport, ENDED_SHARE_DAYS, TRANSFER_HISTORY_DAYS, TRANSFER_HISTORY_MAX,
};
pub use invites::{Invite, InviteDetails};
pub use ios_setup::{
    IosSetup, IosShortcutKind, IosShortcutOffer, IosShortcutSource, SETUP_TOKEN_TTL, SETUP_TTL,
};
pub use lightning_netenv::NetworkStatus;
pub use network::{
    ConnectionTest, NetworkTestRow, NetworkTestTarget, ProxyCredentials, UpdaterRoute,
};
pub use pairing::{
    PairLink, PhonePairing, PhonePairingOutcome, ShortcutCredentials, PAIRING_CODE_TTL,
};
pub use relay_tokens::RelayTokenState;
pub use storage::{SecretBackend, StorageBackendView, StorageSettings};

use crate::clipboard::SystemClipboard;
use crate::config::AppConfig;
use crate::delegates::CoreControlDelegate;
use crate::diagnostics::{write_bundle, DiagnosticFacts};
use crate::error::{AppError, ErrorCode};
use crate::instance::InstanceLock;
use crate::state::CoreState;
use crate::telemetry::{BatchTelemetrySink, TelemetrySink};
use anyhow::bail;
use authorize::SharesState;
use chrono::Utc;
use clipboard_sync::ClipboardState;
use contacts::PeopleState;
use devices::DevicesState;
use lightning_bridge::BridgeHandle;
use lightning_net::{
    load_or_reset_secret_key, DataAccessAuthorizer, DiscoveryConfig, P2pNode, SecretKey,
    StoreConfig,
};
use lightning_netenv::NetEnv;
use lightning_proto::{AppVersion, TelemetryArch, TelemetryEvent, TelemetryLocale, TelemetryOs};
use lightning_secrets::SecretStore;
use lightning_storage::StateDb;
use offers::OffersState;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use tokio::sync::{broadcast, mpsc, Mutex};
use tracing::warn;
use transfers::TransfersState;

pub struct LightningService {
    state: Arc<CoreState>,
    p2p: Arc<P2pNode>,
    /// Shared with the task that moves the bridge to a new device name
    /// ([`follow_device_name`](Self::follow_device_name)).
    bridge: Arc<Mutex<Option<BridgeHandle>>>,
    /// Held by services started on a real data directory, released when the service is
    /// dropped (see `instance.rs`).
    _instance: Option<InstanceLock>,
}

/// What [`LightningService::start_configured`] attaches the service to besides its data
/// directory and the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceOptions {
    /// Run the LAN bridge for phones (and advertise it over mDNS, as configured).
    pub lan_bridge: bool,
    /// Watch the system clipboard and write text from other devices to it.
    pub system_clipboard: bool,
    /// Proxy environment variables (`HTTPS_PROXY`, ...) come before the system's proxy
    /// settings, as a command-line tool is expected to behave. Always so on Linux.
    pub proxy_env_first: bool,
}

impl Default for ServiceOptions {
    /// Everything, as the desktop app runs.
    fn default() -> Self {
        Self {
            lan_bridge: true,
            system_clipboard: true,
            proxy_env_first: false,
        }
    }
}

/// What a service is started with. The two public constructors differ only in what they
/// attach it to: `start` to this machine's data directory, network, LAN and clipboard,
/// `start_with_options` to whatever the caller hands it and never to the clipboard.
struct StartOptions {
    data_dir: PathBuf,
    config: AppConfig,
    db: StateDb,
    secret_key: SecretKey,
    store_cfg: StoreConfig,
    discovery: DiscoveryConfig,
    enable_bridge: bool,
    clipboard: SystemClipboard,
    instance: Option<InstanceLock>,
    /// The address the LAN bridge binds.
    bridge_bind: IpAddr,
    /// Where secrets are kept: the storage backends' and the proxy's passwords.
    secrets: SecretStore,
    /// The network environment, and whether it follows this machine's proxy settings.
    net: NetEnv,
    net_attached: bool,
    proxy_env_first: bool,
}

impl LightningService {
    /// Start LightningService in production mode with persistent SQLite, FsStore, TLS Bridge,
    /// automatic restoration of active P2P background shares, and startup TTL catch-up cleanup.
    pub async fn start(data_dir: PathBuf) -> anyhow::Result<Arc<Self>> {
        Self::start_configured(data_dir, ServiceOptions::default()).await
    }

    /// [`start`](Self::start) with a choice of what to attach to; the CLI runs without the
    /// clipboard and, except for `daemon`, without the LAN bridge.
    ///
    /// Fails with `already_running` while another service holds `data_dir`, before
    /// anything in it is changed.
    pub async fn start_configured(
        data_dir: PathBuf,
        options: ServiceOptions,
    ) -> anyhow::Result<Arc<Self>> {
        let OwnedDataDir {
            instance,
            mut config,
            db,
            mut notices,
        } = OwnedDataDir::take(&data_dir)?;
        let secrets = SecretStore::system(&data_dir);
        // Before the relay map is built from them.
        relay_tokens::load_relay_tokens(&mut config, &secrets, &data_dir).await;
        // Reading the system's proxy settings can take a moment (gsettings on Linux).
        let settings = config.proxy_settings(options.proxy_env_first);
        let net = tokio::task::spawn_blocking(move || NetEnv::detect(settings)).await?;
        let (discovery, relay_notice) = production_discovery(&config, &net);
        notices.extend(relay_notice);
        // A damaged key file is set aside and reported, never silently replaced.
        let (secret_key, damaged_key) = load_or_reset_secret_key(&data_dir.join("node.key"))?;
        notices.extend(damaged_key.map(|backup_path| StartupNotice::IdentityReset { backup_path }));
        let store_cfg = StoreConfig::Persistent(data_dir.join("blobs"));
        let svc = Self::start_inner(StartOptions {
            data_dir,
            config,
            db,
            secret_key,
            store_cfg,
            discovery,
            enable_bridge: options.lan_bridge,
            clipboard: if options.system_clipboard {
                SystemClipboard::attached()
            } else {
                SystemClipboard::detached()
            },
            instance: Some(instance),
            bridge_bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            secrets,
            net,
            net_attached: true,
            proxy_env_first: options.proxy_env_first,
        })
        .await?;
        notices.extend(svc.blob_store_notice());
        if svc
            .bridge
            .lock()
            .await
            .as_ref()
            .is_some_and(|handle| handle.ios_profile_outdated())
        {
            notices.push(StartupNotice::IosProfileOutdated);
        }
        // The node key and the bridge's TLS key are written by crates that use the
        // default mode.
        crate::private_files::restrict_after_start(&svc.state.data_dir);
        let _ = svc.state.startup_notices.set(notices);
        if options.system_clipboard {
            svc.spawn_clipboard_watcher();
        }
        Ok(svc)
    }

    /// Problems found while starting that were worked around rather than fatal. Fixed for
    /// the life of the service; the shell shows them once the UI is up.
    pub fn startup_notices(&self) -> Vec<StartupNotice> {
        self.state
            .startup_notices
            .get()
            .cloned()
            .unwrap_or_default()
    }

    /// Start LightningService with custom discovery/store (ideal for integration tests & offline mode).
    ///
    /// A service started this way leaves the system clipboard alone: it is not watched, and
    /// text that arrives from other devices goes into the history only. Only [`start`](Self::start)
    /// attaches the service to the clipboard of the machine it runs on. Its LAN bridge, if
    /// enabled, listens on loopback only. Passwords are kept in a file in `data_dir`, never in
    /// the system keychain. Its proxy settings are the config's alone: the system's and the
    /// environment's are not read.
    pub async fn start_with_options(
        data_dir: PathBuf,
        mut config: AppConfig,
        db: StateDb,
        secret_key: SecretKey,
        store_cfg: StoreConfig,
        discovery: DiscoveryConfig,
        enable_bridge: bool,
    ) -> anyhow::Result<Arc<Self>> {
        let secrets = SecretStore::file(data_dir.join(lightning_secrets::FALLBACK_FILE_NAME));
        relay_tokens::load_relay_tokens(&mut config, &secrets, &data_dir).await;
        let net = NetEnv::with_settings(config.proxy_settings(false));
        Self::start_inner(StartOptions {
            data_dir,
            config,
            db,
            secret_key,
            store_cfg,
            discovery,
            enable_bridge,
            clipboard: SystemClipboard::detached(),
            instance: None,
            bridge_bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            secrets,
            net,
            net_attached: false,
            proxy_env_first: false,
        })
        .await
    }

    async fn start_inner(options: StartOptions) -> anyhow::Result<Arc<Self>> {
        let StartOptions {
            data_dir,
            mut config,
            db,
            secret_key,
            store_cfg,
            discovery,
            enable_bridge,
            clipboard,
            instance,
            bridge_bind,
            secrets,
            net,
            net_attached,
            proxy_env_first,
        } = options;
        let migrated_storage =
            storage::migrate_legacy_storage(&mut config, &secrets, &data_dir).await;
        let proxy_password = {
            let (secrets, config) = (secrets.clone(), config.clone());
            tokio::task::spawn_blocking(move || network::read_proxy_password(&secrets, &config))
                .await?
        };
        let (events, _) = broadcast::channel(256);
        let telemetry: Arc<dyn TelemetrySink> =
            BatchTelemetrySink::from_config_with_net(&config.telemetry, &net);
        let authorizer = DataAccessAuthorizer::new();
        let net = network::NetState::new(
            net,
            &config,
            proxy_env_first,
            net_attached,
            secrets.clone(),
            proxy_password,
        );

        let (offers_tx, offers_rx) = mpsc::unbounded_channel();
        let state = Arc::new(CoreState {
            data_dir,
            config: Arc::new(RwLock::new(config.clone())),
            db,
            authorizer: authorizer.clone(),
            telemetry,
            events,
            secrets,
            startup_notices: OnceLock::new(),
            shares: SharesState::default(),
            transfers: TransfersState::default(),
            devices: DevicesState::default(),
            people: PeopleState::default(),
            offers: OffersState::new(offers_tx),
            clipboard: ClipboardState::new(&config, clipboard),
            bridge: bridge::BridgeState::new(enable_bridge, bridge_bind),
            pairing: pairing::PairingState::default(),
            cloud: cloud::CloudState::default(),
            storage: storage::StorageState::default(),
            net,
            ios_setup: ios_setup::IosSetupState::default(),
        });
        serving::observe(&state);
        let ctrl_delegate = Arc::new(CoreControlDelegate::new(state.clone()));

        let p2p = Arc::new(
            P2pNode::start_tuned(
                secret_key,
                store_cfg,
                discovery,
                ctrl_delegate,
                authorizer,
                config.network.transport_tuning(),
            )
            .await?,
        );

        // The node is up, so this process owns the data directory: whatever the previous run
        // left running is dead.
        state.fail_interrupted_transfers();
        state.backfill_share_storage_ids(migrated_storage);
        cloud::sweep_temp_dir(&state.data_dir);
        state.sweep_outbox_archives();

        // Record anonymous AppStart telemetry ONLY if user explicitly opted in.
        state.telemetry.record(TelemetryEvent::AppStart {
            install_id: config.telemetry.install_id,
            os: TelemetryOs::current(),
            arch: TelemetryArch::current(),
            app_version: AppVersion::parse_lenient(env!("CARGO_PKG_VERSION")),
            locale: TelemetryLocale::from_setting(&config.locale),
            timestamp: Utc::now(),
        });

        let svc = Arc::new(Self {
            state,
            p2p,
            bridge: Arc::new(Mutex::new(None)),
            _instance: instance,
        });
        network::NetState::watch(&svc, net_attached);
        svc.start_bridge_at_launch().await;

        // P1: Immediately catch up on TTL expiration that elapsed while offline,
        // and restore/verify persisted P2P background shares across restarts/updates.
        if let Err(err) = svc.run_ttl_cleanup_once().await {
            warn!(%err, "startup TTL cleanup encountered an error");
        }
        if let Err(err) = svc.restore_active_p2p_shares().await {
            warn!(%err, "failed to restore persisted P2P shares");
        }
        // After the restore, which settles what is live.
        svc.reclaim_blob_store().await;
        svc.restore_peer_addresses();

        background::spawn_ttl_cleanup(&svc);
        offers::spawn_offer_downloads(&svc, offers_rx);
        svc.resume_offer_downloads();
        background::spawn_offer_rounds(&svc);
        background::spawn_presence_refresh(&svc);
        background::spawn_address_memory(&svc);
        background::spawn_cloud_cleanup(&svc);
        background::spawn_telemetry_flush(&svc);
        background::spawn_housekeeping(&svc);
        background::spawn_outbox_expiry(&svc);
        background::spawn_pairing_expiry(&svc);

        Ok(svc)
    }

    pub fn node_id(&self) -> String {
        self.p2p.node_id()
    }

    pub fn p2p(&self) -> &P2pNode {
        &self.p2p
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AppEvent> {
        self.state.events.subscribe()
    }

    pub fn config(&self) -> AppConfig {
        self.state.config()
    }

    /// Replace the settings with `new_cfg`, a whole config as [`config`](Self::config)
    /// returned it with some values changed. Refused with `invalid_config` (and the key in
    /// `AppError::field`) when a changed value cannot work or an id differs; then nothing is
    /// changed, in memory or on disk.
    pub fn update_config(&self, new_cfg: AppConfig) -> anyhow::Result<()> {
        // A new proxy address's password comes from the keychain, which may ask the user:
        // read before the settings are locked.
        self.state.net.prefetch_password(&new_cfg);
        // Held across the save, so that of two concurrent updates the one written last is
        // also the one left in memory.
        let mut current = self.state.config.write().expect("cfg lock");
        self.replace_config(&mut current, new_cfg)
    }

    /// Change only the settings named in `patch`, a JSON object shaped like [`AppConfig`]
    /// holding just the keys to change (`{"clipboard": {"enabled": false}}`); `null` clears
    /// an optional value. Returns the settings as stored. Use this rather than
    /// [`update_config`](Self::update_config) for anything that is not a whole config: a
    /// partial `AppConfig` fills the missing keys with defaults, which turns sharing
    /// switches back on.
    pub fn update_config_patch(&self, patch: serde_json::Value) -> anyhow::Result<AppConfig> {
        if !patch.is_object() {
            bail!(AppError::new(
                ErrorCode::InvalidConfig,
                "a settings change must be a JSON object"
            ));
        }
        // As in `update_config`: a new proxy address's password is read before the settings
        // are locked (from the settings as they are now; should they change meanwhile, it is
        // read under the lock instead).
        let provisional = {
            let current = self.state.config.read().expect("cfg lock");
            serde_json::to_value(&*current).ok().and_then(|mut merged| {
                merge_json(&mut merged, patch.clone());
                serde_json::from_value::<AppConfig>(merged).ok()
            })
        };
        if let Some(provisional) = provisional {
            self.state.net.prefetch_password(&provisional);
        }
        let mut current = self.state.config.write().expect("cfg lock");
        let mut merged = serde_json::to_value(&*current)?;
        merge_json(&mut merged, patch);
        let new_cfg: AppConfig = serde_json::from_value(merged).map_err(|err| {
            AppError::new(
                ErrorCode::InvalidConfig,
                format!("a setting has a value of the wrong type: {err}"),
            )
        })?;
        self.replace_config(&mut current, new_cfg)?;
        Ok(current.clone())
    }

    fn replace_config(
        &self,
        current: &mut AppConfig,
        mut new_cfg: AppConfig,
    ) -> anyhow::Result<()> {
        // Storage has its own commands (`service/storage.rs`), which keep passwords in the
        // secret store and out of reach of whoever sends a whole config.
        new_cfg.storage = current.storage.clone();
        new_cfg.legacy_openlist = current.legacy_openlist.clone();
        relay_tokens::keep_relay_tokens(current, &mut new_cfg);
        new_cfg.validate_change(current)?;
        new_cfg.save(&self.state.data_dir)?;
        self.state.telemetry.configure(&new_cfg.telemetry);
        self.state.net.apply_config(&new_cfg);
        let hides_presence = current.privacy.share_presence && !new_cfg.privacy.share_presence;
        let renamed = new_cfg.device_name != current.device_name;
        *current = new_cfg;
        if hides_presence {
            // At once, not at the next People round: the UI drops the dots now.
            self.forget_all_contact_presence();
        }
        if renamed {
            self.follow_device_name();
        }
        Ok(())
    }

    /// The device was renamed: a running bridge answers as `<new label>.local` from now on,
    /// over mDNS and in its certificates, rather than only once the next link is handed out
    /// (when the certificates would name a host that mDNS does not announce). In the
    /// background, after the config lock is released; it reads the name then, so of two
    /// quick renames the last one wins. Without a runtime (nothing is running) there is
    /// nothing to move: the next start uses the new name.
    fn follow_device_name(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let slot = self.bridge.clone();
        let state = self.state.clone();
        runtime.spawn(async move {
            let slot = slot.lock().await;
            if slot.is_some() {
                let addresses = crate::lan::lan_ipv4_addresses();
                bridge::cover_addresses(&state, slot.as_ref(), &addresses).await;
            }
        });
    }

    /// Gracefully stop the LAN bridge (incl. mDNS) and close the iroh endpoint and blob store.
    /// Call before process exit; dropping the service without this aborts QUIC connections
    /// ungracefully. Idempotent.
    pub async fn shutdown(&self) {
        // What was collected since the last send; bounded by the client's short timeout.
        self.state.telemetry.flush().await;
        self.stop_bridge().await;
        // While the node still knows where they were.
        self.remember_peer_addresses().await;
        if let Err(err) = self.p2p.shutdown().await {
            warn!(%err, "P2P node did not shut down cleanly");
        }
        self.state.shares.serving.close_all();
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

    /// Write the diagnostics bundle (see `diagnostics.rs` for what is in it, and what is
    /// scrubbed from it). Returns its size.
    ///
    /// Blocking (it reads the logs and writes a zip): from async code, or a UI command, use
    /// [`export_diagnostics_async`](Self::export_diagnostics_async).
    pub fn export_diagnostics(&self, dest_zip: &Path) -> anyhow::Result<u64> {
        write_bundle(
            &self.state.data_dir,
            &self.config(),
            &self.diagnostic_facts(),
            dest_zip,
        )
    }

    /// [`export_diagnostics`](Self::export_diagnostics) on the blocking pool, so that
    /// neither a runtime worker nor the UI thread waits for the files (BC-28).
    pub async fn export_diagnostics_async(&self, dest_zip: PathBuf) -> anyhow::Result<u64> {
        let facts = self.diagnostic_facts();
        let (data_dir, config) = (self.state.data_dir.clone(), self.config());
        tokio::task::spawn_blocking(move || write_bundle(&data_dir, &config, &facts, &dest_zip))
            .await?
    }

    /// Hash a share password for a [`SharePolicy`](lightning_proto::SharePolicy) on the
    /// blocking pool. Argon2 takes tens of milliseconds and a block of memory by design;
    /// on a runtime worker or the UI thread that is a stall (BC-28).
    pub async fn hash_share_password(password: String) -> anyhow::Result<String> {
        tokio::task::spawn_blocking(move || lightning_crypto::hash_password(&password))
            .await?
            .map_err(|err| anyhow::anyhow!("could not hash the password: {err}"))
    }

    fn diagnostic_facts(&self) -> DiagnosticFacts {
        let db = &self.state.db;
        DiagnosticFacts {
            node_id: Some(self.node_id()),
            schema_version: db.schema_version().ok(),
            startup_notices: self.startup_notices(),
            shares: db.list_shares().unwrap_or_default(),
            transfers: db.list_transfers(500).unwrap_or_default(),
            devices: db.list_devices().unwrap_or_default(),
            clipboard: db.list_clipboard(10_000).unwrap_or_default(),
            outbox: db.list_outbox(None).unwrap_or_default(),
            contacts: db.list_contacts().unwrap_or_default(),
            network: serde_json::to_value(self.state.net.env.diagnostics()).ok(),
        }
    }
}

/// A data directory this process has taken for itself, with its settings and database
/// read, and what had to be repaired to read them.
struct OwnedDataDir {
    instance: InstanceLock,
    config: AppConfig,
    db: StateDb,
    notices: Vec<StartupNotice>,
}

impl OwnedDataDir {
    /// Make the directory private, lock it, then load: nothing is written, repaired or moved
    /// before the lock is held.
    fn take(data_dir: &Path) -> anyhow::Result<Self> {
        crate::private_files::secure_data_dir(data_dir)?;
        let instance = InstanceLock::acquire(data_dir)?;
        // Never fails on the file's contents: a damaged config is recovered and reported.
        let loaded = AppConfig::load(data_dir);
        let mut notices: Vec<StartupNotice> = loaded
            .recovery
            .map(StartupNotice::ConfigRecovered)
            .into_iter()
            .collect();
        let opened = StateDb::open_or_set_aside(data_dir.join("lightning.db"))?;
        notices.extend(
            opened
                .set_aside
                .map(|backup_path| StartupNotice::StateDbRecovered { backup_path }),
        );
        Ok(Self {
            instance,
            config: loaded.config,
            db: opened.db,
            notices,
        })
    }
}

/// Merge `patch` into `target`: objects key by key, anything else replaces.
fn merge_json(target: &mut serde_json::Value, patch: serde_json::Value) {
    match (target, patch) {
        (serde_json::Value::Object(target), serde_json::Value::Object(patch)) => {
            for (key, value) in patch {
                merge_json(target.entry(key).or_insert(serde_json::Value::Null), value);
            }
        }
        (target, patch) => *target = patch,
    }
}

/// How the production node finds peers. A relay URL that cannot work is left out and
/// reported: it is free text in Settings, and iroh refuses to start on one it cannot parse,
/// which used to keep the app from ever launching again.
fn production_discovery(
    config: &AppConfig,
    net: &NetEnv,
) -> (DiscoveryConfig, Option<StartupNotice>) {
    let (relays, notice) = match config.network.relay_choice() {
        Ok(relays) => (relays, None),
        Err(usable) => {
            warn!("ignoring relay URLs from the settings that cannot work");
            (usable, Some(StartupNotice::RelayUrlIgnored))
        }
    };
    let discovery = DiscoveryConfig::Production {
        relays,
        lan_discovery: config.network.lan_discovery,
        net: Some(net.clone()),
    };
    (discovery, notice)
}
