use super::devices::TrustedBack;
use super::LightningService;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::clipboard::watch::{Observation, Watcher};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::clipboard::ClipboardSource;
use crate::clipboard::{ClipboardEchoGuard, CopyKind, SystemClipboard, MAX_CLIPBOARD_TEXT_BYTES};
use crate::config::AppConfig;
use crate::events::AppEvent;
use crate::state::CoreState;
use crate::util::join_all;
use chrono::Utc;
use lightning_proto::{ClipboardItem, ClipboardKind, ControlMessage, TrustedDevice};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tracing::warn;
use uuid::Uuid;

/// How often the system clipboard is looked at. A look is one counter read on macOS, Windows
/// and X11 with XFixes; the content is read only after it changed.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const CLIPBOARD_POLL: Duration = Duration::from_millis(700);
const CLIPBOARD_PUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// What clipboard sync keeps in [`CoreState`].
pub(crate) struct ClipboardState {
    /// Tells a copy made here from one that just arrived from another device.
    pub(crate) echo_guard: ClipboardEchoGuard,
    /// Where text from other devices is put.
    pub(crate) system: SystemClipboard,
    /// The clipboard holds something the history does not have and must not get (a secret,
    /// an image, a token Lightning copied for the user...). While it does, a phone asking
    /// for the latest copy gets nothing rather than an older entry.
    pub(crate) unrecorded: AtomicBool,
    /// A watcher thread is running.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(crate) watching: AtomicBool,
}

impl ClipboardState {
    pub(crate) fn new(config: &AppConfig, system: SystemClipboard) -> Self {
        Self {
            echo_guard: ClipboardEchoGuard::for_device(config.device_id.to_string()),
            system,
            unrecorded: AtomicBool::new(false),
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            watching: AtomicBool::new(false),
        }
    }
}

/// What became of a copy made on this device.
enum LocalCopy {
    /// Added to the history.
    Recorded(ClipboardItem),
    /// A link to one of this device's own shares: kept out of the history, and sent to other
    /// desktops only as an ephemeral item.
    OwnShareLink(ClipboardItem),
    /// Neither recorded nor sent.
    Skipped,
}

/// Who sent a clipboard item to this device.
#[derive(Clone, Copy)]
pub(crate) enum ClipboardSender<'a> {
    /// A trusted desktop, over the control protocol.
    Desktop(&'a TrustedDevice),
    /// A paired phone, through the LAN bridge.
    Phone(&'a TrustedDevice),
}

impl<'a> ClipboardSender<'a> {
    fn device(self) -> &'a TrustedDevice {
        match self {
            Self::Desktop(device) | Self::Phone(device) => device,
        }
    }
}

/// Why an item from another device was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipboardRefusal {
    /// The clipboard switches here are off.
    Off,
    /// Clipboard sync is off for the sending device.
    DeviceOff,
    /// Only text is taken.
    NotText,
    Empty,
    /// Over [`MAX_CLIPBOARD_TEXT_BYTES`].
    TooLarge,
}

impl ClipboardRefusal {
    /// What the LAN bridge gets back (`BridgeDelegate::on_incoming_clipboard`'s error).
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "clipboard_off",
            Self::DeviceOff => "device_clipboard_off",
            Self::NotText => "not_text",
            Self::Empty => "empty",
            Self::TooLarge => "too_large",
        }
    }
}

