//! Direct sends: files offered to one of the user's devices or to a person, who accepts or
//! ignores them.
//!
//! Sender. A send is an audience-bound share (only the receiver's node may authorise for it;
//! anyone else is told it does not exist) plus an [`OutgoingOffer`] row that follows it:
//!
//! | from | event | to |
//! |---|---|---|
//! | (new) | receiver could not be reached | `queued` |
//! | `queued` | offer answered yes / pending / busy / no / unreachable | `accepted` / `waiting` / `queued` / `refused` / `queued` |
//! | `queued`, `waiting`, `failed` | the receiver authorised for the share | `accepted` |
//! | `accepted` | the receiver says its download failed (a hint) | `failed` |
//! | any open state | this side saw the receiver take everything | `delivered` |
//! | any open state | the user cancels / copies a link instead | `cancelled` |
//! | any open state | the share's 24 h are over | `expired` |
//!
//! A queued offer is tried again after 30 s, 2 min, 5 min, then every 10 min, when the device
//! shows up online, and at every start, until it expires. The data never moves on its own:
//! the receiver pulls it through the usual authorisation, lease and blobs ALPN.
//!
//! Receiver. Who sends decides what an offer becomes ([`CoreState::receive_offer`]): taken
//! now (a device with auto-accept, a person set to "always accept", within the limits), a
//! request for the user (an [`IncomingOffer`] row), or the one refusal every stranger gets,
//! with nothing stored and nobody told.

use super::contacts::contact_not_found;
use super::devices::{device_not_found, is_not_paired, PRESENCE_PING_TIMEOUT};
use super::transfers::primary_local_path;
use super::LightningService;
use crate::config::{ReceiveConfig, RequestPolicy};
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use chrono::{DateTime, TimeDelta, Utc};
use lightning_net::{
    ticket_sender_node_id, ContentLimits, ContentRejected, ExpectedContent, ShareOffer,
};
use lightning_proto::{
    refusal, Contact, ContactOrigin, ContactState, ControlMessage, IncomingOffer, IncomingState,
    LightningTicket, OfferSummary, OutgoingOffer, OutgoingState, PairKind, ShareMode, ShareOrigin,
    SharePolicy, ShareRecord, ShareStatus, TransferPeer, TrustedDevice, MAX_OFFER_TOP_NAMES,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, Semaphore};
use tracing::{debug, warn};
use uuid::Uuid;

/// How long a direct send lasts: its share, its offer and the receiver's request.
pub(crate) const OFFER_TTL: TimeDelta = TimeDelta::hours(24);
/// How long an offer may take to be answered. The receiver answers at once (it never waits
/// for its user), so this only bounds a slow or vanished peer.
const OFFER_TIMEOUT: Duration = Duration::from_secs(10);
/// A best-effort message (cancel, result) gets this long.
const NOTE_TIMEOUT: Duration = Duration::from_secs(5);
/// Waits after the 1st, 2nd and 3rd attempt that found nobody; every later one waits
/// [`RETRY_LATER`].
const RETRY_FIRST: [TimeDelta; 3] = [
    TimeDelta::seconds(30),
    TimeDelta::minutes(2),
    TimeDelta::minutes(5),
];
const RETRY_LATER: TimeDelta = TimeDelta::minutes(10);
/// Finished sends and requests are kept this long (the mute rule looks this far back).
const KEEP_FINISHED: TimeDelta = TimeDelta::days(7);

/// Requests one known sender (a device, an accepted contact) may have waiting.
const PENDING_PER_SENDER: usize = 3;
/// Offers anyone may make per minute.
const OFFERS_PER_MINUTE: usize = 6;
/// A suggestion (someone the user has not added) may have one request waiting ...
const SUGGESTED_PENDING: usize = 1;
/// ... and make this many a day.
const SUGGESTED_PER_DAY: usize = 3;
/// Ignoring a suggestion's last this-many requests mutes it ...
const MUTE_AFTER_IGNORES: usize = 3;
/// ... for this long after the last of them.
const MUTE_FOR: TimeDelta = TimeDelta::days(7);
/// Requests waiting for the user at most ...
const PENDING_TOTAL: usize = 20;
/// ... of which suggestions never take the last this-many: strangers cannot fill the queue.
const RESERVED_FOR_KNOWN: usize = 5;
/// Downloads taken without asking that may be open (queued or running) at once.
const AUTO_OPEN: usize = 8;
/// Offer downloads that run at once; the rest wait their turn.
const DOWNLOADS_AT_ONCE: usize = 2;
/// Free space kept on top of what a download needs.
const FREE_SPACE_MARGIN: u64 = 256 * 1024 * 1024;

/// What the offers feature keeps in [`CoreState`].
pub(crate) struct OffersState {
    /// Held while a received offer is counted against the limits and stored, so that two
    /// offers arriving together cannot both take the last place.
    admission: Mutex<()>,
    /// Outgoing offers being offered right now, so a retry round and a user action never
    /// send the same offer twice at once.
    sending: Mutex<HashSet<Uuid>>,
    /// Accepted incoming offers, for the service to download.
    downloads: mpsc::UnboundedSender<Uuid>,
}

impl OffersState {
    pub(crate) fn new(downloads: mpsc::UnboundedSender<Uuid>) -> Self {
        Self {
            admission: Mutex::new(()),
            sending: Mutex::new(HashSet::new()),
            downloads,
        }
    }

    fn admission(&self) -> MutexGuard<'_, ()> {
        self.admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Mark `id` as being offered; `None` when it already is.
    fn begin_sending(&self, id: Uuid) -> Option<SendingGuard<'_>> {
        let mut sending = self.sending.lock().unwrap_or_else(PoisonError::into_inner);
        sending
            .insert(id)
            .then_some(SendingGuard { state: self, id })
    }
}

struct SendingGuard<'a> {
    state: &'a OffersState,
    id: Uuid,
}

impl Drop for SendingGuard<'_> {
    fn drop(&mut self) {
        self.state
            .sending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// How a receive is to be done: what it may fetch, and whom to show it as coming from.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReceiveOptions {
    pub(crate) limits: ContentLimits,
    pub(crate) peer: Option<TransferPeer>,
    /// The incoming offer being downloaded, for the transfer row to name.
    pub(crate) offer_id: Option<Uuid>,
}

/// One of the user's devices or People.
#[derive(Debug, Clone)]
enum Peer {
    Device(TrustedDevice),
    Person(Contact),
}

impl Peer {
    fn kind(&self) -> PairKind {
        match self {
            Self::Device(_) => PairKind::Device,
            Self::Person(_) => PairKind::Person,
        }
    }

    fn id(&self) -> Uuid {
        match self {
            Self::Device(device) => device.id,
            Self::Person(contact) => contact.id,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Device(device) => &device.name,
            Self::Person(contact) => &contact.name,
        }
    }

