//! What the bridge asks the application. The bridge knows nothing about the database or the
//! configuration: every decision that needs them is a call on [`BridgeDelegate`].

use async_trait::async_trait;
use lightning_proto::{ClipboardItem, DevicePlatform, OutboxItem, TrustedDevice};
use std::net::IpAddr;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[async_trait]
pub trait BridgeDelegate: Send + Sync {
    fn device_name(&self) -> String;
    fn save_dir(&self) -> PathBuf;

    /// Whether a connection that arrived on local address `local` is served at all. The
    /// listener is bound to every interface; this is what keeps it off the ones that are not
    /// the user's own network (a public address, a VPN). Checked before a byte is read.
    fn accepts_connections_on(&self, local: IpAddr) -> bool {
        match local {
            IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
            IpAddr::V6(ip) => ip.is_loopback(),
        }
    }

    /// This machine's LAN addresses: the ones phones are given to reach the bridge. The TLS
    /// certificate is kept naming them (and any other local address a connection arrives on).
    fn lan_addresses(&self) -> Vec<IpAddr> {
        Vec::new()
    }

    /// Whether a pairing code is waiting to be claimed. While none is, the pairing route
    /// does not exist for the network: it answers like any unknown path.
    fn pairing_open(&self) -> bool {
        false
    }

    /// A phone presents a pairing code. On success the application has created (or, for a
    /// re-link, re-keyed) the device and hands back its long-lived credentials, which the
    /// phone receives exactly once, in this response.
    async fn claim_pairing(&self, _claim: PairingClaim) -> Result<ClaimedPairing, ClaimRefused> {
        Err(ClaimRefused::Invalid)
    }

    /// The signed-in phone `device` asks for a one-time code that re-links itself (as the
    /// desktop's "show the QR again" does), to carry its pairing to another origin of this
    /// bridge: its page was opened by address and moves to the `.local` name. The code is
    /// claimed through `POST /api/v1/pair` like any other; `None`: refused. A secret: never
    /// log it.
    async fn relink_code(&self, _device: &TrustedDevice) -> Option<String> {
        None
    }

    /// Whether the desktop is showing an iPhone setup guide, whose one-time downloads
    /// (`GET /api/v1/setup/{token}`) can be fetched. While it is not, the route does not
    /// exist for the network.
    fn setup_downloads_open(&self) -> bool {
        false
    }

    /// Spend the one-time setup download `token`: the file it stands for, or `None` when
    /// there is no such token (never issued, expired, already used). A secret: never log it.
    fn redeem_setup_download(&self, _token: &str) -> Option<SetupDownload> {
        None
    }

    /// The paired phone a bearer token belongs to. Also the phone's sign of life.
    async fn verify_token(&self, token: &str) -> Option<TrustedDevice>;
    async fn find_device_by_id(&self, id: Uuid) -> Option<TrustedDevice>;
    /// `device` proved who it is without its bearer token (a signed request, a download
    /// link). Returns the device as stored now, or `None` if it has been unpaired since it was
    /// looked up, in which case the request is refused.
    async fn device_seen(&self, device: &TrustedDevice) -> Option<TrustedDevice> {
        self.find_device_by_id(device.id).await
    }

    async fn get_latest_clipboard(&self) -> Option<ClipboardItem>;
    async fn on_incoming_clipboard(
        &self,
        device: &TrustedDevice,
        item: ClipboardItem,
    ) -> Result<(), String>;

    /// `device` started uploading a file. The session is told how the upload ends; dropping
    /// it without either call means the upload was interrupted.
    fn begin_upload(&self, _device: &TrustedDevice, _file_name: &str) -> Box<dyn TransferSession> {
        Box::new(UntrackedTransfer)
    }

