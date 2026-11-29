//! Running the LAN bridge: when it listens, what state it is in, and the transfers that go
//! through it.
//!
//! The bridge is an open port, so it is not opened before it is needed. With the LAN service
//! enabled it starts at launch only when a phone is already paired; otherwise it stays
//! [`BridgeStatus::Idle`] and pairing the first phone starts it. A start that fails is not
//! papered over with another port (paired phones have the port in their address): it is
//! reported as [`BridgeStatus::Failed`], pairing refuses with the same code, and the next
//! pairing attempt or [`LightningService::restart_bridge`] tries again.

use super::transfers::{ActiveTransfer, SpeedMeter};
use super::LightningService;
use crate::delegates::CoreBridgeDelegate;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use lightning_bridge::{
    start_bridge, BridgeError, BridgeHandle, BridgeLimits, BridgeStartOptions, TransferSession,
};
use lightning_net::{ProgressStage, TransferProgress};
use lightning_proto::{ChannelKind, OutboxItem, TransferDirection};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};
use tracing::warn;
use uuid::Uuid;

/// How long the list of this machine's LAN addresses is reused before it is read again.
const LAN_ADDRESSES_TTL: Duration = Duration::from_secs(5);

/// What the LAN bridge is doing, for the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BridgeStatus {
    /// The LAN service is switched off in the settings.
    Disabled,
    /// Enabled, but not listening: no phone is paired yet. Pairing one starts it.
    Idle,
    Running {
        port: u16,
        tls_enabled: bool,
        /// SHA-256 of the certificate's public key, colon hex (what a browser's certificate
        /// viewer shows as the public key fingerprint). Stays the same when the certificate
        /// is re-issued for new addresses.
        tls_fingerprint: Option<String>,
        /// Whether the phone web page works in this mode. Over plain HTTP it does not,
        /// unless bearer tokens over HTTP were explicitly allowed.
        web_page_enabled: bool,
        /// The stored TLS key could not be used and was replaced on this start: phones that
        /// installed or pinned the old one have to trust the new one.
        tls_certificate_replaced: bool,
    },
    /// It should be listening and is not. `code` is one of the `bridge_*` error codes.
    Failed { code: ErrorCode, message: String },
}

/// What the bridge feature keeps in [`CoreState`].
pub(crate) struct BridgeState {
    status: RwLock<BridgeStatus>,
    /// `false` for a service that was started without a bridge at all.
    allowed: bool,
    /// The address the listener binds. Every interface in production (connections are then
    /// filtered by the address they arrived on), loopback for services started with explicit
    /// options, so tests never listen on the real network.
    bind_ip: IpAddr,
    lan_addresses: Mutex<Option<(Instant, Vec<Ipv4Addr>)>>,
}

impl BridgeState {
    pub(crate) fn new(allowed: bool, bind_ip: IpAddr) -> Self {
        Self {
            status: RwLock::new(BridgeStatus::Disabled),
            allowed,
            bind_ip,
            lan_addresses: Mutex::new(None),
        }
    }

    fn status(&self) -> BridgeStatus {
        self.status
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether a connection that arrived on local address `local` is served: loopback, and
    /// the addresses of this machine's own LAN interfaces, which are exactly the ones pairing
    /// links are made for. Not a public address, a VPN or a container bridge.
    pub(crate) fn accepts_connections_on(&self, local: IpAddr) -> bool {
        let IpAddr::V4(local) = local else {
            return local.is_loopback();
        };
        if local.is_loopback() {
            return true;
        }
        let addresses = self.lan_addresses();
        if addresses.is_empty() {
            // The interfaces could not be listed (or none looks like a LAN): fall back to
            // what any private network looks like rather than serving nobody.
            return local.is_private();
        }
        addresses.contains(&local)
    }

    /// This machine's LAN addresses, read again at most every [`LAN_ADDRESSES_TTL`].
    pub(crate) fn lan_addresses(&self) -> Vec<Ipv4Addr> {
        let mut cached = self
            .lan_addresses
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match cached.as_ref() {
            Some((read_at, addresses)) if read_at.elapsed() < LAN_ADDRESSES_TTL => {
                addresses.clone()
            }
            _ => {
                let addresses = crate::lan::lan_ipv4_addresses();
                *cached = Some((Instant::now(), addresses.clone()));
                addresses
            }
        }
    }
}

/// A running bridge, as pairing needs it.
pub(super) struct RunningBridge {
    pub(super) port: u16,
    pub(super) tls_enabled: bool,
    pub(super) tls_fingerprint: Option<String>,
    /// The key pin native clients compare, for the pairing links.
    pub(super) tls_pin: Option<String>,
    pub(super) web_page_enabled: bool,
}

impl RunningBridge {
    pub(super) fn scheme(&self) -> &'static str {
        if self.tls_enabled {
            "https"
        } else {
            "http"
        }
    }
}