    fn transfer_peer(&self) -> TransferPeer {
        TransferPeer {
            kind: self.kind(),
            id: self.id(),
            name: self.name().to_owned(),
        }
    }
}

/// How an offer to the receiver went.
enum Answer {
    Accepted,
    Waiting,
    /// Try again later: nobody answered, or the receiver is busy.
    Later,
    Refused(ErrorCode),
}

/// When an offer that found nobody for the `attempts`-th time is tried next.
fn retry_delay(attempts: u32) -> TimeDelta {
    let index = usize::try_from(attempts.saturating_sub(1)).unwrap_or(usize::MAX);
    RETRY_FIRST.get(index).copied().unwrap_or(RETRY_LATER)
}

/// The space a download of `bytes` needs: the blob store holds it while it is written out.
fn space_needed(bytes: u64) -> u64 {
    bytes.saturating_mul(2).saturating_add(FREE_SPACE_MARGIN)
}

/// Free space where `dir` is (or would be created). `None` when it cannot be told.
fn free_space(dir: &Path) -> Option<u64> {
    dir.ancestors()
        .find(|dir| dir.exists())
        .and_then(|dir| fs4::available_space(dir).ok())
}

fn has_room_for(dir: &Path, bytes: u64) -> bool {
    free_space(dir).is_none_or(|free| free >= space_needed(bytes))
}

fn offer_not_found() -> AppError {
    AppError::new(
        ErrorCode::OfferNotFound,
        "this send or request is no longer there",
    )
}

/// What the download of an accepted offer may fetch. A request the user said yes to is held
/// to exactly what it said it holds (requests always carry a summary, and one that claims
/// nothing must bring nothing). An offer taken without asking is held to the size cap, and to
/// its summary when it gave one: a 0.1.0 sender gives none.
fn limits_for(offer: &IncomingOffer, auto_max_bytes: u64) -> ContentLimits {
    let claimed = !offer.auto_accepted || offer.summary.file_count > 0;
    ContentLimits {
        max_bytes: offer.auto_accepted.then_some(auto_max_bytes),
        expect: claimed.then_some(ExpectedContent {
            total_bytes: offer.summary.total_bytes,
            file_count: offer.summary.file_count,
        }),
    }
}

/// What the content proved to be, when it was too large to take without asking.
fn proven_too_large(err: &anyhow::Error) -> Option<(u64, u32)> {
    err.chain()
        .find_map(|err| match err.downcast_ref::<ContentRejected>() {
            Some(ContentRejected::TooLarge {
                total_bytes,
                file_count,
            }) => Some((*total_bytes, *file_count)),
            _ => None,
        })
}

impl LightningService {
    /// Send files to a person: they get a request and choose. A suggested contact becomes
    /// one of the user's People by this.
    pub async fn send_to_contact(
        &self,
        contact_id: Uuid,
        paths: Vec<PathBuf>,
    ) -> anyhow::Result<OutgoingOffer> {
        let contact = self
            .state
            .db
            .get_contact(contact_id)?
            .ok_or_else(contact_not_found)?;
        if contact.state == ContactState::Blocked {
            anyhow::bail!(AppError::new(
                ErrorCode::InvalidInput,
                "this person is blocked; unblock them to send"
            ));
        }
        let contact = if contact.state == ContactState::Suggested {
            let promoted = self
                .state
                .db
                .update_contact(contact_id, |c| c.state = ContactState::Accepted)?
                .ok_or_else(contact_not_found)?;
            self.state.emit_contacts();
            promoted
        } else {
            contact
        };
        let node = contact.node_id.clone();
        self.send_to_peer(Peer::Person(contact), node, paths).await
    }

    /// Send files to one of the user's desktops. With auto-accept on there it is fetched at
    /// once; otherwise it is a request there. An offline device gets it when it is back.
    pub async fn send_to_device(
        &self,
        device_id: Uuid,
        paths: Vec<PathBuf>,
    ) -> anyhow::Result<OutgoingOffer> {
        let device = self
            .state
            .db
            .find_device_by_id(device_id)?
            .ok_or_else(device_not_found)?;
        let Some(node) = device.iroh_node_id.clone() else {
            anyhow::bail!(AppError::new(
                ErrorCode::DeviceKindMismatch,
                format!(
                    "{} receives files through Shortcuts, not directly",
                    device.name
                ),
            ));
        };
        self.send_to_peer(Peer::Device(device), node, paths).await
    }

    async fn send_to_peer(
        &self,
        peer: Peer,
        node: String,
        paths: Vec<PathBuf>,
    ) -> anyhow::Result<OutgoingOffer> {
        if paths.is_empty() {
            anyhow::bail!(AppError::new(ErrorCode::InvalidInput, "nothing to send"));
        }
        // Before anything is copied into the store: a device that no longer has this one
        // would refuse the offer, and an offline peer is not worth a 10 s offer timeout.
        let reachable = match self.p2p.ping_node(&node, PRESENCE_PING_TIMEOUT).await {
            Ok(_) => true,
            Err(err) if is_not_paired(&err) => match peer {
                Peer::Device(_) => anyhow::bail!(AppError::new(
                    ErrorCode::DeviceNotTrusted,
                    format!(
                        "{} no longer has this device as one of its own",
                        peer.name()
                    ),
                )),
                // A person answers pings only once they have added this user; they may
                // still take a request (a suggestion they downloaded from).
                Peer::Person(_) => true,
            },
            Err(_) => false,
        };

        let now = Utc::now();
        let expires_at = now + OFFER_TTL;
        let policy = SharePolicy {
            expires_at: Some(expires_at),
            ..Default::default()
        };
        let origin = ShareOrigin::DirectSend {
            peer_kind: peer.kind(),
            peer_id: peer.id(),
        };
        let share = self
            .create_p2p_share_as(
                paths,
                ShareMode::P2pInstant,
                policy,
                origin,
                Some(node.clone()),
            )
            .await?;
        let mut offer = OutgoingOffer {
            id: Uuid::new_v4(),
            share_id: share.id,
            peer_kind: peer.kind(),
            peer_id: peer.id(),
            node_id: node,
            peer_name: peer.name().to_owned(),
            name: share.name.clone(),
            total_bytes: share.total_bytes,
            file_count: share.file_count,
            local_path: single_source(&share),
            state: OutgoingState::Queued,
            attempts: 0,
            next_attempt_at: Some(now),
            error_code: None,
            created_at: now,
            updated_at: now,
            expires_at,
        };
        if !reachable {
            offer.attempts = 1;
            offer.next_attempt_at = Some(now + retry_delay(1));
        }
        if let Err(err) = self.state.db.insert_outgoing_offer(&offer) {
            let _ = self.state.end_share(share.id, ShareStatus::Failed);
            return Err(err.into());
        }
        self.state.emit_offers();
        if reachable {
            if let Some(offered) = self.offer_now(offer.id).await {
                offer = offered;
            }
        }
        Ok(offer)
    }