impl LightningService {
    /// Watch the system clipboard: each new text copy goes into the history and, when sync is
    /// on, to trusted desktops. `start` runs it; a service whose clipboard is detached (every
    /// test, the CLI without `--clipboard`) has nothing to watch, and on Android and iOS this
    /// does nothing. Calling it again is harmless.
    pub fn spawn_clipboard_watcher(self: &Arc<Self>) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if self.state.clipboard.system.is_os() {
            self.spawn_watcher(crate::clipboard::os::OsClipboard::new, CLIPBOARD_POLL);
        }
    }

    /// Run a watcher over the source `open` makes (on the watcher's thread, so it need not be
    /// `Send`), looking every `poll`. It stops once the service is gone.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(crate) fn spawn_watcher<S, F>(self: &Arc<Self>, open: F, poll: Duration)
    where
        S: ClipboardSource + 'static,
        F: FnOnce() -> S + Send + 'static,
    {
        if self.state.clipboard.watching.swap(true, Ordering::SeqCst) {
            return;
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let state = Arc::downgrade(&self.state);
        let spawned = std::thread::Builder::new()
            .name("clipboard-watch".into())
            .spawn(move || watch(state, Watcher::new(open()), tx, poll));
        if let Err(err) = spawned {
            self.state.clipboard.watching.store(false, Ordering::SeqCst);
            warn!(%err, "could not start the clipboard watcher");
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            // One copy at a time, in the order they were made.
            while let Some(text) = rx.recv().await {
                let Some(svc) = weak.upgrade() else {
                    break;
                };
                if let Err(err) = svc.share_local_clipboard_text(text).await {
                    warn!(%err, "failed to record a clipboard copy");
                }
            }
        });
    }

    /// Add a copy made on this device to the history. `None` when it is not added: history
    /// is off, the text is blank or over [`MAX_CLIPBOARD_TEXT_BYTES`], it already is the
    /// latest entry, it just arrived from another device, or it holds a link to one of this
    /// device's own shares.
    pub fn record_local_clipboard_text(
        &self,
        text: String,
    ) -> anyhow::Result<Option<ClipboardItem>> {
        Ok(match self.take_local_copy(text)? {
            LocalCopy::Recorded(item) => Some(item),
            LocalCopy::OwnShareLink(_) | LocalCopy::Skipped => None,
        })
    }

    fn take_local_copy(&self, text: String) -> anyhow::Result<LocalCopy> {
        let cfg = self.config();
        if !cfg.clipboard.enabled || text.trim().is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES
        {
            return Ok(LocalCopy::Skipped);
        }
        if self.is_own_share_link(&text) {
            // A link to one of this device's own shares, copied to be pasted into a chat: not
            // something to keep (it is in the share list), and on the clipboard it is as
            // private as a link Lightning copied itself. It still goes to the user's other
            // desktops, for their clipboards only.
            self.state
                .clipboard
                .unrecorded
                .store(true, Ordering::SeqCst);
            return Ok(self
                .outbound_item(text, cfg)
                .map_or(LocalCopy::Skipped, LocalCopy::OwnShareLink));
        }
        let hash = lightning_crypto::blake3_hex(text.as_bytes());
        if self.state.db.latest_clipboard_hash()?.as_deref() == Some(hash.as_str()) {
            // Already the newest entry, e.g. typed text we put on the clipboard and then saw
            // again.
            self.state
                .clipboard
                .unrecorded
                .store(false, Ordering::SeqCst);
            return Ok(LocalCopy::Skipped);
        }
        let max_history = cfg.clipboard.max_history;
        let Some(item) = self.outbound_item(text, cfg) else {
            return Ok(LocalCopy::Skipped);
        };
        self.state.db.insert_clipboard(&item, max_history)?;
        self.state
            .clipboard
            .unrecorded
            .store(false, Ordering::SeqCst);
        Ok(LocalCopy::Recorded(item))
    }

    /// A copy made here as the item other devices are sent. `None` when the echo guard says
    /// it just arrived from one of them.
    fn outbound_item(&self, text: String, cfg: AppConfig) -> Option<ClipboardItem> {
        let hash = lightning_crypto::blake3_hex(text.as_bytes());
        let event_id = Uuid::new_v4();
        if !self
            .state
            .clipboard
            .echo_guard
            .accept_outbound(event_id, &hash)
        {
            return None;
        }
        Some(ClipboardItem {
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
        })
    }

    /// Whether `text` holds a link to a share this device made.
    fn is_own_share_link(&self, text: &str) -> bool {
        let Ok(ticket) = lightning_proto::LightningTicket::find_in_text(text) else {
            return false;
        };
        let own_node = self.node_id();
        let from_here =
            lightning_net::ticket_sender_node_id(&ticket).is_none_or(|sender| sender == own_node);
        from_here
            && self
                .state
                .db
                .get_share(ticket.share_id())
                .is_ok_and(|share| share.is_some())
    }

    /// A new local copy: add it to the history and, if sync is on, send it to trusted desktops.
    /// A link to one of this device's own shares is not added (`None`), but is still sent, as
    /// an ephemeral item, to the desktops that keep such items out of their history.
    pub async fn share_local_clipboard_text(
        &self,
        text: String,
    ) -> anyhow::Result<Option<ClipboardItem>> {
        let sync = || self.config().clipboard.sync_with_trusted_devices;
        match self.take_local_copy(text)? {
            LocalCopy::Recorded(item) => {
                let _ = self
                    .state
                    .events
                    .send(AppEvent::ClipboardReceived(item.clone()));
                if sync() {
                    self.push_clipboard(&item, false).await;
                }
                Ok(Some(item))
            }
            LocalCopy::OwnShareLink(item) => {
                if sync() {
                    self.push_clipboard(&item, true).await;
                }
                Ok(None)
            }
            LocalCopy::Skipped => Ok(None),
        }
    }

    /// Put text Lightning shows the user on the system clipboard: a pairing token, a share
    /// link, a device code, a node id. It is never added to the history or sent to other
    /// devices (or handed to a phone as the latest copy), and it is marked so that the OS
    /// clipboard history and other clipboard managers skip it as well.
    ///
    /// `false` when it is not on the system clipboard: there is none (a headless session), or
    /// this service is not attached to it (started without the clipboard; always on Android
    /// and iOS, where the shell copies).
    pub fn copy_for_user(&self, text: &str) -> bool {
        let clipboard = &self.state.clipboard;
        // Before the write: from now on the clipboard holds something the history must not.
        let was_unrecorded = clipboard.unrecorded.swap(true, Ordering::SeqCst);
        if !clipboard.system.set_private_text(text) {
            // Nothing was written, so the clipboard still holds what it held.
            clipboard.unrecorded.store(was_unrecorded, Ordering::SeqCst);
            return false;
        }
        clipboard.system.is_os()
    }

    /// [`copy_for_user`](Self::copy_for_user), and for a [`CopyKind::OwnShareLink`] that
    /// really is exactly a link to one of this device's own shares, also put it on the
    /// clipboards of the user's other desktops, in the background (as
    /// [`sync_copied_for_user`](Self::sync_copied_for_user)). What it returns is
    /// `copy_for_user`'s answer.
    pub fn copy_for_user_as(self: &Arc<Self>, text: &str, kind: CopyKind) -> bool {
        let copied = self.copy_for_user(text);
        if kind == CopyKind::OwnShareLink {
            let svc = Arc::downgrade(self);
            let text = text.to_owned();
            tokio::spawn(async move {
                if let Some(svc) = svc.upgrade() {
                    svc.sync_copied_for_user(&text, kind).await;
                }
            });
        }
        copied
    }

    /// The sync half of [`copy_for_user_as`](Self::copy_for_user_as): send text copied for
    /// the user to the other desktops as an ephemeral item, if its `kind` allows it and it
    /// is what that kind says. Same switches, limits, capability check and local-network
    /// rule as a copy the user made; never recorded anywhere. How many took it.
    pub async fn sync_copied_for_user(&self, text: &str, kind: CopyKind) -> usize {
        match kind {
            CopyKind::Private => return 0,
            CopyKind::OwnShareLink => {}
        }
        // Exactly one link, nothing around it: a caller cannot pass a secret along with a
        // link under this kind.
        if lightning_proto::LightningTicket::decode_uri(text).is_err()
            || !self.is_own_share_link(text)
        {
            return 0;
        }
        let cfg = self.config();
        if !cfg.clipboard.enabled
            || !cfg.clipboard.sync_with_trusted_devices
            || text.len() > MAX_CLIPBOARD_TEXT_BYTES
        {
            return 0;
        }
        let Some(item) = self.outbound_item(text.to_owned(), cfg) else {
            return 0;
        };
        self.push_clipboard(&item, true).await
    }

    /// Send a clipboard item to every trusted desktop that has clipboard sync on.
    /// Returns how many accepted it; unreachable devices are skipped after a short timeout.
    pub async fn push_clipboard_to_devices(&self, item: &ClipboardItem) -> usize {
        self.push_clipboard(item, false).await
    }

    /// [`push_clipboard_to_devices`](Self::push_clipboard_to_devices); an `ephemeral` item
    /// (for the receiving clipboard only) goes only to desktops that say they keep such
    /// items out of their history, never to one that would record it.
    pub(crate) async fn push_clipboard(&self, item: &ClipboardItem, ephemeral: bool) -> usize {
        let Some(text) = item.text.as_deref() else {
            return 0;
        };
        if item.kind != ClipboardKind::Text || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return 0;
        }
        let Ok(devices) = self.state.db.list_devices() else {
            return 0;
        };
        let msg = ControlMessage::ClipboardPush {
            item: item.clone(),
            ephemeral,
        };
        let sends = devices
            .iter()
            .filter(|d| d.sync_clipboard)
            .filter_map(|d| d.iroh_node_id.as_deref())
            .map(|node_id| {
                let msg = &msg;
                async move {
                    // Never to a desktop that does not have this one as a device too: the
                    // text would be on its way before it could say no.
                    let Some(peer) = self.trusted_back(node_id).await else {
                        return false;
                    };
                    if ephemeral && !peer.ephemeral_clipboard {
                        return false;
                    }
                    // Only over a direct path on the local network, judged on the very
                    // connection that would carry the text: nothing is sent otherwise.
                    let reply = tokio::time::timeout(
                        CLIPBOARD_PUSH_TIMEOUT,
                        self.p2p.send_control_to_node_on_lan(node_id, msg),
                    )
                    .await;
                    matches!(reply, Ok(Ok(ControlMessage::ClipboardAck { .. })))
                }
            });
        join_all(sends).await.into_iter().filter(|ok| *ok).count()
    }

    /// [`trusted_back`](Self::trusted_back), yes or no.
    #[cfg(test)]
    pub(crate) async fn trusts_this_device_back(&self, node_id: &str) -> bool {
        self.trusted_back(node_id).await.is_some()
    }

    /// Whether the desktop `node_id` has this one as one of its own devices, and what else
    /// its answer to a ping says: the last presence round's answer if recent, else a ping
    /// now. A peer that does not answer, answers only because this user is a contact of
    /// theirs, or is on 0.1.0 (whose answer does not say) gets no clipboard.
    async fn trusted_back(&self, node_id: &str) -> Option<TrustedBack> {
        let devices = &self.state.devices;
        if let Some(known) = devices.trusted_back(node_id, std::time::Instant::now()) {
            return Some(known);
        }
        match self
            .p2p
            .ping_node_reply(node_id, CLIPBOARD_PUSH_TIMEOUT)
            .await
        {
            Ok(reply) => {
                let now = std::time::Instant::now();
                devices.note_ping_reply(node_id, &reply, now);
                devices.trusted_back(node_id, now)
            }
            Err(_) => {
                devices.forget_trusted_back(node_id);
                None
            }
        }
    }

    /// Up to `limit` history entries, pinned first. Prefer
    /// [`clipboard_history`](Self::clipboard_history), which returns what the history setting
    /// allows.
    pub fn list_clipboard(&self, limit: usize) -> anyhow::Result<Vec<ClipboardItem>> {
        Ok(self.state.db.list_clipboard(limit)?)
    }

    /// The whole clipboard history: every pinned entry, then the newest
    /// `clipboard.max_history` others, newest first.
    pub fn clipboard_history(&self) -> anyhow::Result<Vec<ClipboardItem>> {
        let max = self.config().clipboard.max_history;
        Ok(self.state.db.list_clipboard_history(max)?)
    }

    pub fn set_clipboard_pinned(&self, id: Uuid, pinned: bool) -> anyhow::Result<bool> {
        Ok(self.state.db.set_clipboard_pinned(id, pinned)?)
    }

    /// Delete one history entry. Deleting the latest one (often a secret copied by
    /// mistake) leaves its text on the system clipboard, where it still is, but nothing in
    /// the history any more: so a phone asking for "the latest copy" then gets nothing, not
    /// an older entry passed off as the latest (as after `copy_for_user`).
    pub fn delete_clipboard(&self, id: Uuid) -> anyhow::Result<bool> {
        // Whether it was the latest is read in the deleting transaction: a copy recorded
        // meanwhile is the latest one then, and stays so.
        let removal = self.state.db.delete_clipboard(id)?;
        if removal.latest_removed {
            self.state
                .clipboard
                .unrecorded
                .store(true, Ordering::SeqCst);
        }
        Ok(!removal.removed.is_empty())
    }

    /// Delete every history entry that is not pinned; pinned ones stay. The system clipboard
    /// is not touched. Returns the ids of the deleted entries.
    ///
    /// When the latest copy was among them, its text is still on the system clipboard but no
    /// longer in the history, as after [`delete_clipboard`](Self::delete_clipboard): a phone
    /// asking for the latest copy then gets nothing, not a pinned entry passed off as the
    /// latest. Copying that text again records it again, since it is no longer the newest
    /// entry.
    pub fn clear_clipboard_history(&self) -> anyhow::Result<Vec<Uuid>> {
        let removal = self.state.db.clear_clipboard_history()?;
        if removal.latest_removed {
            self.state
                .clipboard
                .unrecorded
                .store(true, Ordering::SeqCst);
        }
        Ok(removal.removed)
    }
}