/// Make the bridge's certificate name `addresses` and the device's current name before links
/// to them are handed out (the mDNS announcement follows the name too). A failure only costs
/// a name mismatch in browsers, which warn about the certificate anyway, so it is logged
/// rather than refusing to pair.
///
/// When this re-issues the root (the device was renamed) after an iPhone setup profile went
/// out, the frontend is told at once ([`AppEvent::IosProfileOutdated`]), not only at the
/// next start.
pub(super) async fn cover_addresses(
    state: &CoreState,
    handle: Option<&BridgeHandle>,
    addresses: &[Ipv4Addr],
) {
    let Some(handle) = handle else {
        return;
    };
    let device_name = state.config.read().expect("cfg lock").device_name.clone();
    let addresses = addresses.iter().copied().map(IpAddr::V4).collect();
    let was_outdated = handle.ios_profile_outdated();
    if let Err(err) = handle.cover_addresses(&device_name, addresses).await {
        warn!(%err, "could not re-issue the bridge certificate for the current addresses");
    }
    if !was_outdated && handle.ios_profile_outdated() {
        let _ = state.events.send(AppEvent::IosProfileOutdated);
    }
}

impl LightningService {
    /// What the LAN bridge is doing right now. Changes are also sent as
    /// [`AppEvent::BridgeStatus`].
    pub fn bridge_status(&self) -> BridgeStatus {
        self.state.bridge.status()
    }

    /// Stop the bridge and start it again with the current settings. For the UI to call
    /// after the user changed the port or another `bridge.*` setting, or to retry after a
    /// failed start.
    pub async fn restart_bridge(&self) -> BridgeStatus {
        let mut slot = self.bridge.lock().await;
        let was_running = slot.is_some();
        if let Some(handle) = slot.take() {
            handle.shutdown().await;
        }
        let status = if was_running || self.has_bridge_phones() {
            self.start_listener(&mut slot).await
        } else {
            self.resting_status()
        };
        self.set_bridge_status(status)
    }

    /// At launch: listen only if a phone is already paired.
    pub(super) async fn start_bridge_at_launch(&self) {
        let mut slot = self.bridge.lock().await;
        let status = if self.has_bridge_phones() {
            self.start_listener(&mut slot).await
        } else {
            self.resting_status()
        };
        self.set_bridge_status(status);
    }

    /// The running bridge in `slot` (the locked [`LightningService::bridge`]), started now if
    /// it is not running yet. Fails with a `bridge_*` code when the LAN service is switched
    /// off or cannot listen.
    pub(super) async fn ensure_bridge_running_in(
        &self,
        slot: &mut Option<BridgeHandle>,
    ) -> anyhow::Result<RunningBridge> {
        if slot.is_none() {
            let status = self.start_listener(slot).await;
            self.set_bridge_status(status);
        }
        match (slot.as_ref(), self.bridge_status()) {
            (
                Some(handle),
                BridgeStatus::Running {
                    port,
                    tls_enabled,
                    tls_fingerprint,
                    web_page_enabled,
                    ..
                },
            ) => Ok(RunningBridge {
                port,
                tls_enabled,
                tls_fingerprint,
                tls_pin: handle.tls_pin.clone(),
                web_page_enabled,
            }),
            (_, BridgeStatus::Failed { code, message }) => Err(AppError::new(code, message).into()),
            _ => Err(AppError::new(
                ErrorCode::BridgeDisabled,
                "the LAN service is switched off in the settings",
            )
            .into()),
        }
    }

    /// Stop the bridge if nothing needs it: no phone is paired, no pairing code is waiting
    /// and no iPhone setup guide is open. For after a code expired or was withdrawn, a guide
    /// closed, or the last phone was removed.
    pub async fn stop_bridge_if_unused(&self) -> BridgeStatus {
        let mut slot = self.bridge.lock().await;
        self.stop_if_unused_in(&mut slot).await;
        self.bridge_status()
    }

    pub(super) async fn stop_if_unused_in(&self, slot: &mut Option<BridgeHandle>) {
        if slot.is_none() {
            return;
        }
        let unused = self.state.pairing.idle_and(|| {
            !self.state.ios_setup.is_open(Instant::now()) && !self.has_bridge_phones()
        });
        if !unused {
            return;
        }
        if let Some(handle) = slot.take() {
            handle.shutdown().await;
        }
        let status = self.resting_status();
        self.set_bridge_status(status);
    }

    pub(super) async fn stop_bridge(&self) {
        if let Some(handle) = self.bridge.lock().await.take() {
            handle.shutdown().await;
        }
    }