    /// Files the desktop queued for `device`, newest first.
    async fn list_outbox(&self, _device: &TrustedDevice) -> Vec<OutboxItem> {
        Vec::new()
    }
    /// One queued item, only if it belongs to `device`.
    async fn get_outbox_item(&self, device: &TrustedDevice, id: Uuid) -> Option<OutboxItem> {
        self.list_outbox(device)
            .await
            .into_iter()
            .find(|item| item.id == id)
    }
    /// `device` started downloading a queued item. Completed once its last byte has been
    /// sent; dropped without that, the download did not finish.
    fn begin_outbox_download(
        &self,
        _device: &TrustedDevice,
        _item: &OutboxItem,
    ) -> Box<dyn TransferSession> {
        Box::new(UntrackedTransfer)
    }
    /// `device` no longer wants a queued item. Returns whether there was such an item.
    async fn dismiss_outbox_item(&self, _device: &TrustedDevice, _id: Uuid) -> bool {
        false
    }
}

/// A file handed out once by `GET /api/v1/setup/{token}`.
#[derive(Debug, Clone)]
pub struct SetupDownload {
    /// What the phone saves it as.
    pub file_name: String,
    pub content_type: String,
    pub body: Vec<u8>,
    /// It is the setup profile, carrying the root whose SHA-256 (colon hex, as
    /// `BridgeHandle::ca_fingerprint`) this is: once it has gone out, a later change of the
    /// root means that iPhone has to install a new one. Recorded only if it is still the
    /// current root when the profile is downloaded.
    pub installs_root: Option<String>,
}

/// What a phone sends to claim a pairing code.
#[derive(Debug, Clone)]
pub struct PairingClaim {
    /// The one-time code from the QR. A secret: never log it.
    pub code: String,
    /// What the phone calls itself, if it said. Untrusted; the desktop's own name for it wins.
    pub device_name: Option<String>,
    pub platform: Option<DevicePlatform>,
    /// Where the claim came from, for the desktop to show next to "paired".
    pub remote: IpAddr,
}

/// What a successful claim hands the phone, once.
#[derive(Debug, Clone)]
pub struct ClaimedPairing {
    pub device: TrustedDevice,
    /// The bearer token. Only its hash is stored.
    pub token: String,
    /// The 32-byte device key for the signed channel, hex.
    pub device_key_hex: String,
    /// The code re-linked a phone that was already paired (same id, queue and settings).
    pub relinked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimRefused {
    /// No such code: never issued, expired, cancelled, already used, or the phone it was
    /// meant to re-link has been removed. Deliberately one answer for all of them.
    Invalid,
    /// The code was good but the device could not be stored. The code is spent.
    Failed,
}

/// One file on its way through the bridge, as the application follows it. Exactly one of
/// [`complete`](Self::complete) and [`fail`](Self::fail) ends it; a session that is dropped
/// without either was interrupted (the phone went away, the app is shutting down), and the
/// implementation records that in its `Drop`.
///
/// The user can stop a transfer on the desktop: the application fires the session's
/// [`cancel_signal`](Self::cancel_signal). The bridge then stops moving bytes, removes what
/// an upload had written, never completes the session, drops it (promptly, also while no
/// request is running for it), and answers the phone `410 {"error":"cancelled_by_desktop"}`
/// (for a resumable upload, also every later request for it: it cannot be resumed). A
/// session dropped after its signal fired was cancelled, not interrupted, and the
/// implementation records it so.
pub trait TransferSession: Send {
    /// Bytes moved so far. Called a few times per second at most.
    fn progress(&mut self, _bytes: u64) {}
    /// Fires when the user cancels this transfer on the desktop. The default never fires.
    fn cancel_signal(&self) -> CancellationToken {
        CancellationToken::new()
    }
    /// All `bytes` arrived. For an upload, `saved_path` is where the file now is.
    fn complete(self: Box<Self>, bytes: u64, saved_path: Option<PathBuf>);
    /// The transfer stopped for a reason on this side (disk full, no write permission).
    fn fail(self: Box<Self>, error: std::io::Error);
}

/// The session of a delegate that does not follow transfers.
struct UntrackedTransfer;

impl TransferSession for UntrackedTransfer {
    fn complete(self: Box<Self>, _bytes: u64, _saved_path: Option<PathBuf>) {}
    fn fail(self: Box<Self>, _error: std::io::Error) {}
}