/// The watcher thread. Holds the state only for one look at a time, so it does not keep a
/// stopped service alive.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn watch<S: ClipboardSource>(
    state: std::sync::Weak<CoreState>,
    mut watcher: Watcher<S>,
    copies: tokio::sync::mpsc::UnboundedSender<String>,
    poll: Duration,
) {
    loop {
        std::thread::sleep(poll);
        let Some(state) = state.upgrade() else {
            break;
        };
        if copies.is_closed() {
            break;
        }
        if !state.config.read().expect("cfg lock").clipboard.enabled {
            watcher.pause();
            continue;
        }
        match watcher.tick(&state.clipboard.system) {
            Observation::Nothing => {}
            Observation::Unrecorded => state.clipboard.unrecorded.store(true, Ordering::SeqCst),
            Observation::Copied(text) => {
                if copies.send(text).is_err() {
                    break;
                }
            }
        }
    }
}

impl CoreState {
    /// A clipboard item pushed by a peer over the control protocol. `true` acknowledges it.
    ///
    /// `on_lan`: it came over a direct path to a local-network address. The clipboard syncs
    /// only on the same local network, never over a relay, a proxy or the internet, also
    /// between trusted devices.
    ///
    /// `ephemeral`: for the system clipboard only (a link to one of the sender's own shares),
    /// never for the history.
    pub(crate) fn accept_peer_clipboard(
        &self,
        remote_node_id: &str,
        item: ClipboardItem,
        ephemeral: bool,
        on_lan: bool,
    ) -> bool {
        if !on_lan {
            return false;
        }
        // Strict dual-trust isolation: ONLY trusted devices can push clipboard items.
        let Ok(Some(device)) = self.db.find_device_by_node_id(remote_node_id) else {
            return false;
        };
        let sender = ClipboardSender::Desktop(&device);
        if ephemeral {
            self.accept_ephemeral_clipboard(sender, item).is_ok()
        } else {
            self.accept_remote_clipboard(sender, item).is_ok()
        }
    }

