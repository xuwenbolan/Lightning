//! State shared by [`LightningService`](crate::LightningService) and the delegates.
//!
//! The delegates are handed to `P2pNode::start` and `start_bridge` before the service exists,
//! so they cannot call into it. Everything both sides need lives here, and logic that both sides
//! run is written as `impl CoreState` blocks next to the feature it belongs to
//! (`service/authorize.rs`, `service/clipboard_sync.rs`, ...), never in the delegates themselves.

use crate::config::AppConfig;
use crate::events::{AppEvent, StartupNotice};
use crate::service::authorize::SharesState;
use crate::service::bridge::BridgeState;
use crate::service::clipboard_sync::ClipboardState;
use crate::service::cloud::CloudState;
use crate::service::contacts::PeopleState;
use crate::service::devices::DevicesState;
use crate::service::ios_setup::IosSetupState;
use crate::service::network::NetState;
use crate::service::offers::OffersState;
use crate::service::pairing::PairingState;
use crate::service::storage::StorageState;
use crate::service::transfers::TransfersState;
use crate::telemetry::TelemetrySink;
use lightning_net::DataAccessAuthorizer;
use lightning_secrets::SecretStore;
use lightning_storage::StateDb;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use tokio::sync::broadcast;

pub(crate) struct CoreState {
    pub(crate) data_dir: PathBuf,
    pub(crate) config: Arc<RwLock<AppConfig>>,
    pub(crate) db: StateDb,
    pub(crate) authorizer: Arc<DataAccessAuthorizer>,
    pub(crate) telemetry: Arc<dyn TelemetrySink>,
    pub(crate) events: broadcast::Sender<AppEvent>,
    /// Passwords of the storage backends (see `service/storage.rs`).
    pub(crate) secrets: SecretStore,
    /// Set once by `LightningService::start`; empty for services started with explicit options.
    pub(crate) startup_notices: OnceLock<Vec<StartupNotice>>,

    // What one feature alone needs to remember. Each struct is defined in that feature's file
    // under `service/`, so a feature gains state by editing its own file, not this one or
    // the wiring in `service/mod.rs`. A feature that has none yet (shares, pairing, outbox)
    // adds its struct the same way when it first needs one.
    pub(crate) shares: SharesState,
    pub(crate) transfers: TransfersState,
    pub(crate) devices: DevicesState,
    pub(crate) people: PeopleState,
    pub(crate) offers: OffersState,
    pub(crate) clipboard: ClipboardState,
    pub(crate) bridge: BridgeState,
    pub(crate) pairing: PairingState,
    pub(crate) cloud: CloudState,
    pub(crate) storage: StorageState,
    pub(crate) net: NetState,
    pub(crate) ios_setup: IosSetupState,
}

impl CoreState {
    pub(crate) fn config(&self) -> AppConfig {
        self.config.read().expect("cfg lock").clone()
    }
}