    fn has_bridge_phones(&self) -> bool {
        self.state
            .db
            .list_devices()
            .is_ok_and(|devices| devices.iter().any(|d| d.bridge_token_hash.is_some()))
    }

    fn bridge_wanted(&self) -> bool {
        self.state.bridge.allowed && self.config().bridge.enabled
    }

    /// The status of a bridge that is not listening and has not failed.
    fn resting_status(&self) -> BridgeStatus {
        if self.bridge_wanted() {
            BridgeStatus::Idle
        } else {
            BridgeStatus::Disabled
        }
    }

    async fn start_listener(&self, slot: &mut Option<BridgeHandle>) -> BridgeStatus {
        if !self.bridge_wanted() {
            return BridgeStatus::Disabled;
        }
        let config = self.config().bridge;
        let options = BridgeStartOptions {
            bind_addr: SocketAddr::new(self.state.bridge.bind_ip, config.port),
            enable_mdns: config.enable_mdns,
            enable_tls: config.enable_tls,
            tls_cert_dir: Some(self.state.data_dir.join("tls")),
            desktop_id: self.desktop_id(),
            allow_insecure_http_bearer: config.allow_insecure_http_bearer,
            limits: BridgeLimits::default(),
        };
        let delegate = Arc::new(CoreBridgeDelegate::new(self.state.clone()));
        match start_bridge(options, delegate).await {
            Ok(handle) => {
                let status = BridgeStatus::Running {
                    port: handle.local_addr.port(),
                    tls_enabled: handle.tls_enabled,
                    tls_fingerprint: handle.tls_fingerprint.clone(),
                    web_page_enabled: handle.web_page_enabled,
                    tls_certificate_replaced: handle.tls_certificate_replaced,
                };
                *slot = Some(handle);
                status
            }
            Err(err) => {
                let failure = bridge_start_failure(&err, config.port);
                warn!(%err, code = %failure.code, "the LAN bridge could not start");
                BridgeStatus::Failed {
                    code: failure.code,
                    message: failure.message,
                }
            }
        }
    }

    fn set_bridge_status(&self, status: BridgeStatus) -> BridgeStatus {
        let changed = {
            let mut current = self
                .state
                .bridge
                .status
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let changed = *current != status;
            *current = status.clone();
            changed
        };
        if changed {
            let _ = self.state.events.send(AppEvent::BridgeStatus {
                status: status.clone(),
            });
        }
        status
    }
}

/// Why the bridge did not start, in terms the user can act on.
fn bridge_start_failure(err: &BridgeError, port: u16) -> AppError {
    use std::io::ErrorKind;
    match err {
        // `PermissionDenied` is what Windows answers for a port inside a range that Hyper-V
        // or WSL reserved: just as unavailable as one another program holds.
        BridgeError::Bind(io)
            if matches!(io.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied) =>
        {
            AppError::new(
                ErrorCode::BridgePortUnavailable,
                format!("port {port} cannot be used: another program holds it or the system reserves it"),
            )
        }
        other => AppError::new(ErrorCode::BridgeUnavailable, other.to_string()),
    }
}

/// A file moving through the bridge, as Activity and the active-transfer count see it. The
/// row opens when the transfer starts and closes with its real outcome; dropped without one
/// (the phone went away, the app is quitting) [`ActiveTransfer`] closes it as interrupted, or
/// as cancelled when `cancel_transfer` stopped it: the bridge watches the session's cancel
/// signal, stops the bytes, removes a partial upload and drops the session.
struct BridgeTransfer {
    transfer: ActiveTransfer,
    /// For a download: the outbox item being fetched.
    outbox: Option<(Arc<CoreState>, Uuid)>,
    /// For a download of a file that still exists on this machine: where it is.
    source_path: Option<PathBuf>,
    /// The size, where it is known before the bytes arrive (a download of a queued item).
    total_bytes: u64,
    meter: SpeedMeter,
}

impl BridgeTransfer {
    fn new(transfer: ActiveTransfer) -> Self {
        Self {
            transfer,
            outbox: None,
            source_path: None,
            total_bytes: 0,
            meter: SpeedMeter::default(),
        }
    }
}

impl TransferSession for BridgeTransfer {
    fn progress(&mut self, bytes: u64) {
        let progress = TransferProgress {
            stage: ProgressStage::Transferring,
            bytes_done: bytes,
            total_bytes: self.total_bytes.max(bytes),
            channel: ChannelKind::LanBridge,
            ..TransferProgress::default()
        };
        self.transfer.report(&progress, &mut self.meter);
    }

