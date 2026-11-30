//! The sender's side of a download: one Activity row per remote download of a share, with
//! the progress the data layer reports, closed when the receiver has everything or the
//! download ends some other way.
//!
//! Without this a sender only ever knew that someone had been allowed to download. Whether
//! anything arrived, the receiver could tell and the sender could not.

use super::transfers::ActiveTransfer;
use crate::error::{AppError, ErrorCode};
use crate::state::CoreState;
use lightning_net::{ServeAbort, ServeEvent, ServeInfo, ServeObserver};
use lightning_proto::{
    ChannelKind, ShareRecord, ShareStatus, TransferDirection, TransferPeer, TransferProgressEvent,
    TransferState,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Instant;
use uuid::Uuid;

/// A download being served, as Activity shows it.
struct Row {
    transfer: ActiveTransfer,
    name: String,
    total_bytes: u64,
    channel: ChannelKind,
    rtt_ms: Option<u32>,
    /// The file that is being sent, for its thumbnail. Never leaves this machine.
    local_path: Option<PathBuf>,
    /// The last progress shown and when, to tell the speed from.
    shown: (Instant, u64),
    peer: Option<TransferPeer>,
    /// The direct send this download delivers, when it is one.
    offer_id: Option<Uuid>,
}

impl Row {
    fn progress(&mut self, bytes_sent: u64) -> TransferProgressEvent {
        let now = Instant::now();
        let bytes_done = bytes_sent.min(self.total_bytes);
        let (shown_at, shown_bytes) = self.shown;
        let millis = u64::try_from(now.duration_since(shown_at).as_millis()).unwrap_or(u64::MAX);
        let speed_bps = bytes_done
            .saturating_sub(shown_bytes)
            .saturating_mul(1000)
            .checked_div(millis)
            .unwrap_or(0);
        self.shown = (now, bytes_done);

        let mut event = TransferProgressEvent::started(TransferDirection::Send, self.name.clone())
            .on_channel(self.channel, self.rtt_ms)
            .with_local_path(self.local_path.clone())
            .with_peer(self.peer.clone())
            .with_offer(self.offer_id);
        // The same row as the one `ActiveTransfer` opened, further along.
        event.task_id = self.transfer.task_id();
        event.state = TransferState::Transferring;
        event.bytes_done = bytes_done;
        event.total_bytes = self.total_bytes;
        event.speed_bps = speed_bps;
        event
    }
}

/// The rows of the downloads being served right now, by the data layer's id for each.
#[derive(Default)]
pub(crate) struct ServingState {
    rows: Mutex<HashMap<Uuid, Row>>,
}

impl ServingState {
    /// Close every row that is still open, as interrupted. For shutdown: the data layer
    /// stops reporting then, and an open row keeps the state it belongs to alive.
    pub(crate) fn close_all(&self) {
        let rows = std::mem::take(&mut *self.rows.lock().unwrap_or_else(PoisonError::into_inner));
        drop(rows);
    }
}

/// Have the data layer report the downloads it serves to `state`.
pub(crate) fn observe(state: &Arc<CoreState>) {
    state.authorizer.set_serve_observer(Arc::new(ServeRows {
        state: Arc::downgrade(state),
    }));
}

/// The observer handed to the data layer. Weak: the state owns the authorizer that owns this.
struct ServeRows {
    state: Weak<CoreState>,
}

impl std::fmt::Debug for ServeRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServeRows").finish_non_exhaustive()
    }
}

impl ServeObserver for ServeRows {
    fn on_serve_event(&self, serve: &ServeInfo, event: ServeEvent) {
        if let Some(state) = self.state.upgrade() {
            state.serve_event(serve, event);
        }
    }
}

impl CoreState {
    /// The share a served download belongs to: the first of the shares that allowed it.
    fn served_share(&self, serve: &ServeInfo) -> Option<ShareRecord> {
        serve
            .scopes
            .iter()
            .find_map(|id| self.db.get_share(*id).ok().flatten())
    }

    fn serve_event(self: &Arc<Self>, serve: &ServeInfo, event: ServeEvent) {
        let mut rows = self
            .shares
            .serving
            .rows
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match event {
            ServeEvent::Started => {
                let Some(share) = self.served_share(serve) else {
                    return;
                };
                // Named "to Anna" when the downloader is one of the user's devices or People.
                let peer = self.transfer_peer_for_node(&serve.remote_node_id);
                let offer_id = self.outgoing_offer_for(&serve.scopes, &serve.remote_node_id);
                let transfer =
                    ActiveTransfer::begin(self, TransferDirection::Send, share.name.clone())
                        .with_offer(offer_id)
                        .with_peer(peer.clone());
                let mut row = Row {
                    transfer,
                    name: share.name,
                    total_bytes: share.total_bytes,
                    channel: serve.channel,
                    rtt_ms: serve.rtt_ms,
                    local_path: match share.source_paths.as_slice() {
                        [only] => Some(PathBuf::from(only)),
                        _ => None,
                    },
                    shown: (Instant::now(), 0),
                    peer,
                    offer_id,
                };
                self.publish_transfer(&row.progress(0));
                rows.insert(serve.id, row);
            }
            ServeEvent::Progress { bytes_sent } => {
                if let Some(row) = rows.get_mut(&serve.id) {
                    // The route as of now: usually relay at the start, direct soon after.
                    (row.channel, row.rtt_ms) = (serve.channel, serve.rtt_ms);
                    self.publish_transfer(&row.progress(bytes_sent));
                }
            }
            ServeEvent::Delivered { .. } => {
                let row = rows.remove(&serve.id);
                // The rows lock is not needed for the rest, and ending a share takes others.
                drop(rows);
                for share_id in &serve.scopes {
                    self.delivery_finished(*share_id, &serve.remote_node_id);
                }
                self.delivered_to_peer(&serve.scopes, &serve.remote_node_id);
                self.direct_send_delivered(&serve.scopes, &serve.remote_node_id);
                if let Some(row) = row {
                    row.transfer
                        .complete(row.total_bytes, row.channel, row.rtt_ms, row.local_path);
                }
            }
            ServeEvent::Aborted { cause, .. } => {
                let row = rows.remove(&serve.id);
                drop(rows);
                if let Some(row) = row {
                    row.transfer.fail(&self.abort_error(serve, cause).into());
                }
            }
        }
    }

    /// Why a served download stopped, as the sender's Activity should put it.
    fn abort_error(&self, serve: &ServeInfo, cause: ServeAbort) -> AppError {
        match cause {
            // Cut from this side. What ended is on the share.
            ServeAbort::Revoked => match self.served_share(serve).map(|share| share.status) {
                Some(ShareStatus::Revoked) => {
                    AppError::new(ErrorCode::ShareRevoked, "the share was revoked")
                }
                Some(ShareStatus::Expired) => {
                    AppError::new(ErrorCode::ShareExpired, "the share expired")
                }
                _ => AppError::new(ErrorCode::Cancelled, "the transfer was stopped"),
            },
            ServeAbort::Stalled => AppError::new(
                ErrorCode::Timeout,
                "the receiver stopped taking the download",
            ),
            ServeAbort::ClosedByPeer => {
                AppError::new(ErrorCode::Cancelled, "the receiver stopped the download")
            }
            ServeAbort::ConnectionLost => AppError::new(
                ErrorCode::PeerUnreachable,
                "the connection to the receiver was lost",
            ),
        }
    }
}