    /// Offer a queued send to its receiver now and record the answer. `None` when the offer
    /// is gone, or someone else is offering it at this moment.
    async fn offer_now(&self, id: Uuid) -> Option<OutgoingOffer> {
        let _sending = self.state.offers.begin_sending(id)?;
        let offer = self.state.db.get_outgoing_offer(id).ok().flatten()?;
        if offer.state != OutgoingState::Queued {
            return Some(offer);
        }
        let share = self.state.db.get_share(offer.share_id).ok().flatten();
        let Some(share) = share.filter(|share| share.status == ShareStatus::Active) else {
            // Ended under it (revoked by hand, expired, files gone); the sweep says how.
            return Some(offer);
        };
        // A device gets the v2 link with this device's current addresses (it can connect
        // without a lookup, and a device still on 0.1.0 can read it). A person gets the
        // share's own link, which carries no addresses (SP-15).
        let ticket_uri = match offer.peer_kind {
            PairKind::Device => match self.device_offer_uri(&share).await {
                Ok(uri) => uri,
                Err(err) => {
                    debug!(%err, "no addressed link for a device offer; sending the plain one");
                    share.share_uri.clone()
                }
            },
            PairKind::Person => share.share_uri.clone(),
        };
        let message = ControlMessage::OfferShare {
            ticket_uri,
            offer_id: Some(offer.id),
            sender: self.state.own_peer_info(),
            summary: Some(summary_of(&share)),
        };
        let reply = tokio::time::timeout(
            OFFER_TIMEOUT,
            self.p2p.send_control_to_node(&offer.node_id, &message),
        )
        .await;
        let answer = match reply {
            // `pending` first: it comes with `accepted: false` and is not a no.
            Ok(Ok(ControlMessage::OfferResponse { pending: true, .. })) => Answer::Waiting,
            Ok(Ok(ControlMessage::OfferResponse { accepted: true, .. })) => Answer::Accepted,
            Ok(Ok(ControlMessage::OfferResponse { code, .. }))
                if code.as_deref() == Some(refusal::BUSY) =>
            {
                Answer::Later
            }
            Ok(Ok(
                ControlMessage::OfferResponse { reason, code, .. }
                | ControlMessage::AuthorizeResponse {
                    allowed: false,
                    reason,
                    code,
                    ..
                },
            )) => Answer::Refused(ErrorCode::from_peer(
                code.as_deref(),
                reason.as_deref().unwrap_or_default(),
            )),
            Ok(Ok(_)) => Answer::Refused(ErrorCode::PeerRefused),
            Ok(Err(_)) | Err(_) => Answer::Later,
        };
        let now = Utc::now();
        let mut ended = None;
        let mut cancelled_meanwhile = false;
        let stored = self.state.db.update_outgoing_offer(id, |offer| {
            // The receiver may have authorised, or the user cancelled, while this waited.
            if offer.state != OutgoingState::Queued {
                cancelled_meanwhile = offer.state == OutgoingState::Cancelled;
                return false;
            }
            offer.updated_at = now;
            match answer {
                Answer::Accepted => offer.state = OutgoingState::Accepted,
                Answer::Waiting => offer.state = OutgoingState::Waiting,
                Answer::Refused(code) => {
                    offer.state = OutgoingState::Refused;
                    offer.error_code = Some(code.as_str().to_owned());
                    offer.next_attempt_at = None;
                    ended = Some(ShareStatus::Revoked);
                }
                Answer::Later => {
                    offer.attempts = offer.attempts.saturating_add(1);
                    let next = now + retry_delay(offer.attempts);
                    if next >= offer.expires_at {
                        offer.state = OutgoingState::Expired;
                        offer.next_attempt_at = None;
                        ended = Some(ShareStatus::Expired);
                    } else {
                        offer.next_attempt_at = Some(next);
                    }
                }
            }
            if offer.state != OutgoingState::Queued {
                offer.next_attempt_at = None;
            }
            true
        });
        let stored = match stored {
            Ok(stored) => stored,
            Err(err) => {
                warn!(%err, "could not record the answer to an offer");
                None
            }
        };
        if let Some(status) = ended {
            if let Err(err) = self.state.end_share(offer.share_id, status) {
                warn!(%err, "could not end the share of a refused offer");
            }
        }
        if cancelled_meanwhile && matches!(answer, Answer::Accepted | Answer::Waiting) {
            // The cancel's own note may have arrived before this offer did, and found
            // nothing to withdraw: the request it made would stay until it expired.
            self.send_note(&offer.node_id, ControlMessage::OfferCancel { offer_id: id })
                .await;
        }
        self.state.emit_offers();
        stored
    }

    /// Send a best-effort message (a cancel, a result) and forget about it.
    async fn send_note(&self, node: &str, note: ControlMessage) {
        let _ =
            tokio::time::timeout(NOTE_TIMEOUT, self.p2p.send_control_to_node(node, &note)).await;
    }

    /// Offer every queued send that is due at `now`, or every queued one when `all`.
    pub(super) async fn offer_due(&self, now: DateTime<Utc>, all: bool) {
        let due = if all {
            self.state.db.list_open_outgoing_offers().map(|offers| {
                offers
                    .into_iter()
                    .filter(|offer| offer.state == OutgoingState::Queued)
                    .collect()
            })
        } else {
            self.state.db.list_due_outgoing_offers(now)
        };
        let due = match due {
            Ok(due) => due,
            Err(err) => {
                warn!(%err, "could not list the sends to retry");
                return;
            }
        };
        self.offer_each(due).await;
    }

    /// Offer the queued sends to `nodes` now: they were just seen online.
    pub(super) async fn offer_to(&self, nodes: &HashSet<String>) {
        let Ok(open) = self.state.db.list_open_outgoing_offers() else {
            return;
        };
        let queued = open
            .into_iter()
            .filter(|offer| offer.state == OutgoingState::Queued && nodes.contains(&offer.node_id))
            .collect();
        self.offer_each(queued).await;
    }

    /// Offer each of `offers`: the peers at once, but one offer at a time to each peer.
    /// Several sends queued for one device would otherwise dial it all at once, and at
    /// start that is what left iroh unable to close its endpoint (see `spawn_offer_rounds`).
    async fn offer_each(&self, offers: Vec<OutgoingOffer>) {
        let mut by_node: HashMap<String, Vec<Uuid>> = HashMap::new();
        for offer in offers {
            by_node.entry(offer.node_id).or_default().push(offer.id);
        }
        let peers = by_node.into_values().map(|ids| async move {
            for id in ids {
                self.offer_now(id).await;
            }
        });
        crate::util::join_all(peers).await;
    }