    /// A clipboard item sent by a bridge-paired phone. The error is a
    /// [`ClipboardRefusal`] code.
    pub(crate) fn accept_bridge_clipboard(
        &self,
        device: &TrustedDevice,
        item: ClipboardItem,
    ) -> Result<(), String> {
        self.accept_remote_clipboard(ClipboardSender::Phone(device), item)
            .map(|_| ())
            .map_err(|refusal| refusal.as_str().to_owned())
    }

    /// The one way in for clipboard items from other devices, desktops and phones alike.
    /// Returns the item as stored, or `None` when it was already taken (sent twice, or one
    /// of ours coming back).
    ///
    /// Only the text is taken from the item. Its size, hash, id, time, pinned flag and source
    /// are what the sender claims; here they are computed, or set from the device's own row,
    /// so a sender cannot pin entries, replace or delete existing ones by reusing an id or a
    /// hash, reorder the history with its clock, or claim to be another device.
    pub(crate) fn accept_remote_clipboard(
        &self,
        sender: ClipboardSender<'_>,
        item: ClipboardItem,
    ) -> Result<Option<ClipboardItem>, ClipboardRefusal> {
        let device = sender.device();
        let Some((text, hash)) = self.admit_remote_clipboard(sender, item)? else {
            return Ok(None);
        };
        let max_history = self.config.read().expect("cfg lock").clipboard.max_history;
        let stored = ClipboardItem {
            id: Uuid::new_v4(),
            kind: ClipboardKind::Text,
            content_hash: hash,
            size_bytes: text.len() as u64,
            text: Some(text),
            image_b64: None,
            file_name: None,
            source_device_id: device.id.to_string(),
            source_device_name: device.name.clone(),
            pinned: false,
            created_at: Utc::now(),
        };
        if let Some(text) = stored.text.as_deref() {
            self.clipboard.system.set_text(text);
        }
        if let Err(err) = self.db.insert_clipboard(&stored, max_history) {
            // It is on the clipboard, which is what was asked for; only the history lacks it.
            warn!(
                kind = err.kind(),
                "could not add a clipboard item from another device to the history"
            );
        }
        self.clipboard.unrecorded.store(false, Ordering::SeqCst);
        let _ = self
            .events
            .send(AppEvent::ClipboardReceived(stored.clone()));
        Ok(Some(stored))
    }

