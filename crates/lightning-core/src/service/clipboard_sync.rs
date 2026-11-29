use super::LightningService;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::clipboard::watch::{Observation, Watcher};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::clipboard::ClipboardSource;
use crate::clipboard::{ClipboardEchoGuard, SystemClipboard, MAX_CLIPBOARD_TEXT_BYTES};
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

/// Who sent a clipboard item to this device.
#[derive(Clone, Copy)]
pub(crate) enum ClipboardSender<'a> {
    /// A trusted desktop, over the control protocol.
    Desktop(&'a TrustedDevice),
    /// A paired phone, through the LAN bridge.
    Phone(&'a TrustedDevice),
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
    /// latest entry, or it just arrived from another device.
    pub fn record_local_clipboard_text(
        &self,
        text: String,
    ) -> anyhow::Result<Option<ClipboardItem>> {
        let cfg = self.config();
        if !cfg.clipboard.enabled || text.trim().is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES
        {
            return Ok(None);
        }
        // A link to one of this device's own shares, copied to be pasted into a chat: not
        // something to keep or to send to the other desktops (it is in the share list), and
        // on the clipboard it is as private as a link Lightning copied itself.
        if self.is_own_share_link(&text) {
            self.state
                .clipboard
                .unrecorded
                .store(true, Ordering::SeqCst);
            return Ok(None);
        }
        let hash = lightning_crypto::blake3_hex(text.as_bytes());
        // Already the newest entry, e.g. typed text we put on the clipboard and then saw again.
        if self.state.db.latest_clipboard_hash()?.as_deref() == Some(hash.as_str()) {
            self.state
                .clipboard
                .unrecorded
                .store(false, Ordering::SeqCst);
            return Ok(None);
        }
        let event_id = Uuid::new_v4();
        if !self
            .state
            .clipboard
            .echo_guard
            .accept_outbound(event_id, &hash)
        {
            return Ok(None);
        }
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
        self.state
            .db
            .insert_clipboard(&item, cfg.clipboard.max_history)?;
        self.state
            .clipboard
            .unrecorded
            .store(false, Ordering::SeqCst);
        Ok(Some(item))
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
    pub async fn share_local_clipboard_text(
        &self,
        text: String,
    ) -> anyhow::Result<Option<ClipboardItem>> {
        let Some(item) = self.record_local_clipboard_text(text)? else {
            return Ok(None);
        };
        let _ = self
            .state
            .events
            .send(AppEvent::ClipboardReceived(item.clone()));
        if self.config().clipboard.sync_with_trusted_devices {
            self.push_clipboard_to_devices(&item).await;
        }
        Ok(Some(item))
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

    /// Send a clipboard item to every trusted desktop that has clipboard sync on.
    /// Returns how many accepted it; unreachable devices are skipped after a short timeout.
    pub async fn push_clipboard_to_devices(&self, item: &ClipboardItem) -> usize {
        let Some(text) = item.text.as_deref() else {
            return 0;
        };
        if item.kind != ClipboardKind::Text || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return 0;
        }
        let Ok(devices) = self.state.db.list_devices() else {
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
                    // Never to a desktop that does not have this one as a device too: the
                    // text would be on its way before it could say no.
                    if !self.trusts_this_device_back(node_id).await {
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

    /// Whether the desktop `node_id` has this one as one of its own devices, as its answer
    /// to a ping says: the last presence round's answer if recent, else a ping now. A peer
    /// that does not answer, answers only because this user is a contact of theirs, or is
    /// on 0.1.0 (whose answer does not say) gets no clipboard.
    pub(crate) async fn trusts_this_device_back(&self, node_id: &str) -> bool {
        let devices = &self.state.devices;
        if devices.is_trusted_back(node_id, std::time::Instant::now()) {
            return true;
        }
        match self
            .p2p
            .ping_node_reply(node_id, CLIPBOARD_PUSH_TIMEOUT)
            .await
        {
            Ok(reply) => {
                devices.note_trusted_back(node_id, reply.as_device, std::time::Instant::now());
                reply.as_device
            }
            Err(_) => {
                devices.forget_trusted_back(node_id);
                false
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
    pub(crate) fn accept_peer_clipboard(
        &self,
        remote_node_id: &str,
        item: ClipboardItem,
        on_lan: bool,
    ) -> bool {
        if !on_lan {
            return false;
        }
        // Strict dual-trust isolation: ONLY trusted devices can push clipboard items.
        let Ok(Some(device)) = self.db.find_device_by_node_id(remote_node_id) else {
            return false;
        };
        self.accept_remote_clipboard(ClipboardSender::Desktop(&device), item)
            .is_ok()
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
        let (device, from_desktop) = match sender {
            ClipboardSender::Desktop(device) => (device, true),
            ClipboardSender::Phone(device) => (device, false),
        };
        let (enabled, max_history) = {
            let cfg = self.config.read().expect("cfg lock");
            let clipboard = &cfg.clipboard;
            // `sync_with_trusted_devices` is the switch for computers; a phone has only its
            // own toggle, which the user sets where it is paired.
            let sync = !from_desktop || clipboard.sync_with_trusted_devices;
            (clipboard.enabled && sync, clipboard.max_history)
        };
        if !enabled {
            return Err(ClipboardRefusal::Off);
        }
        if !device.sync_clipboard {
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