    fn complete(self: Box<Self>, bytes: u64, saved_path: Option<PathBuf>) {
        if let Some((state, item_id)) = &self.outbox {
            state.count_outbox_download(*item_id);
        }
        self.transfer.complete(
            bytes,
            ChannelKind::LanBridge,
            None,
            saved_path.or(self.source_path),
        );
    }

    fn cancel_signal(&self) -> tokio_util::sync::CancellationToken {
        self.transfer.cancel_signal()
    }

    fn fail(self: Box<Self>, error: std::io::Error) {
        if self.transfer.cancel_signal().is_cancelled() {
            // Whatever went wrong after the user cancelled, the cancel is what stopped it.
            self.transfer
                .fail(&AppError::new(ErrorCode::Cancelled, "cancelled").into());
        } else {
            self.transfer.fail(&anyhow::Error::from(error));
        }
    }
}

impl CoreState {
    /// A bridge-paired phone started uploading `file_name`.
    pub(crate) fn begin_bridge_upload(
        self: &Arc<Self>,
        file_name: &str,
    ) -> Box<dyn TransferSession> {
        Box::new(BridgeTransfer::new(ActiveTransfer::begin_on_bridge(
            self,
            TransferDirection::Receive,
            file_name,
        )))
    }

    /// A phone started downloading a queued item. It counts as downloaded when the session
    /// completes, i.e. when the last byte has been sent, not before.
    pub(crate) fn begin_outbox_download(
        self: &Arc<Self>,
        item: &OutboxItem,
    ) -> Box<dyn TransferSession> {
        Box::new(BridgeTransfer {
            outbox: Some((self.clone(), item.id)),
            source_path: (!item.is_temp_archive).then(|| item.path.clone()),
            total_bytes: item.size_bytes,
            ..BridgeTransfer::new(ActiveTransfer::begin_on_bridge(
                self,
                TransferDirection::Send,
                item.name.as_str(),
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_status_serializes_for_the_frontend() {
        let json = |status: &BridgeStatus| serde_json::to_value(status).unwrap();
        assert_eq!(
            json(&BridgeStatus::Disabled),
            serde_json::json!({"state": "disabled"})
        );
        assert_eq!(
            json(&BridgeStatus::Idle),
            serde_json::json!({"state": "idle"})
        );
        assert_eq!(
            json(&BridgeStatus::Running {
                port: 53318,
                tls_enabled: true,
                tls_fingerprint: Some("ab".into()),
                web_page_enabled: true,
                tls_certificate_replaced: false,
            }),
            serde_json::json!({
                "state": "running",
                "port": 53318,
                "tls_enabled": true,
                "tls_fingerprint": "ab",
                "web_page_enabled": true,
                "tls_certificate_replaced": false,
            })
        );
        assert_eq!(
            json(&BridgeStatus::Failed {
                code: ErrorCode::BridgePortUnavailable,
                message: "port 53318 cannot be used".into(),
            }),
            serde_json::json!({
                "state": "failed",
                "code": "bridge_port_unavailable",
                "message": "port 53318 cannot be used",
            })
        );
    }

    #[test]
    fn a_taken_or_reserved_port_is_told_apart_from_other_failures() {
        let code = |err: BridgeError| bridge_start_failure(&err, 53318).code;
        let bind = |kind: std::io::ErrorKind| BridgeError::Bind(kind.into());
        assert_eq!(
            code(bind(std::io::ErrorKind::AddrInUse)),
            ErrorCode::BridgePortUnavailable
        );
        assert_eq!(
            code(bind(std::io::ErrorKind::PermissionDenied)),
            ErrorCode::BridgePortUnavailable
        );
        assert_eq!(
            code(bind(std::io::ErrorKind::AddrNotAvailable)),
            ErrorCode::BridgeUnavailable
        );
        assert_eq!(
            code(BridgeError::Tls("no".into())),
            ErrorCode::BridgeUnavailable
        );
    }

    #[test]
    fn only_loopback_and_lan_addresses_are_served() {
        let bridge = BridgeState::new(true, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert!(bridge.accepts_connections_on("127.0.0.1".parse().unwrap()));
        assert!(bridge.accepts_connections_on("::1".parse().unwrap()));
        // Public and carrier-grade NAT (VPN) addresses are never LAN addresses.
        assert!(!bridge.accepts_connections_on("8.8.8.8".parse().unwrap()));
        assert!(!bridge.accepts_connections_on("100.64.0.1".parse().unwrap()));
        assert!(!bridge.accepts_connections_on("2001:db8::1".parse().unwrap()));
        // Whatever this machine's LAN addresses are, each one is served.
        for ip in crate::lan::lan_ipv4_addresses() {
            assert!(bridge.accepts_connections_on(IpAddr::V4(ip)));
        }
    }
}