    /// An ephemeral item from another device: through the same checks as
    /// [`accept_remote_clipboard`](Self::accept_remote_clipboard), then onto the system
    /// clipboard and nowhere else. Not added to the history and no event; the watcher here
    /// knows the write as ours, so it neither records the text nor sends it back. `false`
    /// when it was already taken.
    pub(crate) fn accept_ephemeral_clipboard(
        &self,
        sender: ClipboardSender<'_>,
        item: ClipboardItem,
    ) -> Result<bool, ClipboardRefusal> {
        let Some((text, _)) = self.admit_remote_clipboard(sender, item)? else {
            return Ok(false);
        };
        // Before the write, as for `copy_for_user`: the clipboard now holds something the
        // history does not, so a phone asking for the latest copy gets nothing.
        let was_unrecorded = self.clipboard.unrecorded.swap(true, Ordering::SeqCst);
        // Marked secret, as on the sender: the OS clipboard history and other clipboard
        // managers skip it too.
        if !self.clipboard.system.set_private_text(&text) {
            self.clipboard
                .unrecorded
                .store(was_unrecorded, Ordering::SeqCst);
        }
        Ok(true)
    }

    /// The checks every item from another device goes through: the switches, the kind, the
    /// size, and the echo guard. Its text and that text's hash; `None` when it was already
    /// taken (sent twice, or one of ours coming back).
    fn admit_remote_clipboard(
        &self,
        sender: ClipboardSender<'_>,
        item: ClipboardItem,
    ) -> Result<Option<(String, String)>, ClipboardRefusal> {
        let from_desktop = matches!(sender, ClipboardSender::Desktop(_));
        let enabled = {
            let cfg = self.config.read().expect("cfg lock");
            let clipboard = &cfg.clipboard;
            // `sync_with_trusted_devices` is the switch for computers; a phone has only its
            // own toggle, which the user sets where it is paired.
            let sync = !from_desktop || clipboard.sync_with_trusted_devices;
            clipboard.enabled && sync
        };
        if !enabled {
            return Err(ClipboardRefusal::Off);
        }
        if !sender.device().sync_clipboard {
            return Err(ClipboardRefusal::DeviceOff);
        }
        let (ClipboardKind::Text, Some(text)) = (item.kind, item.text) else {
            return Err(ClipboardRefusal::NotText);
        };
        if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return Err(ClipboardRefusal::TooLarge);
        }
        if text.trim().is_empty() {
            return Err(ClipboardRefusal::Empty);
        }
        let hash = lightning_crypto::blake3_hex(text.as_bytes());
        if !self
            .clipboard
            .echo_guard
            .accept_inbound(item.id, &item.source_device_id, &hash)
        {
            return Ok(None);
        }
        Ok(Some((text, hash)))
    }

    /// What a bridge-paired phone gets when it asks for the clipboard: the latest copy, if it
    /// is text. Nothing while clipboard history is off, and nothing while the clipboard holds
    /// something that was not recorded (a secret, an image, a token Lightning copied), rather
    /// than an older entry passed off as the latest.
    pub(crate) fn latest_clipboard(&self) -> Option<ClipboardItem> {
        if !self.config.read().expect("cfg lock").clipboard.enabled
            || self.clipboard.unrecorded.load(Ordering::SeqCst)
        {
            return None;
        }
        let item = self.db.latest_clipboard().ok()??;
        (item.kind == ClipboardKind::Text && item.text.is_some()).then_some(item)
    }
}