    /// Every send this device made, the newest first, with the names as they are now.
    pub fn list_outgoing_offers(&self) -> anyhow::Result<Vec<OutgoingOffer>> {
        Ok(self.state.outgoing_offers()?)
    }

    /// Every request this device received, the newest first.
    pub fn list_incoming_offers(&self) -> anyhow::Result<Vec<IncomingOffer>> {
        Ok(self.state.incoming_offers()?)
    }

    /// Stop a send: its share is revoked (a download under way is cut) and the receiver is
    /// told, if it can be reached, so its request goes away.
    pub async fn cancel_offer(&self, id: Uuid) -> anyhow::Result<OutgoingOffer> {
        let now = Utc::now();
        let mut cancelled = false;
        let offer = self
            .state
            .db
            .update_outgoing_offer(id, |offer| {
                if offer.state.is_final() {
                    return false;
                }
                offer.state = OutgoingState::Cancelled;
                offer.next_attempt_at = None;
                offer.updated_at = now;
                cancelled = true;
                true
            })?
            .ok_or_else(offer_not_found)?;
        if !cancelled {
            if offer.state == OutgoingState::Cancelled {
                return Ok(offer);
            }
            anyhow::bail!(offer_not_found());
        }
        self.state.end_share(offer.share_id, ShareStatus::Revoked)?;
        self.state.emit_offers();
        self.send_note(&offer.node_id, ControlMessage::OfferCancel { offer_id: id })
            .await;
        Ok(offer)
    }

    /// "Copy link instead": the same files as an ordinary link (24 h, no other limits),
    /// and the send is cancelled. Returns the link share.
    pub async fn copy_link_instead(&self, id: Uuid) -> anyhow::Result<ShareRecord> {
        let offer = self
            .state
            .db
            .get_outgoing_offer(id)?
            .filter(|offer| !offer.state.is_final() || offer.state == OutgoingState::Refused)
            .ok_or_else(offer_not_found)?;
        let share = self
            .state
            .db
            .get_share(offer.share_id)?
            .ok_or_else(offer_not_found)?;
        let paths: Vec<PathBuf> = share.source_paths.iter().map(PathBuf::from).collect();
        let policy = SharePolicy {
            expires_at: Some(Utc::now() + OFFER_TTL),
            ..Default::default()
        };
        // The link first: if it cannot be made, the send is still there.
        let link = self
            .create_p2p_share(paths, ShareMode::P2pSeeding, policy)
            .await?;
        if !offer.state.is_final() {
            self.cancel_offer(id).await?;
        }
        Ok(link)
    }

    /// Accept a request: it is downloaded in the background, the usual way, after its
    /// content is checked against what it said it was. A suggested sender becomes one of
    /// the user's People.
    pub fn accept_offer(&self, id: Uuid) -> anyhow::Result<IncomingOffer> {
        let current = self
            .state
            .db
            .get_incoming_offer(id)?
            .ok_or_else(offer_not_found)?;
        if !current.state.can_accept() || current.expires_at <= Utc::now() {
            anyhow::bail!(offer_not_found());
        }
        let download_dir = self.config().download_dir;
        if !has_room_for(&download_dir, current.summary.total_bytes) {
            anyhow::bail!(AppError::new(
                ErrorCode::NoSpace,
                "there is not enough free space for these files"
            ));
        }
        let now = Utc::now();
        let mut accepted = false;
        let offer = self
            .state
            .db
            .update_incoming_offer(id, |offer| {
                if !offer.state.can_accept() {
                    return false;
                }
                offer.state = IncomingState::Accepted;
                offer.auto_accepted = false;
                offer.ignored_at = None;
                offer.error_code = None;
                offer.updated_at = now;
                accepted = true;
                true
            })?
            .ok_or_else(offer_not_found)?;
        if !accepted {
            anyhow::bail!(offer_not_found());
        }
        if offer.peer_kind == PairKind::Person {
            let promoted = self.state.db.update_contact(offer.peer_id, |contact| {
                if contact.state == ContactState::Suggested {
                    contact.state = ContactState::Accepted;
                }
            });
            if matches!(promoted, Ok(Some(_))) {
                self.state.emit_contacts();
            }
        }
        self.state.emit_offers();
        if self.state.offers.downloads.send(id).is_err() {
            anyhow::bail!(AppError::new(ErrorCode::Interrupted, "shutting down"));
        }
        Ok(offer)
    }

    /// Ignore a request: nothing is downloaded and the sender is not told. It stays in the
    /// list and can still be accepted until it expires.
    pub fn ignore_offer(&self, id: Uuid) -> anyhow::Result<IncomingOffer> {
        let now = Utc::now();
        let offer = self
            .state
            .db
            .update_incoming_offer(id, |offer| {
                if offer.state != IncomingState::Pending {
                    return false;
                }
                offer.state = IncomingState::Ignored;
                offer.ignored_at = Some(now);
                offer.updated_at = now;
                true
            })?
            .ok_or_else(offer_not_found)?;
        self.state.emit_offers();
        Ok(offer)
    }

    /// "Block" on a request from a person: they are blocked, and their open requests go.
    pub fn block_offer_sender(&self, id: Uuid) -> anyhow::Result<Contact> {
        let offer = self
            .state
            .db
            .get_incoming_offer(id)?
            .ok_or_else(offer_not_found)?;
        if offer.peer_kind == PairKind::Device {
            anyhow::bail!(AppError::new(
                ErrorCode::DeviceKindMismatch,
                "one of your own devices is removed, not blocked"
            ));
        }
        self.block_contact(offer.peer_id)
    }

