use crate::state::CoreState;
use async_trait::async_trait;
use chrono::Utc;
use lightning_bridge::{
    BridgeDelegate, ClaimRefused, ClaimedPairing, PairingClaim, SetupDownload, TransferSession,
};
use lightning_proto::{ClipboardItem, OutboxItem, TrustedDevice};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

/// Answers the LAN bridge's questions about phones, clipboard and files. Dispatch only: the
/// logic lives with the feature it belongs to, as `impl CoreState` blocks under `service/`.
pub(crate) struct CoreBridgeDelegate {
    state: Arc<CoreState>,
}

impl CoreBridgeDelegate {
    pub(crate) fn new(state: Arc<CoreState>) -> Self {
        Self { state }
    }
}

#[async_trait]
impl BridgeDelegate for CoreBridgeDelegate {
    fn device_name(&self) -> String {
        self.state
            .config
            .read()
            .expect("cfg lock")
            .device_name
            .clone()
    }

    fn save_dir(&self) -> PathBuf {
        self.state
            .config
            .read()
            .expect("cfg lock")
            .download_dir
            .clone()
    }

    fn accepts_connections_on(&self, local: IpAddr) -> bool {
        self.state.bridge.accepts_connections_on(local)
    }

    fn lan_addresses(&self) -> Vec<IpAddr> {
        self.state
            .bridge
            .lan_addresses()
            .into_iter()
            .map(IpAddr::V4)
            .collect()
    }

    fn pairing_open(&self) -> bool {
        self.state.pairing_open()
    }

    async fn claim_pairing(&self, claim: PairingClaim) -> Result<ClaimedPairing, ClaimRefused> {
        self.state.claim_phone_pairing(claim)
    }

    async fn relink_code(&self, device: &TrustedDevice) -> Option<String> {
        self.state.relink_code_for(device)
    }

    fn setup_downloads_open(&self) -> bool {
        self.state.setup_downloads_open()
    }

    fn redeem_setup_download(&self, token: &str) -> Option<SetupDownload> {
        self.state.redeem_setup_download(token)
    }

    async fn verify_token(&self, token: &str) -> Option<TrustedDevice> {
        self.state.authenticate_bridge_token(token)
    }

    async fn find_device_by_id(&self, id: Uuid) -> Option<TrustedDevice> {
        self.state.db.find_device_by_id(id).ok().flatten()
    }

    async fn device_seen(&self, device: &TrustedDevice) -> Option<TrustedDevice> {
        self.state.mark_device_seen(device.id, Utc::now())
    }

    async fn get_latest_clipboard(&self) -> Option<ClipboardItem> {
        self.state.latest_clipboard()
    }

    async fn on_incoming_clipboard(
        &self,
        device: &TrustedDevice,
        item: ClipboardItem,
    ) -> Result<(), String> {
        self.state.accept_bridge_clipboard(device, item)
    }

    fn begin_upload(&self, _device: &TrustedDevice, file_name: &str) -> Box<dyn TransferSession> {
        self.state.begin_bridge_upload(file_name)
    }

    async fn list_outbox(&self, device: &TrustedDevice) -> Vec<OutboxItem> {
        self.state.outbox_for_device(device.id)
    }

    fn begin_outbox_download(
        &self,
        _device: &TrustedDevice,
        item: &OutboxItem,
    ) -> Box<dyn TransferSession> {
        self.state.begin_outbox_download(item)
    }

    async fn dismiss_outbox_item(&self, device: &TrustedDevice, id: Uuid) -> bool {
        self.state.dismiss_outbox_item(device.id, id)
    }
}