    /// Download an accepted offer and record how it went.
    pub(super) async fn download_offer(&self, id: Uuid) {
        let Ok(Some(offer)) = self.state.db.get_incoming_offer(id) else {
            return;
        };
        if offer.state != IncomingState::Accepted {
            return;
        }
        let peer = self.state.peer_for_node(&offer.node_id);
        let limits = limits_for(&offer, self.config().receive.auto_accept_max_bytes);
        let options = ReceiveOptions {
            limits,
            peer: peer.as_ref().map(Peer::transfer_peer),
            offer_id: Some(offer.id),
        };
        let out_dir = self.config().download_dir;
        let outcome = self
            .receive_ticket_with(&offer.ticket_uri, None, Some(out_dir.clone()), &options)
            .await;
        let now = Utc::now();
        let too_large = outcome.as_ref().err().and_then(proven_too_large);
        let stored = self.state.db.update_incoming_offer(id, |offer| {
            // Cancelled by the sender (or expired) while it ran: that is how it ended.
            if offer.state != IncomingState::Accepted {
                return false;
            }
            offer.updated_at = now;
            match &outcome {
                Ok(paths) => {
                    offer.state = IncomingState::Completed;
                    offer.local_path = primary_local_path(&out_dir, paths);
                }
                // Larger than what is taken without asking: ask after all, showing what it
                // proved to be (and holding the download the user may allow to that).
                Err(_) if too_large.is_some() && offer.auto_accepted => {
                    if let Some((total_bytes, file_count)) = too_large {
                        offer.summary.total_bytes = total_bytes;
                        offer.summary.file_count = file_count;
                    }
                    offer.state = IncomingState::Pending;
                    offer.auto_accepted = false;
                }
                Err(err) => {
                    offer.state = IncomingState::Failed;
                    offer.error_code = Some(ErrorCode::of(err).as_str().to_owned());
                }
            }
            true
        });
        let finished = match stored {
            Ok(Some(offer)) => offer,
            Ok(None) => return,
            Err(err) => {
                warn!(%err, "could not record how a received offer ended");
                return;
            }
        };
        self.state.emit_offers();
        if let (Some(offer_id), true) = (
            finished.remote_offer_id,
            matches!(
                finished.state,
                IncomingState::Completed | IncomingState::Failed
            ),
        ) {
            let note = ControlMessage::OfferResult {
                offer_id,
                ok: finished.state == IncomingState::Completed,
            };
            self.send_note(&finished.node_id, note).await;
        }
    }

    /// Downloads of accepted offers that the last run did not finish start again: the
    /// sender still has the share, and authorising again is idempotent.
    pub(super) fn resume_offer_downloads(&self) {
        match self
            .state
            .db
            .list_incoming_offers_in(IncomingState::Accepted)
        {
            Ok(open) => {
                for offer in open {
                    let _ = self.state.offers.downloads.send(offer.id);
                }
            }
            Err(err) => warn!(%err, "could not list unfinished offer downloads"),
        }
    }

    /// The node ids of the desktops `presence` found online.
    pub(super) fn online_device_nodes(
        &self,
        presence: &[lightning_proto::DevicePresence],
    ) -> HashSet<String> {
        presence
            .iter()
            .filter(|p| p.online)
            .filter_map(|p| self.state.db.find_device_by_id(p.device_id).ok().flatten())
            .filter_map(|device| device.iroh_node_id)
            .collect()
    }

    /// Housekeeping for offers, run periodically: sends whose share is over end with it,
    /// requests expire, and what finished long ago is forgotten.
    pub(super) fn sweep_offers(&self, now: DateTime<Utc>) {
        if let Err(err) = self.state.sweep_offers(now) {
            warn!(%err, "could not sweep offers");
        }
    }
}

/// The one source file or folder of a share, for thumbnails.
fn single_source(share: &ShareRecord) -> Option<PathBuf> {
    match share.source_paths.as_slice() {
        [only] => Some(PathBuf::from(only)),
        _ => None,
    }
}

/// What a share contains, as an offer tells it.
fn summary_of(share: &ShareRecord) -> OfferSummary {
    let is_dir = match LightningTicket::decode_uri(&share.share_uri) {
        Ok(LightningTicket::P2p { is_dir, .. }) => is_dir,
        Ok(LightningTicket::P2pCompact(link)) => link.is_dir,
        _ => false,
    };
    let top_names = share
        .source_paths
        .iter()
        .filter_map(|path| Path::new(path).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .take(MAX_OFFER_TOP_NAMES)
        .collect();
    OfferSummary {
        name: share.name.clone(),
        file_count: share.file_count,
        total_bytes: share.total_bytes,
        is_dir,
        top_names,
    }
}

/// How an offer from one sender is treated.
struct Sender {
    peer: Peer,
    /// A device or an accepted contact: has the larger limits and the reserved slots.
    known: bool,
    /// Taken without asking, within the limits.
    auto: bool,
}

impl CoreState {
    /// The user's device or contact behind `node`, if there is one.
    fn peer_for_node(&self, node: &str) -> Option<Peer> {
        if let Ok(Some(device)) = self.db.find_device_by_node_id(node) {
            return Some(Peer::Device(device));
        }
        self.db
            .find_contact_by_node_id(node)
            .ok()
            .flatten()
            .map(Peer::Person)
    }

    /// The other side of a transfer with `node`, as the user knows them. Blocked contacts
    /// are not named.
    pub(crate) fn transfer_peer_for_node(&self, node: &str) -> Option<TransferPeer> {
        match self.peer_for_node(node)? {
            Peer::Person(contact) if contact.state == ContactState::Blocked => None,
            peer => Some(peer.transfer_peer()),
        }
    }

    /// Whether, and how, offers from `node` are taken.
    fn sender_of_offer(&self, node: &str, receive: &ReceiveConfig) -> Option<Sender> {
        match self.peer_for_node(node)? {
            // The user's own devices may always send.
            Peer::Device(device) => {
                // Removed meanwhile: no longer a device.
                let device = self.mark_device_seen(device.id, Utc::now())?;
                Some(Sender {
                    auto: device.auto_accept_files,
                    peer: Peer::Device(device),
                    known: true,
                })
            }
            Peer::Person(contact) => {
                let allowed = match (contact.state, receive.requests_from) {
                    (ContactState::Blocked, _) | (_, RequestPolicy::Nobody) => false,
                    (ContactState::Accepted, _) => true,
                    (ContactState::Suggested, RequestPolicy::People) => false,
                    (ContactState::Suggested, RequestPolicy::PeopleAndSenders) => {
                        contact.origin == ContactOrigin::ReceivedFrom
                    }
                    (ContactState::Suggested, RequestPolicy::PeopleAndRecent) => true,
                };
                if !allowed {
                    return None;
                }
                let known = contact.state == ContactState::Accepted;
                Some(Sender {
                    auto: known && contact.auto_accept,
                    known,
                    peer: Peer::Person(contact),
                })
            }
        }
    }

    /// A peer offers a share. Decide by who sends (see the module docs) and answer at once:
    /// taken now, a request for the user, busy, or the one refusal strangers get.
    pub(crate) fn receive_offer(&self, remote: &str, offer: ShareOffer) -> ControlMessage {
        let refuse =
            |reason: &str| ControlMessage::offer_refused(ErrorCode::PeerRefused.as_str(), reason);
        // The ticket must point back at the sender: an offer must not make this device
        // fetch from (and show itself to) a third party.
        // Either link version: v2 from a device (with addresses), compact from a person.
        let (share_id, name, is_dir) = match LightningTicket::decode_uri(&offer.ticket_uri) {
            Ok(
                ref ticket @ LightningTicket::P2p {
                    share_id,
                    ref name,
                    is_dir,
                    ..
                },
            ) if ticket_sender_node_id(ticket).as_deref() == Some(remote) => {
                (share_id, name.clone(), is_dir)
            }
            Ok(ref ticket @ LightningTicket::P2pCompact(ref link))
                if ticket_sender_node_id(ticket).as_deref() == Some(remote) =>
            {
                (link.share_id, String::new(), link.is_dir)
            }
            Ok(LightningTicket::P2p { .. } | LightningTicket::P2pCompact(_)) => {
                return refuse("ticket does not belong to the sender");
            }
            _ => return refuse("unsupported ticket"),
        };
        let claimed = offer.summary.is_some();
        let summary = offer
            .summary
            .unwrap_or(OfferSummary {
                name,
                is_dir,
                ..Default::default()
            })
            .sanitized();

        let config = self.config();
        let Some(sender) = self.sender_of_offer(remote, &config.receive) else {
            return ControlMessage::offer_not_allowed();
        };
        let busy = || {
            if sender.known {
                ControlMessage::offer_refused(refusal::BUSY, "too many requests right now")
            } else {
                ControlMessage::offer_not_allowed()
            }
        };
        let now = Utc::now();
        let _admission = self.offers.admission();
        let check = || -> Result<Option<ControlMessage>, lightning_storage::StorageError> {
            // Asked again (an answer that got lost, a retry): the same answer as before.
            if let Some(known) = self
                .db
                .find_incoming_offer(remote, offer.offer_id, share_id)?
            {
                return Ok(Some(match known.state {
                    IncomingState::Accepted | IncomingState::Completed => {
                        ControlMessage::offer_accepted()
                    }
                    IncomingState::Pending | IncomingState::Ignored | IncomingState::Failed => {
                        ControlMessage::offer_pending()
                    }
                    IncomingState::Cancelled | IncomingState::Expired => {
                        ControlMessage::offer_not_allowed()
                    }
                }));
            }
            if self
                .db
                .count_incoming_offers_since(remote, now - TimeDelta::minutes(1))?
                >= OFFERS_PER_MINUTE
            {
                return Ok(Some(busy()));
            }
            if !sender.known {
                if self.is_muted(remote, now)? {
                    return Ok(Some(ControlMessage::offer_not_allowed()));
                }
                if self
                    .db
                    .count_incoming_offers_since(remote, now - TimeDelta::days(1))?
                    >= SUGGESTED_PER_DAY
                {
                    return Ok(Some(busy()));
                }
            }
            Ok(None)
        };
        match check() {
            Ok(Some(reply)) => return reply,
            Ok(None) => {}
            Err(err) => {
                warn!(%err, "could not look up earlier offers; refusing this one");
                return busy();
            }
        }

        let auto = sender.auto && self.takes_without_asking(&summary, claimed, &config);
        let can_be_asked = offer.offer_id.is_some() && claimed;
        if !auto && !can_be_asked {
            // A sender from before requests takes anything but a yes as a no and withdraws
            // the share, so a request it made could never be accepted. Every later sender
            // says what it sends, and a request is accepted for that and held to it: one
            // that says nothing would be a blank cheque.
            return refuse("this device asks before taking files; update Lightning on the sender");
        }
        if !auto {
            match self.has_room_for_request(remote, sender.known) {
                Ok(true) => {}
                Ok(false) => return busy(),
                Err(err) => {
                    warn!(%err, "could not count waiting requests; refusing this one");
                    return busy();
                }
            }
        }

        let shown_name = sender.peer.name().to_owned();
        let row = IncomingOffer {
            id: Uuid::new_v4(),
            remote_offer_id: offer.offer_id,
            node_id: remote.to_owned(),
            peer_kind: sender.peer.kind(),
            peer_id: sender.peer.id(),
            not_in_people: !sender.known,
            name_conflict: !sender.known && self.name_is_taken(&shown_name, remote),
            shown_name,
            share_id,
            ticket_uri: offer.ticket_uri,
            summary,
            auto_accepted: auto,
            state: if auto {
                IncomingState::Accepted
            } else {
                IncomingState::Pending
            },
            ignored_at: None,
            error_code: None,
            local_path: None,
            created_at: now,
            updated_at: now,
            expires_at: now + OFFER_TTL,
        };
        if let Err(err) = self.db.insert_incoming_offer(&row) {
            warn!(%err, "could not store an offer; refusing it");
            return busy();
        }
        drop(_admission);
        self.emit_offers();
        if auto {
            if self.offers.downloads.send(row.id).is_err() {
                return refuse("receiver is shutting down");
            }
            ControlMessage::offer_accepted()
        } else {
            debug!(kind = ?row.peer_kind, "an offer is waiting for the user");
            ControlMessage::offer_pending()
        }
    }

    /// Whether an offer from a sender set to auto-accept is taken without asking: within
    /// the size limit, with room on disk, and with few enough such downloads open.
    /// An offer that said nothing about its size (`claimed` false: a 0.1.0 sender), or whose
    /// summary names no files, may be as large as the cap, and needs the room for that.
    fn takes_without_asking(
        &self,
        summary: &OfferSummary,
        claimed: bool,
        config: &crate::config::AppConfig,
    ) -> bool {
        let cap = config.receive.auto_accept_max_bytes;
        if summary.total_bytes > cap {
            return false;
        }
        // Only a claim the download is held to counts: `limits_for` holds an auto-accepted
        // download to its summary only when that names files.
        let held_to_claim = claimed && summary.file_count > 0;
        let at_most = if held_to_claim {
            summary.total_bytes
        } else {
            cap
        };
        if !has_room_for(&config.download_dir, at_most) {
            return false;
        }
        match self.db.list_incoming_offers_in(IncomingState::Accepted) {
            Ok(open) => open.iter().filter(|offer| offer.auto_accepted).count() < AUTO_OPEN,
            Err(_) => false,
        }
    }

    /// Whether another request from `remote` fits: per sender, and in the queue as a whole,
    /// where the last few places are kept for devices and accepted contacts.
    fn has_room_for_request(
        &self,
        remote: &str,
        known: bool,
    ) -> Result<bool, lightning_storage::StorageError> {
        let waiting = [IncomingState::Pending];
        let theirs = self.db.count_incoming_offers_in(&waiting, Some(remote))?;
        let per_sender = if known {
            PENDING_PER_SENDER
        } else {
            SUGGESTED_PENDING
        };
        if theirs >= per_sender {
            return Ok(false);
        }
        let total = self.db.count_incoming_offers_in(&waiting, None)?;
        let limit = if known {
            PENDING_TOTAL
        } else {
            PENDING_TOTAL - RESERVED_FOR_KNOWN
        };
        Ok(total < limit)
    }

    /// The user ignored this suggestion's last few requests: it is not heard for a while.
    pub(super) fn is_muted(
        &self,
        remote: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, lightning_storage::StorageError> {
        let recent = self
            .db
            .recent_incoming_offers_from(remote, MUTE_AFTER_IGNORES)?;
        if recent.len() < MUTE_AFTER_IGNORES {
            return Ok(false);
        }
        let ignored: Option<Vec<DateTime<Utc>>> =
            recent.iter().map(|offer| offer.ignored_at).collect();
        Ok(ignored
            .and_then(|times| times.into_iter().max())
            .is_some_and(|last| now - last < MUTE_FOR))
    }

    /// Whether one of the user's devices or other contacts goes by `name`.
    fn name_is_taken(&self, name: &str, node: &str) -> bool {
        let same = |other: &str| other.to_lowercase() == name.to_lowercase();
        let devices = self.db.list_devices().unwrap_or_default();
        let contacts = self.db.list_contacts().unwrap_or_default();
        devices
            .iter()
            .filter(|device| device.iroh_node_id.as_deref() != Some(node))
            .any(|device| same(&device.name))
            || contacts
                .iter()
                .filter(|contact| {
                    contact.node_id != node && contact.state != ContactState::Suggested
                })
                .any(|contact| same(&contact.name))
    }

    /// The sender withdrew an offer. Only the node that made it can.
    pub(crate) fn offer_cancelled_by(&self, remote: &str, offer_id: Uuid) {
        let Ok(Some(offer)) = self
            .db
            .find_incoming_offer(remote, Some(offer_id), Uuid::nil())
        else {
            return;
        };
        if offer.remote_offer_id != Some(offer_id) {
            return;
        }
        let now = Utc::now();
        let changed = self.db.update_incoming_offer(offer.id, |offer| {
            if offer.state.is_final() {
                return false;
            }
            offer.state = IncomingState::Cancelled;
            offer.updated_at = now;
            true
        });
        if matches!(changed, Ok(Some(ref offer)) if offer.state == IncomingState::Cancelled) {
            self.emit_offers();
        }
    }

    /// The receiver of one of this device's offers says how its download ended. Only the
    /// node it was offered to can, and only a failure changes anything: whether it was
    /// delivered, this side sees for itself.
    pub(crate) fn offer_result_from(&self, remote: &str, offer_id: Uuid, ok: bool) {
        if ok {
            return;
        }
        let now = Utc::now();
        let changed = self.db.update_outgoing_offer(offer_id, |offer| {
            if offer.node_id != remote || offer.state != OutgoingState::Accepted {
                return false;
            }
            offer.state = OutgoingState::Failed;
            offer.updated_at = now;
            true
        });
        if matches!(changed, Ok(Some(ref offer)) if offer.state == OutgoingState::Failed && offer.node_id == remote)
        {
            self.emit_offers();
        }
    }

    /// The direct send to `node` that one of `scopes` (the shares a served download runs
    /// under) belongs to: its outgoing offer's id.
    pub(crate) fn outgoing_offer_for(&self, scopes: &[Uuid], node: &str) -> Option<Uuid> {
        scopes.iter().find_map(|share_id| {
            self.db
                .find_outgoing_offer_for_share(*share_id)
                .ok()
                .flatten()
                .filter(|offer| offer.node_id == node)
                .map(|offer| offer.id)
        })
    }

    /// The audience of a direct send authorised for it: the receiver is fetching it.
    pub(crate) fn direct_send_authorized(&self, share_id: Uuid, node: &str) {
        let Ok(Some(offer)) = self.db.find_outgoing_offer_for_share(share_id) else {
            return;
        };
        let now = Utc::now();
        let changed = self.db.update_outgoing_offer(offer.id, |offer| {
            let open = matches!(
                offer.state,
                OutgoingState::Queued | OutgoingState::Waiting | OutgoingState::Failed
            );
            if offer.node_id != node || !open {
                return false;
            }
            offer.state = OutgoingState::Accepted;
            offer.next_attempt_at = None;
            offer.updated_at = now;
            true
        });
        if matches!(changed, Ok(Some(ref offer)) if offer.state == OutgoingState::Accepted) {
            self.emit_offers();
        }
    }

    /// The provider saw `node` take everything of `scopes`. For a direct send to that node
    /// this is delivery: the offer is done and its share ends.
    pub(crate) fn direct_send_delivered(&self, scopes: &[Uuid], node: &str) {
        for share_id in scopes {
            let Ok(Some(offer)) = self.db.find_outgoing_offer_for_share(*share_id) else {
                continue;
            };
            if offer.node_id != node {
                continue;
            }
            let now = Utc::now();
            let delivered = self.db.update_outgoing_offer(offer.id, |offer| {
                if offer.state.is_final() {
                    return false;
                }
                offer.state = OutgoingState::Delivered;
                offer.next_attempt_at = None;
                offer.error_code = None;
                offer.updated_at = now;
                true
            });
            if matches!(delivered, Ok(Some(ref offer)) if offer.state == OutgoingState::Delivered) {
                if let Err(err) = self.end_share(*share_id, ShareStatus::Completed) {
                    warn!(%err, "could not end a delivered direct send");
                }
                self.emit_offers();
            }
        }
    }

    fn sweep_offers(&self, now: DateTime<Utc>) -> Result<(), lightning_storage::StorageError> {
        let mut changed = false;
        for offer in self.db.list_open_outgoing_offers()? {
            let status = self.db.get_share(offer.share_id)?.map(|share| share.status);
            let (state, code, end) = match status {
                _ if offer.expires_at <= now => {
                    (OutgoingState::Expired, None, Some(ShareStatus::Expired))
                }
                Some(ShareStatus::Active) => continue,
                Some(ShareStatus::Expired) => (OutgoingState::Expired, None, None),
                Some(ShareStatus::Revoked) => (OutgoingState::Cancelled, None, None),
                // Its files are gone, or it went away: nothing will deliver it.
                Some(ShareStatus::Failed) | None => (
                    OutgoingState::Expired,
                    Some(ErrorCode::FileNotFound.as_str().to_owned()),
                    None,
                ),
                // Ended as delivered by a path that is not this one: say so.
                Some(ShareStatus::Completed) => (OutgoingState::Delivered, None, None),
            };
            let stored = self.db.update_outgoing_offer(offer.id, |offer| {
                if offer.state.is_final() {
                    return false;
                }
                offer.state = state;
                offer.error_code = code.clone().or(offer.error_code.take());
                offer.next_attempt_at = None;
                offer.updated_at = now;
                true
            })?;
            changed |= stored.is_some_and(|offer| offer.state == state);
            if let Some(end) = end {
                self.end_share(offer.share_id, end)?;
            }
        }
        // Not `accepted`: its download is queued or running and records how it ends, which
        // an expiry here would throw away (a completed download would be shown as expired).
        // If the sender's share ran out meanwhile, the download fails, and that row expires.
        for state in [
            IncomingState::Pending,
            IncomingState::Ignored,
            IncomingState::Failed,
        ] {
            for offer in self.db.list_incoming_offers_in(state)? {
                if offer.expires_at > now {
                    continue;
                }
                let stored = self.db.update_incoming_offer(offer.id, |offer| {
                    if offer.state.is_final() {
                        return false;
                    }
                    offer.state = IncomingState::Expired;
                    offer.updated_at = now;
                    true
                })?;
                changed |= stored.is_some_and(|offer| offer.state == IncomingState::Expired);
            }
        }
        let forgotten = self
            .db
            .delete_final_outgoing_offers_before(now - KEEP_FINISHED)?
            + self
                .db
                .delete_final_incoming_offers_before(now - KEEP_FINISHED)?;
        if changed || forgotten > 0 {
            self.emit_offers();
        }
        Ok(())
    }

    /// Outgoing offers with the receiver's current name.
    fn outgoing_offers(&self) -> Result<Vec<OutgoingOffer>, lightning_storage::StorageError> {
        let mut offers = self.db.list_outgoing_offers()?;
        for offer in &mut offers {
            let current = match offer.peer_kind {
                PairKind::Device => self
                    .db
                    .find_device_by_id(offer.peer_id)?
                    .map(|device| device.name),
                PairKind::Person => self.db.get_contact(offer.peer_id)?.map(|c| c.name),
            };
            if let Some(name) = current {
                offer.peer_name = name;
            }
        }
        Ok(offers)
    }

    /// Incoming offers with the sender's current name in this user's records.
    fn incoming_offers(&self) -> Result<Vec<IncomingOffer>, lightning_storage::StorageError> {
        let mut offers = self.db.list_incoming_offers()?;
        for offer in &mut offers {
            if let Some(peer) = self.peer_for_node(&offer.node_id) {
                offer.shown_name = peer.name().to_owned();
                offer.not_in_people =
                    matches!(&peer, Peer::Person(c) if c.state != ContactState::Accepted);
            }
        }
        Ok(offers)
    }

    pub(crate) fn emit_offers(&self) {
        let lists = self
            .incoming_offers()
            .and_then(|incoming| Ok((incoming, self.outgoing_offers()?)));
        match lists {
            Ok((incoming, outgoing)) => {
                let _ = self
                    .events
                    .send(AppEvent::OffersUpdated { incoming, outgoing });
            }
            Err(err) => warn!(%err, "could not list offers"),
        }
    }

    /// `node` was just removed or blocked: its open requests go, and so do the sends to it.
    /// A send's share is for its audience alone, and that audience would otherwise keep the
    /// right to fetch it (and a removed device that still trusts this one would take a queued
    /// send without asking at the next retry).
    pub(crate) fn forget_offers_with(&self, node: &str) {
        let mut changed = match self.db.delete_open_incoming_offers_from(node) {
            Ok(dropped) => dropped > 0,
            Err(err) => {
                warn!(%err, "could not drop the requests of a removed peer");
                false
            }
        };
        let open = match self.db.list_open_outgoing_offers() {
            Ok(open) => open,
            Err(err) => {
                warn!(%err, "could not list the sends to a removed peer");
                Vec::new()
            }
        };
        let now = Utc::now();
        for offer in open.into_iter().filter(|offer| offer.node_id == node) {
            let cancelled = self.db.update_outgoing_offer(offer.id, |offer| {
                if offer.state.is_final() {
                    return false;
                }
                offer.state = OutgoingState::Cancelled;
                offer.next_attempt_at = None;
                offer.updated_at = now;
                true
            });
            match cancelled {
                Ok(Some(row)) if row.state == OutgoingState::Cancelled => {
                    changed = true;
                    if let Err(err) = self.end_share(offer.share_id, ShareStatus::Revoked) {
                        warn!(%err, "could not end a send to a removed peer");
                    }
                }
                Ok(_) => {}
                Err(err) => warn!(%err, "could not cancel a send to a removed peer"),
            }
        }
        if changed {
            self.emit_offers();
        }
    }
}

/// The background half: downloads of accepted offers, a few at a time.
pub(super) fn spawn_offer_downloads(
    svc: &Arc<LightningService>,
    mut accepted: mpsc::UnboundedReceiver<Uuid>,
) {
    let weak = Arc::downgrade(svc);
    let slots = Arc::new(Semaphore::new(DOWNLOADS_AT_ONCE));
    tokio::spawn(async move {
        while let Some(id) = accepted.recv().await {
            let Some(svc) = weak.upgrade() else {
                break;
            };
            let slots = slots.clone();
            tokio::spawn(async move {
                let Ok(_slot) = slots.acquire_owned().await else {
                    return;
                };
                svc.download_offer(id).await;
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_slow_down_to_every_ten_minutes() {
        let delays: Vec<i64> = (1..=6).map(|n| retry_delay(n).num_seconds()).collect();
        assert_eq!(delays, vec![30, 120, 300, 600, 600, 600]);
        assert_eq!(retry_delay(0).num_seconds(), 30);
        assert_eq!(retry_delay(u32::MAX).num_seconds(), 600);
    }

    #[test]
    fn an_accepted_request_is_held_to_its_summary() {
        let now = Utc::now();
        let mut offer = IncomingOffer {
            id: Uuid::new_v4(),
            remote_offer_id: Some(Uuid::new_v4()),
            node_id: "node".into(),
            peer_kind: PairKind::Person,
            peer_id: Uuid::new_v4(),
            shown_name: "Anna".into(),
            not_in_people: false,
            name_conflict: false,
            share_id: Uuid::new_v4(),
            ticket_uri: "lightning://v2/x".into(),
            summary: OfferSummary::default(),
            auto_accepted: false,
            state: IncomingState::Accepted,
            ignored_at: None,
            error_code: None,
            local_path: None,
            created_at: now,
            updated_at: now,
            expires_at: now + OFFER_TTL,
        };
        let nothing = ExpectedContent {
            total_bytes: 0,
            file_count: 0,
        };
        // A request that claims nothing may bring nothing, and has no size cap besides.
        assert_eq!(
            limits_for(&offer, 10),
            ContentLimits {
                max_bytes: None,
                expect: Some(nothing)
            }
        );
        // Taken without asking from a sender that said nothing: the cap alone.
        offer.auto_accepted = true;
        assert_eq!(
            limits_for(&offer, 10),
            ContentLimits {
                max_bytes: Some(10),
                expect: None
            }
        );
        offer.summary.file_count = 2;
        offer.summary.total_bytes = 9;
        assert_eq!(
            limits_for(&offer, 10).expect,
            Some(ExpectedContent {
                total_bytes: 9,
                file_count: 2
            })
        );
        assert!(space_needed(u64::MAX) == u64::MAX);
    }
}
