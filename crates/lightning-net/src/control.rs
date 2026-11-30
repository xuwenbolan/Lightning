//! The `lightning/ctrl/1` control protocol: one JSON request and one JSON reply per connection.
//!
//! Anyone who knows this node's id can open a control connection, so the accepting side treats
//! every connection as hostile until the delegate says otherwise: how much it may send is
//! decided before a byte of the request is read, every wait is bounded, the number of
//! connections a peer (and all strangers together) can hold is capped, and what gets logged
//! about refusals is rate limited and never contains what the peer sent.

use crate::node::{classify_connection, connection_on_lan};
use iroh::{
    endpoint::{Connection, ConnectionError},
    protocol::{AcceptError, ProtocolHandler},
    Endpoint, EndpointAddr,
};
use lightning_proto::{
    refusal, ChannelKind, ClipboardItem, ControlMessage, OfferSummary, PairKind, PeerInfo,
    CONTROL_ALPN,
};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use thiserror::Error;
use tracing::{debug, warn};
use uuid::Uuid;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// An `OfferShare` as it arrived. Everything but the connection's node id is the sender's
/// word: `sender` and `summary` are unsanitised display text.
#[derive(Debug, Clone)]
pub struct ShareOffer {
    pub ticket_uri: String,
    pub offer_id: Option<Uuid>,
    pub sender: Option<PeerInfo>,
    pub summary: Option<OfferSummary>,
}

/// Application-level delegate invoked on incoming `lightning/ctrl/1` control messages.
pub trait ControlDelegate: Send + Sync + std::fmt::Debug {
    /// Whether `remote_node_id` is one of the user's own trusted devices. Asked before
    /// anything is read from the peer: it decides how large a request the peer may send and
    /// which connection budget it draws from. Everyone else is a stranger.
    fn is_trusted_device(&self, _remote_node_id: &str) -> bool {
        false
    }

    /// Whether the user has blocked `remote_node_id`. Every request from a blocked node gets
    /// the generic refusal, whatever it asks.
    fn is_blocked(&self, _remote_node_id: &str) -> bool {
        false
    }

    /// Whether a `Ping` from `remote_node_id` gets its `Pong`. Answering tells the asker that
    /// this device is online right now, which is not for anyone who merely has an old link.
    fn answers_ping(&self, remote_node_id: &str) -> bool {
        self.is_trusted_device(remote_node_id)
    }

    /// `requester` is who the peer says it is: display text, unsanitised.
    fn on_authorize_share<'a>(
        &'a self,
        remote_node_id: String,
        share_id: Uuid,
        password: Option<String>,
        requester: Option<PeerInfo>,
    ) -> BoxFuture<'a, ControlMessage>;

    /// `on_lan`: the push arrived over a direct path to a local-network address
    /// ([`connection_on_lan`]). The clipboard only syncs on the same local network, so a
    /// push with `on_lan == false` must be refused, whoever sent it.
    ///
    /// `ephemeral`: the text is for the system clipboard only and must not be recorded
    /// anywhere ([`ControlMessage::ClipboardPush`]).
    fn on_clipboard_push<'a>(
        &'a self,
        remote_node_id: String,
        item: ClipboardItem,
        ephemeral: bool,
        on_lan: bool,
    ) -> BoxFuture<'a, bool>;

    /// What is behind `share_id`, for a receiver deciding whether to download it: a
    /// [`ControlMessage::ShareDescription`]. Must neither count a download nor grant a lease.
    /// By default this node does not describe its shares.
    fn on_describe_share<'a>(
        &'a self,
        _remote_node_id: String,
        _share_id: Uuid,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async { ControlMessage::unsupported() })
    }

    /// A peer offers a share for us to fetch. Refused unless the application says otherwise.
    fn on_share_offer<'a>(
        &'a self,
        _remote_node_id: String,
        _offer: ShareOffer,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async { ControlMessage::offer_not_allowed() })
    }

    /// A peer withdraws an offer it made. The reply is the same whatever the application
    /// does with it, so the application only has to make sure the peer made that offer.
    fn on_offer_cancel<'a>(
        &'a self,
        _remote_node_id: String,
        _offer_id: Uuid,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    /// A peer says how its download of an offer of ours ended. A hint, answered like
    /// [`on_offer_cancel`](Self::on_offer_cancel).
    fn on_offer_result<'a>(
        &'a self,
        _remote_node_id: String,
        _offer_id: Uuid,
        _ok: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    /// A peer presents the secret of an invite this device made. `peer` is who it says it
    /// is: display text, unsanitised. Refused unless the application says otherwise.
    fn on_pair_request<'a>(
        &'a self,
        _remote_node_id: String,
        _invite_id: Uuid,
        _secret: String,
        _kind: PairKind,
        _peer: Option<PeerInfo>,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async {
            ControlMessage::pair_refused(refusal::PEER_REFUSED, "pairing is not accepted here")
        })
    }
}

/// Default permissive/no-op control delegate for standalone CLI / testing.
#[derive(Debug, Default)]
pub struct NoopControlDelegate;

impl ControlDelegate for NoopControlDelegate {
    fn answers_ping(&self, _remote_node_id: &str) -> bool {
        true
    }

    fn on_authorize_share<'a>(
        &'a self,
        _remote_node_id: String,
        _share_id: Uuid,
        _password: Option<String>,
        _requester: Option<PeerInfo>,
    ) -> BoxFuture<'a, ControlMessage> {
        Box::pin(async {
            ControlMessage::AuthorizeResponse {
                allowed: true,
                reason: None,
                remaining_downloads: None,
                code: None,
                total_bytes: None,
                file_count: None,
                sender: None,
            }
        })
    }

    fn on_clipboard_push<'a>(
        &'a self,
        _remote_node_id: String,
        _item: ClipboardItem,
        _ephemeral: bool,
        _on_lan: bool,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

/// Close code of a control connection that ran its course.
const CLOSE_DONE: u32 = 0;
/// Close code: too many control connections, from this peer or from strangers altogether.
pub const CONTROL_CLOSE_BUSY: u32 = 1;
/// Close code: the request was too large, too slow, or not a control message.
pub const CONTROL_CLOSE_INVALID: u32 = 2;

/// Replies are a few fields; nothing a peer answers with is larger than this.
const MAX_REPLY_BYTES: usize = 64 * 1024;

/// What the accepting side allows a peer. The defaults are what production uses.
#[derive(Debug, Clone)]
pub struct ControlLimits {
    /// Largest request from anyone who is not a trusted device. Every request a stranger may
    /// legitimately send (authorise, offer, ping) is a few hundred bytes.
    pub stranger_message_bytes: usize,
    /// Largest request from a trusted device: a clipboard push of 1 MiB of text, which JSON
    /// escaping can inflate six-fold.
    pub trusted_message_bytes: usize,
    /// How long a stranger has to open its stream and deliver the whole request.
    pub stranger_read_timeout: Duration,
    /// The same for a trusted device, whose request may be megabytes over a relay.
    pub trusted_read_timeout: Duration,
    /// How long the application may take to answer.
    pub handle_timeout: Duration,
    /// How long the peer has to take the reply.
    pub write_timeout: Duration,
    /// How long to wait for the peer to close after the reply before closing ourselves.
    pub linger: Duration,
    /// Control connections one stranger may have open at once.
    pub per_stranger: usize,
    /// Control connections all strangers together may have open at once. Trusted devices are
    /// counted apart, so strangers cannot crowd out clipboard sync and offers.
    pub all_strangers: usize,
    /// Control connections one trusted device may have open at once.
    pub per_trusted: usize,
}

impl Default for ControlLimits {
    fn default() -> Self {
        Self {
            stranger_message_bytes: 64 * 1024,
            trusted_message_bytes: 8 * 1024 * 1024,
            stranger_read_timeout: Duration::from_secs(10),
            trusted_read_timeout: Duration::from_secs(30),
            handle_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(10),
            linger: Duration::from_secs(5),
            per_stranger: 4,
            all_strangers: 64,
            per_trusted: 16,
        }
    }
}

/// Lets one log line through per interval and counts the ones it held back, so a peer that
/// misbehaves in a loop costs one line now and then instead of one per attempt.
#[derive(Debug)]
pub(crate) struct LogLimiter {
    every: Duration,
    state: Mutex<LogWindow>,
}

#[derive(Debug, Default)]
struct LogWindow {
    last: Option<Instant>,
    held_back: u64,
}

impl LogLimiter {
    pub(crate) fn new(every: Duration) -> Self {
        Self {
            every,
            state: Mutex::default(),
        }
    }

    /// `Some(n)` when a line may be written now, `n` being how many were held back since the
    /// last one; `None` when this one is held back too.
    pub(crate) fn admit(&self) -> Option<u64> {
        self.admit_at(Instant::now())
    }

    fn admit_at(&self, now: Instant) -> Option<u64> {
        let mut window = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match window.last {
            Some(last) if now.saturating_duration_since(last) < self.every => {
                window.held_back += 1;
                None
            }
            _ => {
                window.last = Some(now);
                Some(std::mem::take(&mut window.held_back))
            }
        }
    }
}

/// How often a refused connection is worth a log line.
pub(crate) const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Who holds how many control connections right now.
#[derive(Debug, Default)]
struct Slots {
    strangers: usize,
    per_peer: HashMap<String, usize>,
}

/// One control connection's place in the budget, given back when dropped.
struct SlotGuard {
    shared: Arc<Shared>,
    peer: String,
    trusted: bool,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut slots = self
            .shared
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.trusted {
            slots.strangers = slots.strangers.saturating_sub(1);
        }
        if let Some(count) = slots.per_peer.get_mut(&self.peer) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                // Keeps the map as small as the number of peers connected right now.
                slots.per_peer.remove(&self.peer);
            }
        }
    }
}

#[derive(Debug)]
struct Shared {
    limits: ControlLimits,
    slots: Mutex<Slots>,
    refusals: LogLimiter,
}

impl Shared {
    fn acquire(self: &Arc<Self>, peer: &str, trusted: bool) -> Option<SlotGuard> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let held = slots.per_peer.get(peer).copied().unwrap_or(0);
        let per_peer = if trusted {
            self.limits.per_trusted
        } else {
            self.limits.per_stranger
        };
        if held >= per_peer || (!trusted && slots.strangers >= self.limits.all_strangers) {
            return None;
        }
        if !trusted {
            slots.strangers += 1;
        }
        *slots.per_peer.entry(peer.to_owned()).or_default() += 1;
        Some(SlotGuard {
            shared: self.clone(),
            peer: peer.to_owned(),
            trusted,
        })
    }

    /// Record that a connection was turned away. The peer's id and whatever it sent stay out
    /// of the log: the first is not for info-level logs, the second is the peer's to choose.
    fn log_refusal(&self, why: &'static str, trusted: bool) {
        if let Some(held_back) = self.refusals.admit() {
            warn!(why, trusted, held_back, "refused a control connection");
        }
    }
}

/// `iroh` ProtocolHandler for `lightning/ctrl/1` ALPN.
#[derive(Debug, Clone)]
pub struct LightningControlProtocol {
    delegate: Arc<dyn ControlDelegate>,
    shared: Arc<Shared>,
    /// Whether a connection is on the local network. [`connection_on_lan`]; tests replace it,
    /// since every in-process endpoint is on loopback.
    on_lan: fn(&Connection) -> bool,
}

impl LightningControlProtocol {
    pub fn new(delegate: Arc<dyn ControlDelegate>) -> Self {
        Self::with_limits(delegate, ControlLimits::default())
    }

    pub fn with_limits(delegate: Arc<dyn ControlDelegate>, limits: ControlLimits) -> Self {
        Self {
            delegate,
            shared: Arc::new(Shared {
                limits,
                slots: Mutex::default(),
                refusals: LogLimiter::new(REFUSAL_LOG_INTERVAL),
            }),
            on_lan: connection_on_lan,
        }
    }

    /// Judge the path of incoming connections with `on_lan` instead of
    /// [`connection_on_lan`].
    #[cfg(test)]
    pub(crate) fn with_lan_check(mut self, on_lan: fn(&Connection) -> bool) -> Self {
        self.on_lan = on_lan;
        self
    }

    /// Read the one request of a connection, within the size and time this peer is allowed.
    async fn read_request(
        &self,
        connection: &Connection,
        trusted: bool,
    ) -> Result<(iroh::endpoint::SendStream, ControlMessage), &'static str> {
        let limits = &self.shared.limits;
        let (max_bytes, patience) = if trusted {
            (limits.trusted_message_bytes, limits.trusted_read_timeout)
        } else {
            (limits.stranger_message_bytes, limits.stranger_read_timeout)
        };
        let read = async {
            let (send, mut recv) = connection.accept_bi().await.map_err(|_| "no request")?;
            let raw = recv
                .read_to_end(max_bytes)
                .await
                .map_err(|_| "request too large or cut short")?;
            // Parsed here so the raw bytes are freed before the request is handled, not kept
            // for as long as the peer leaves the connection open.
            let msg = serde_json::from_slice(&raw).map_err(|_| "not a control message")?;
            Ok((send, msg))
        };
        tokio::time::timeout(patience, read)
            .await
            .unwrap_or(Err("request too slow"))
    }

    /// `on_lan`: whether the request came over a direct path to the local network. Only
    /// judged for the requests that depend on it (a clipboard push); `false` otherwise.
    async fn dispatch(
        &self,
        remote_id: String,
        msg: ControlMessage,
        on_lan: bool,
    ) -> ControlMessage {
        if self.delegate.is_blocked(&remote_id) {
            // The answer a stranger gets to the same request, so a blocked peer cannot tell
            // it is blocked.
            return match msg {
                ControlMessage::OfferShare { .. } => ControlMessage::offer_not_allowed(),
                ControlMessage::OfferCancel { .. } | ControlMessage::OfferResult { .. } => {
                    ControlMessage::offer_noted()
                }
                ControlMessage::Ping { .. } => not_paired(),
                _ => ControlMessage::refused(refusal::PEER_REFUSED, "refused"),
            };
        }
        match msg {
            ControlMessage::AuthorizeShare {
                share_id,
                password,
                requester,
            } => {
                self.delegate
                    .on_authorize_share(remote_id, share_id, password, requester)
                    .await
            }
            ControlMessage::ClipboardPush { item, ephemeral } => {
                let item_id = item.id;
                if self
                    .delegate
                    .on_clipboard_push(remote_id, item, ephemeral, on_lan)
                    .await
                {
                    ControlMessage::ClipboardAck { item_id }
                } else {
                    debug!(
                        on_lan,
                        "refused a clipboard push: untrusted or disabled peer, or not on the LAN"
                    );
                    ControlMessage::refused(refusal::PEER_REFUSED, "clipboard sync refused")
                }
            }
            ControlMessage::OfferShare {
                ticket_uri,
                offer_id,
                sender,
                summary,
            } => {
                let offer = ShareOffer {
                    ticket_uri,
                    offer_id,
                    sender,
                    summary,
                };
                self.delegate.on_share_offer(remote_id, offer).await
            }
            ControlMessage::OfferCancel { offer_id } => {
                self.delegate.on_offer_cancel(remote_id, offer_id).await;
                ControlMessage::offer_noted()
            }
            ControlMessage::OfferResult { offer_id, ok } => {
                self.delegate.on_offer_result(remote_id, offer_id, ok).await;
                ControlMessage::offer_noted()
            }
            ControlMessage::Ping { ts_ms } if self.delegate.answers_ping(&remote_id) => {
                let as_device = self.delegate.is_trusted_device(&remote_id);
                ControlMessage::Pong {
                    ts_ms,
                    as_device,
                    // Only a device can be sent the clipboard; nobody else needs to know.
                    ephemeral_clipboard: as_device,
                }
            }
            ControlMessage::Ping { .. } => not_paired(),
            ControlMessage::PairRequest {
                invite_id,
                secret,
                kind,
                peer,
            } => {
                self.delegate
                    .on_pair_request(remote_id, invite_id, secret, kind, peer)
                    .await
            }
            ControlMessage::DescribeShare { share_id } => {
                self.delegate.on_describe_share(remote_id, share_id).await
            }
            // From a newer version. Saying so lets the sender fall back or tell its user,
            // where an error would look to it like a broken connection.
            ControlMessage::Unknown => ControlMessage::unsupported(),
            // Replies, sent as if they were requests.
            other @ (ControlMessage::AuthorizeResponse { .. }
            | ControlMessage::ClipboardAck { .. }
            | ControlMessage::OfferResponse { .. }
            | ControlMessage::PairResponse { .. }
            | ControlMessage::ShareDescription { .. }
            | ControlMessage::Pong { .. }) => {
                debug!(kind = other.kind(), "a reply arrived as a request");
                ControlMessage::refused(refusal::PEER_REFUSED, "unexpected message")
            }
        }
    }
}

/// The answer to a ping from a peer this device does not answer pings for.
fn not_paired() -> ControlMessage {
    ControlMessage::refused(refusal::PEER_REFUSED, "not paired")
}

impl ProtocolHandler for LightningControlProtocol {
    // Always `Ok`: the router logs every `Err` at warn level, which would hand a peer an
    // unbounded way to fill the log. Refusals are closed with a code and logged here, rarely.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote_id = connection.remote_id().to_string();
        let trusted = self.delegate.is_trusted_device(&remote_id);
        let limits = &self.shared.limits;

        let Some(_slot) = self.shared.acquire(&remote_id, trusted) else {
            self.shared.log_refusal("too many connections", trusted);
            connection.close(CONTROL_CLOSE_BUSY.into(), b"busy");
            return Ok(());
        };
        debug!(remote = %remote_id, trusted, "accepted lightning control connection");

        let (mut send, msg) = match self.read_request(&connection, trusted).await {
            Ok(request) => request,
            Err(why) => {
                self.shared.log_refusal(why, trusted);
                connection.close(CONTROL_CLOSE_INVALID.into(), b"invalid request");
                return Ok(());
            }
        };

        let kind = msg.kind();
        let on_lan = if matches!(msg, ControlMessage::ClipboardPush { .. }) {
            settle_direct(&connection).await;
            (self.on_lan)(&connection)
        } else {
            false
        };
        let reply =
            tokio::time::timeout(limits.handle_timeout, self.dispatch(remote_id, msg, on_lan));
        let Ok(reply) = reply.await else {
            warn!(kind, "a control request was not answered in time");
            connection.close(CONTROL_CLOSE_BUSY.into(), b"busy");
            return Ok(());
        };

        let deliver = async {
            let bytes = serde_json::to_vec(&reply).ok()?;
            send.write_all(&bytes).await.ok()?;
            send.finish().ok()
        };
        if !matches!(
            tokio::time::timeout(limits.write_timeout, deliver).await,
            Ok(Some(()))
        ) {
            debug!(kind, "a control reply could not be delivered");
            connection.close(CONTROL_CLOSE_INVALID.into(), b"reply not taken");
            return Ok(());
        }
        // The peer closes once it has read the reply. One that does not is not waited for.
        let _ = tokio::time::timeout(limits.linger, connection.closed()).await;
        connection.close(CLOSE_DONE.into(), b"done");
        Ok(())
    }
}

/// Why a control request got no usable answer.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ControlError {
    /// No connection: the peer is offline, asleep, unknown to the address lookup, or the
    /// connection was lost before it answered.
    #[error("could not reach the peer: {0}")]
    Unreachable(String),
    /// Connected, and then no answer within the allowed time.
    #[error("the peer did not answer in time")]
    Timeout,
    /// The peer is there and turned the connection away without an answer.
    #[error("the peer refused the request: {0}")]
    Refused(&'static str),
    /// The peer answered with something that is not a control reply.
    #[error("the peer sent an unreadable reply: {0}")]
    InvalidReply(&'static str),
    /// The peer is there and does not answer pings from this device: it does not have it as
    /// a trusted device or contact (any more).
    #[error("the peer does not have this device as a device or contact")]
    NotPaired,
    /// The peer is reachable, but not over a direct path on the local network, and what was
    /// to be sent must not leave it. Nothing was sent.
    #[error("the peer is not on the local network")]
    NotOnLan,
}

/// How long an outbound control request waits.
#[derive(Debug, Clone, Copy)]
pub struct ControlTimeouts {
    /// For the connection to come up. Without it an offline peer costs iroh's full 30 s.
    pub connect: Duration,
    /// For the reply, from the moment the connection is up. Longer than the time the other
    /// side gives itself to answer, so that a slow answer still arrives as an answer.
    pub response: Duration,
}

impl Default for ControlTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            response: Duration::from_secs(35),
        }
    }
}

async fn connect(
    endpoint: &Endpoint,
    target: EndpointAddr,
    patience: Duration,
) -> Result<Connection, ControlError> {
    match tokio::time::timeout(patience, endpoint.connect(target, CONTROL_ALPN)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(err)) => Err(ControlError::Unreachable(err.to_string())),
        Err(_) => Err(ControlError::Unreachable("no answer".into())),
    }
}

/// What a failed exchange means, judged by how the connection ended.
fn exchange_failure(conn: &Connection) -> ControlError {
    match conn.close_reason() {
        Some(ConnectionError::ApplicationClosed(close)) => {
            ControlError::Refused(match u32::try_from(close.error_code.into_inner()) {
                Ok(CONTROL_CLOSE_BUSY) => "busy",
                Ok(CONTROL_CLOSE_INVALID) => "invalid request",
                _ => "connection closed",
            })
        }
        Some(ConnectionError::TimedOut) => ControlError::Unreachable("connection lost".into()),
        Some(other) => ControlError::Unreachable(other.to_string()),
        // The connection is up and the stream is not: the peer reset it.
        None => ControlError::Refused("stream closed"),
    }
}

async fn exchange(conn: &Connection, msg: &ControlMessage) -> Result<ControlMessage, ControlError> {
    let payload =
        serde_json::to_vec(msg).map_err(|_| ControlError::InvalidReply("unencodable request"))?;
    let io = async {
        let (mut send, mut recv) = conn.open_bi().await.ok()?;
        send.write_all(&payload).await.ok()?;
        send.finish().ok()?;
        Some(recv.read_to_end(MAX_REPLY_BYTES).await)
    };
    let raw = match io.await {
        Some(Ok(raw)) => raw,
        Some(Err(iroh::endpoint::ReadToEndError::TooLong)) => {
            return Err(ControlError::InvalidReply("too long"))
        }
        Some(Err(_)) | None => return Err(exchange_failure(conn)),
    };
    serde_json::from_slice(&raw).map_err(|_| ControlError::InvalidReply("not a control message"))
}

/// One request and its reply on a fresh connection, both within `timeouts`.
async fn round_trip(
    endpoint: &Endpoint,
    target: EndpointAddr,
    msg: &ControlMessage,
    timeouts: ControlTimeouts,
) -> Result<(ControlMessage, Connection), ControlError> {
    let conn = connect(endpoint, target, timeouts.connect).await?;
    let reply = exchange_within(&conn, msg, timeouts.response).await?;
    Ok((reply, conn))
}

/// One request and its reply on `conn`, within `patience`. The connection is closed when
/// that fails.
async fn exchange_within(
    conn: &Connection,
    msg: &ControlMessage,
    patience: Duration,
) -> Result<ControlMessage, ControlError> {
    match tokio::time::timeout(patience, exchange(conn, msg)).await {
        Ok(Ok(reply)) => Ok(reply),
        Ok(Err(err)) => {
            conn.close(CLOSE_DONE.into(), b"failed");
            Err(err)
        }
        Err(_) => {
            // Keep-alives would hold a silent peer's connection open for good.
            conn.close(CLOSE_DONE.into(), b"timeout");
            Err(ControlError::Timeout)
        }
    }
}

/// Send a single request-response control message to a remote Lightning peer.
pub async fn send_control_request(
    endpoint: &Endpoint,
    target: EndpointAddr,
    msg: &ControlMessage,
) -> Result<ControlMessage, ControlError> {
    send_control_request_within(endpoint, target, msg, ControlTimeouts::default()).await
}

/// [`send_control_request`] with other time limits than the default.
pub async fn send_control_request_within(
    endpoint: &Endpoint,
    target: EndpointAddr,
    msg: &ControlMessage,
    timeouts: ControlTimeouts,
) -> Result<ControlMessage, ControlError> {
    let (reply, conn) = round_trip(endpoint, target, msg, timeouts).await?;
    conn.close(CLOSE_DONE.into(), b"done");
    Ok(reply)
}

/// What a peer's answer to a ping says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingReply {
    /// The path the connection settled on: LAN, direct over the internet, or relay.
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
    /// The peer has this node as one of its user's own devices, not only as a contact.
    /// `false` from a peer on 0.1.0, which does not say.
    pub as_device: bool,
    /// The peer takes ephemeral clipboard pushes (`ClipboardPush { ephemeral: true }`).
    /// `false` from a peer on 0.1.0, which would record them.
    pub ephemeral_clipboard: bool,
    /// The connection ran over a direct path to a local-network address
    /// ([`connection_on_lan`]): what clipboard sync needs.
    pub on_lan: bool,
}

/// How long a ping that went over the relay keeps its connection open for a direct path to
/// come up. A fresh connection starts on the relay and holepunches a moment later; reported
/// right away, every device on the internet would look relayed (BI-15). Less than the time
/// the answering side lingers for the asker to close.
pub const PING_SETTLE: Duration = Duration::from_millis(1500);

/// Round-trip a `Ping` to a peer and report which path the connection took (LAN / direct /
/// relay), after giving a relayed connection [`PING_SETTLE`] to go direct.
pub async fn ping_peer(
    endpoint: &Endpoint,
    target: EndpointAddr,
) -> Result<PingReply, ControlError> {
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default();
    let ping = ControlMessage::Ping { ts_ms };
    let (reply, conn) = round_trip(endpoint, target, &ping, ControlTimeouts::default()).await?;
    let (as_device, ephemeral_clipboard) = match reply {
        ControlMessage::Pong {
            ts_ms: echoed,
            as_device,
            ephemeral_clipboard,
        } if echoed == ts_ms => (as_device, ephemeral_clipboard),
        ControlMessage::AuthorizeResponse { allowed: false, .. } => {
            conn.close(CLOSE_DONE.into(), b"done");
            return Err(ControlError::NotPaired);
        }
        _ => {
            conn.close(CLOSE_DONE.into(), b"done");
            return Err(ControlError::InvalidReply("not a pong"));
        }
    };
    settle_direct(&conn).await;
    let (channel, rtt_ms) = classify_connection(&conn);
    let on_lan = connection_on_lan(&conn);
    conn.close(CLOSE_DONE.into(), b"done");
    Ok(PingReply {
        channel,
        rtt_ms,
        as_device,
        ephemeral_clipboard,
        on_lan,
    })
}

/// Give a connection that is not (yet) on a direct path [`PING_SETTLE`] to get one. A fresh
/// connection starts on the relay and holepunches a moment later. Returns at once when a
/// direct path is selected already; still on the relay afterwards if holepunching did not
/// get through.
async fn settle_direct(conn: &Connection) {
    if conn
        .paths()
        .iter()
        .any(|p| p.is_selected() && !p.is_relay())
    {
        return;
    }
    let mut paths = conn.paths_stream();
    let direct = paths.wait_any(|path| path.is_selected() && !path.is_relay());
    let _ = tokio::time::timeout(PING_SETTLE, direct).await;
}

/// [`send_control_request_within`], but only over the local network: the connection gets
/// [`PING_SETTLE`] to go direct, and unless it then runs over a direct path to a
/// local-network address (`on_lan`, normally [`connection_on_lan`]), it is closed before a
/// byte of `msg` is sent and the answer is [`ControlError::NotOnLan`]. For what must never
/// leave the local network: the clipboard.
pub async fn send_control_request_on_lan(
    endpoint: &Endpoint,
    target: EndpointAddr,
    msg: &ControlMessage,
    timeouts: ControlTimeouts,
    on_lan: fn(&Connection) -> bool,
) -> Result<ControlMessage, ControlError> {
    let conn = connect(endpoint, target, timeouts.connect).await?;
    settle_direct(&conn).await;
    if !on_lan(&conn) {
        conn.close(CLOSE_DONE.into(), b"not on the local network");
        return Err(ControlError::NotOnLan);
    }
    let reply = exchange_within(&conn, msg, timeouts.response).await;
    conn.close(CLOSE_DONE.into(), b"done");
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::{address_lookup::MemoryLookup, protocol::Router, SecretKey};
    use lightning_proto::{ClipboardItem, ClipboardKind};
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Answers like an application would, as slowly as a test asks.
    #[derive(Debug, Default)]
    struct TestDelegate {
        trusted: Mutex<HashSet<String>>,
        blocked: Mutex<HashSet<String>>,
        answer_after: Option<Duration>,
        authorize_calls: AtomicUsize,
        clipboard_bytes: AtomicUsize,
        /// What the last clipboard push was told about its path.
        clipboard_on_lan: Mutex<Option<bool>>,
    }

    impl ControlDelegate for TestDelegate {
        fn is_trusted_device(&self, remote_node_id: &str) -> bool {
            self.trusted.lock().unwrap().contains(remote_node_id)
        }

        fn is_blocked(&self, remote_node_id: &str) -> bool {
            self.blocked.lock().unwrap().contains(remote_node_id)
        }

        fn on_authorize_share<'a>(
            &'a self,
            _remote_node_id: String,
            _share_id: Uuid,
            _password: Option<String>,
            _requester: Option<PeerInfo>,
        ) -> BoxFuture<'a, ControlMessage> {
            Box::pin(async move {
                self.authorize_calls.fetch_add(1, Ordering::SeqCst);
                if let Some(delay) = self.answer_after {
                    tokio::time::sleep(delay).await;
                }
                ControlMessage::authorized(None, 1, 1)
            })
        }

        fn on_clipboard_push<'a>(
            &'a self,
            _remote_node_id: String,
            item: ClipboardItem,
            _ephemeral: bool,
            on_lan: bool,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async move {
                let size = item.text.map_or(0, |text| text.len());
                self.clipboard_bytes.store(size, Ordering::SeqCst);
                *self.clipboard_on_lan.lock().unwrap() = Some(on_lan);
                on_lan
            })
        }
    }

    /// On loopback only, so that the path two of them take is the same on every machine.
    async fn endpoint(lookup: &MemoryLookup) -> Endpoint {
        let endpoint = crate::node::bind_loopback(SecretKey::generate(), lookup.clone())
            .await
            .unwrap();
        lookup.add_endpoint_info(endpoint.addr());
        endpoint
    }

    async fn serve(
        lookup: &MemoryLookup,
        delegate: Arc<TestDelegate>,
        limits: ControlLimits,
    ) -> Router {
        let protocol = LightningControlProtocol::with_limits(delegate, limits);
        Router::builder(endpoint(lookup).await)
            .accept(CONTROL_ALPN, protocol)
            .spawn()
    }

    fn authorize() -> ControlMessage {
        ControlMessage::AuthorizeShare {
            share_id: Uuid::new_v4(),
            password: None,
            requester: None,
        }
    }

    fn clipboard_push(text_bytes: usize) -> ControlMessage {
        ControlMessage::ClipboardPush {
            ephemeral: false,
            item: ClipboardItem {
                id: Uuid::new_v4(),
                kind: ClipboardKind::Text,
                content_hash: "h".into(),
                text: Some("x".repeat(text_bytes)),
                image_b64: None,
                file_name: None,
                size_bytes: text_bytes as u64,
                source_device_id: "d".into(),
                source_device_name: "n".into(),
                pinned: false,
                created_at: chrono::Utc::now(),
            },
        }
    }

    /// The application code a peer's close carried, if the peer closed.
    fn close_code(reason: ConnectionError) -> Option<u32> {
        match reason {
            ConnectionError::ApplicationClosed(close) => {
                u32::try_from(close.error_code.into_inner()).ok()
            }
            _ => None,
        }
    }

    #[tokio::test]
    async fn the_size_a_peer_may_send_depends_on_who_it_is_and_is_enforced_while_reading() {
        let lookup = MemoryLookup::new();
        let delegate = Arc::new(TestDelegate::default());
        let server = serve(&lookup, delegate.clone(), ControlLimits::default()).await;
        let target = server.endpoint().addr();
        let client = endpoint(&lookup).await;
        let oversize = clipboard_push(100 * 1024);

        // A stranger: 100 KiB is over its 64 KiB, and the connection is cut, not answered.
        let err = send_control_request(&client, target.clone(), &oversize)
            .await
            .unwrap_err();
        assert_eq!(err, ControlError::Refused("invalid request"));
        assert_eq!(delegate.clipboard_bytes.load(Ordering::SeqCst), 0);

        // A small request from the same stranger is served.
        let reply = send_control_request(&client, target.clone(), &authorize())
            .await
            .unwrap();
        assert!(matches!(
            reply,
            ControlMessage::AuthorizeResponse { allowed: true, .. }
        ));

        // The same 100 KiB from a trusted device goes through.
        delegate
            .trusted
            .lock()
            .unwrap()
            .insert(client.id().to_string());
        let reply = send_control_request(&client, target, &oversize)
            .await
            .unwrap();
        assert!(matches!(reply, ControlMessage::ClipboardAck { .. }));
        assert_eq!(delegate.clipboard_bytes.load(Ordering::SeqCst), 100 * 1024);

        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_request_that_never_completes_is_cut_off() {
        let lookup = MemoryLookup::new();
        let delegate = Arc::new(TestDelegate::default());
        // Short, and only in this test: every request here is one that never arrives. A
        // loaded machine can take this long to deliver an honest one.
        let limits = ControlLimits {
            stranger_read_timeout: Duration::from_millis(400),
            ..ControlLimits::default()
        };
        let server = serve(&lookup, delegate.clone(), limits).await;
        let client = endpoint(&lookup).await;

        // Half a message, and the stream left open: the old handler waited for ever.
        let stalled = client
            .connect(server.endpoint().addr(), CONTROL_ALPN)
            .await
            .unwrap();
        let (mut send, _recv) = stalled.open_bi().await.unwrap();
        send.write_all(br#"{"type":"authorize_share","#)
            .await
            .unwrap();
        // A connection that never even opens a stream.
        let silent = client
            .connect(server.endpoint().addr(), CONTROL_ALPN)
            .await
            .unwrap();

        for conn in [stalled, silent] {
            let closed = tokio::time::timeout(Duration::from_secs(5), conn.closed())
                .await
                .expect("the server gives up on a request that does not arrive");
            assert_eq!(close_code(closed), Some(CONTROL_CLOSE_INVALID));
        }
        assert_eq!(delegate.authorize_calls.load(Ordering::SeqCst), 0);

        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_peer_cannot_hold_more_than_its_share_of_connections() {
        let lookup = MemoryLookup::new();
        let delegate = Arc::new(TestDelegate::default());
        let limits = ControlLimits {
            per_stranger: 2,
            all_strangers: 3,
            ..ControlLimits::default()
        };
        let server = serve(&lookup, delegate.clone(), limits).await;
        let target = server.endpoint().addr();
        let greedy = endpoint(&lookup).await;
        let other = endpoint(&lookup).await;
        let friend = endpoint(&lookup).await;
        delegate
            .trusted
            .lock()
            .unwrap()
            .insert(friend.id().to_string());

        // Connections that are open and say nothing hold their slot until the read timeout.
        let hold = |client: &Endpoint| {
            let (client, target) = (client.clone(), target.clone());
            async move { client.connect(target, CONTROL_ALPN).await.unwrap() }
        };
        let rejected = |conn: Connection| async move {
            let closed = tokio::time::timeout(Duration::from_secs(5), conn.closed())
                .await
                .expect("a connection over the limit is closed at once");
            assert_eq!(close_code(closed), Some(CONTROL_CLOSE_BUSY));
        };

        let held = [hold(&greedy).await, hold(&greedy).await];
        // The peer's own limit.
        rejected(hold(&greedy).await).await;
        let err = send_control_request(&greedy, target.clone(), &authorize())
            .await
            .unwrap_err();
        assert_eq!(err, ControlError::Refused("busy"));

        // Another stranger takes the last slot strangers have; the next one is turned away.
        let last = hold(&other).await;
        rejected(hold(&other).await).await;

        // A trusted device is not counted against the strangers' budget.
        let reply = send_control_request(&friend, target.clone(), &authorize())
            .await
            .unwrap();
        assert!(matches!(
            reply,
            ControlMessage::AuthorizeResponse { allowed: true, .. }
        ));

        // A slot comes back when its connection ends.
        drop(last);
        for conn in held {
            conn.close(0u32.into(), b"bye");
        }
        let mut served = false;
        for _ in 0..50 {
            if send_control_request(&greedy, target.clone(), &authorize())
                .await
                .is_ok()
            {
                served = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(served, "slots are released when connections close");

        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn an_unknown_message_type_is_answered_not_dropped() {
        let lookup = MemoryLookup::new();
        let delegate = Arc::new(TestDelegate::default());
        let server = serve(&lookup, delegate, ControlLimits::default()).await;
        let client = endpoint(&lookup).await;

        let conn = client
            .connect(server.endpoint().addr(), CONTROL_ALPN)
            .await
            .unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        send.write_all(
            br#"{"type":"some_future_request","share_id":"00000000-0000-0000-0000-000000000000"}"#,
        )
        .await
        .unwrap();
        send.finish().unwrap();
        let raw = recv.read_to_end(MAX_REPLY_BYTES).await.unwrap();
        let reply: ControlMessage = serde_json::from_slice(&raw).unwrap();
        let ControlMessage::AuthorizeResponse { allowed, code, .. } = reply else {
            panic!("the generic refusal is an authorize response");
        };
        assert!(!allowed);
        assert_eq!(code.as_deref(), Some(refusal::UNSUPPORTED));

        // Bytes that are not a control message at all are cut off instead.
        let code = exchange_raw(&client, server.endpoint().addr(), b"GET / HTTP/1.1\r\n\r\n").await;
        assert_eq!(code, Some(CONTROL_CLOSE_INVALID));

        server.shutdown().await.unwrap();
    }

    /// Send raw bytes as a request and return the code the server closed with.
    async fn exchange_raw(client: &Endpoint, target: EndpointAddr, bytes: &[u8]) -> Option<u32> {
        let conn = client.connect(target, CONTROL_ALPN).await.unwrap();
        let (mut send, _recv) = conn.open_bi().await.unwrap();
        send.write_all(bytes).await.unwrap();
        send.finish().unwrap();
        let closed = tokio::time::timeout(Duration::from_secs(5), conn.closed())
            .await
            .expect("closed");
        close_code(closed)
    }

    #[tokio::test]
    async fn outbound_requests_tell_unreachable_from_slow_from_refused() {
        let lookup = MemoryLookup::new();
        let slow = Arc::new(TestDelegate {
            answer_after: Some(Duration::from_secs(30)),
            ..TestDelegate::default()
        });
        let server = serve(&lookup, slow, ControlLimits::default()).await;
        let client = endpoint(&lookup).await;
        let brief = ControlTimeouts {
            connect: Duration::from_secs(2),
            response: Duration::from_millis(300),
        };

        // Connected, and the answer does not come: a timeout, after the time allowed.
        let started = Instant::now();
        let err =
            send_control_request_within(&client, server.endpoint().addr(), &authorize(), brief)
                .await
                .unwrap_err();
        assert_eq!(err, ControlError::Timeout);
        assert!(started.elapsed() < Duration::from_secs(5));

        // Nobody there: unreachable, and not after iroh's own half minute.
        let nobody = EndpointAddr::from(SecretKey::generate().public());
        let started = Instant::now();
        let err = send_control_request_within(&client, nobody.clone(), &authorize(), brief)
            .await
            .unwrap_err();
        assert!(matches!(err, ControlError::Unreachable(_)), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let err = ping_peer(&client, nobody).await.unwrap_err();
        assert!(matches!(err, ControlError::Unreachable(_)), "{err}");

        // A peer that is there and answers pings, but not ours: it does not know us.
        let err = ping_peer(&client, server.endpoint().addr())
            .await
            .unwrap_err();
        assert_eq!(err, ControlError::NotPaired);

        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn pings_are_answered_for_trusted_devices_and_blocked_peers_get_nothing() {
        let lookup = MemoryLookup::new();
        let delegate = Arc::new(TestDelegate::default());
        let server = serve(&lookup, delegate.clone(), ControlLimits::default()).await;
        let target = server.endpoint().addr();
        let client = endpoint(&lookup).await;
        let me = client.id().to_string();

        // A stranger learns nothing from a ping, and a pair request goes nowhere by default.
        assert_eq!(
            ping_peer(&client, target.clone()).await.unwrap_err(),
            ControlError::NotPaired
        );
        let pair = ControlMessage::PairRequest {
            invite_id: Uuid::new_v4(),
            secret: "c2VjcmV0".into(),
            kind: PairKind::Device,
            peer: None,
        };
        let reply = send_control_request(&client, target.clone(), &pair)
            .await
            .unwrap();
        assert!(matches!(
            reply,
            ControlMessage::PairResponse { ok: false, .. }
        ));

        delegate.trusted.lock().unwrap().insert(me.clone());
        let reply = ping_peer(&client, target.clone()).await.unwrap();
        assert_eq!(reply.channel, ChannelKind::LanDirect);
        assert!(reply.on_lan, "loopback is the local network");
        assert!(reply.as_device, "a device is told it is one");
        assert!(
            reply.ephemeral_clipboard,
            "and that it may be sent ephemeral copies"
        );

        // Blocked: every request, even one the delegate would allow, gets the refusal, and
        // the delegate is never asked.
        delegate.blocked.lock().unwrap().insert(me);
        assert_eq!(
            ping_peer(&client, target.clone()).await.unwrap_err(),
            ControlError::NotPaired
        );
        let reply = send_control_request(&client, target, &authorize())
            .await
            .unwrap();
        assert!(matches!(
            reply,
            ControlMessage::AuthorizeResponse { allowed: false, .. }
        ));
        assert_eq!(delegate.authorize_calls.load(Ordering::SeqCst), 0);

        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn the_clipboard_goes_only_over_the_local_network() {
        let lookup = MemoryLookup::new();
        let delegate = Arc::new(TestDelegate::default());
        let last_path = || delegate.clipboard_on_lan.lock().unwrap().take();
        // In-process endpoints talk over loopback, which is the local network.
        let server = serve(&lookup, delegate.clone(), ControlLimits::default()).await;
        let target = server.endpoint().addr();
        let client = endpoint(&lookup).await;
        let msg = clipboard_push(5);
        let timeouts = ControlTimeouts::default();

        let reply =
            send_control_request_on_lan(&client, target.clone(), &msg, timeouts, connection_on_lan)
                .await
                .unwrap();
        assert!(matches!(reply, ControlMessage::ClipboardAck { .. }));
        assert_eq!(last_path(), Some(true));

        // The sender: over a path that is not on the LAN, the text is never sent.
        let err = send_control_request_on_lan(&client, target, &msg, timeouts, |_| false)
            .await
            .unwrap_err();
        assert_eq!(err, ControlError::NotOnLan);
        assert_eq!(last_path(), None, "nothing reached the peer");

        // The receiver: a push that came over a path that is not on the LAN is refused,
        // also from a sender that did not look.
        let off_lan = LightningControlProtocol::new(delegate.clone()).with_lan_check(|_| false);
        let remote = Router::builder(endpoint(&lookup).await)
            .accept(CONTROL_ALPN, off_lan)
            .spawn();
        let reply = send_control_request(&client, remote.endpoint().addr(), &msg)
            .await
            .unwrap();
        assert!(!matches!(reply, ControlMessage::ClipboardAck { .. }));
        assert_eq!(last_path(), Some(false), "the delegate was told");

        remote.shutdown().await.unwrap();
        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_blocked_peer_gets_the_answers_a_stranger_gets() {
        let lookup = MemoryLookup::new();
        let delegate = Arc::new(TestDelegate::default());
        let server = serve(&lookup, delegate.clone(), ControlLimits::default()).await;
        let target = server.endpoint().addr();
        let client = endpoint(&lookup).await;
        let offer = ControlMessage::OfferShare {
            ticket_uri: "lightning://v2/x".into(),
            offer_id: Some(Uuid::new_v4()),
            sender: None,
            summary: None,
        };
        let requests = [
            offer,
            ControlMessage::OfferCancel {
                offer_id: Uuid::new_v4(),
            },
            ControlMessage::OfferResult {
                offer_id: Uuid::new_v4(),
                ok: true,
            },
            ControlMessage::Ping { ts_ms: 1 },
        ];
        let mut as_stranger = Vec::new();
        for request in &requests {
            let reply = send_control_request(&client, target.clone(), request)
                .await
                .unwrap();
            as_stranger.push(serde_json::to_value(reply).unwrap());
        }
        assert_eq!(as_stranger[0]["code"], refusal::NOT_ALLOWED);
        assert_eq!(
            as_stranger[1],
            serde_json::to_value(ControlMessage::offer_noted()).unwrap()
        );
        assert_eq!(as_stranger[1], as_stranger[2]);

        delegate
            .blocked
            .lock()
            .unwrap()
            .insert(client.id().to_string());
        for (request, stranger) in requests.iter().zip(&as_stranger) {
            let reply = send_control_request(&client, target.clone(), request)
                .await
                .unwrap();
            assert_eq!(
                &serde_json::to_value(reply).unwrap(),
                stranger,
                "{}",
                request.kind()
            );
        }

        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn the_application_gets_a_bounded_time_to_answer() {
        let lookup = MemoryLookup::new();
        let slow = Arc::new(TestDelegate {
            answer_after: Some(Duration::from_secs(30)),
            ..TestDelegate::default()
        });
        let limits = ControlLimits {
            handle_timeout: Duration::from_millis(400),
            ..ControlLimits::default()
        };
        let server = serve(&lookup, slow, limits).await;
        let client = endpoint(&lookup).await;

        let started = Instant::now();
        let err = send_control_request(&client, server.endpoint().addr(), &authorize())
            .await
            .unwrap_err();
        assert_eq!(err, ControlError::Refused("busy"));
        assert!(started.elapsed() < Duration::from_secs(5));

        server.shutdown().await.unwrap();
    }

    #[test]
    fn the_log_limiter_passes_one_line_per_interval_and_counts_the_rest() {
        let limiter = LogLimiter::new(Duration::from_secs(10));
        let start = Instant::now();
        assert_eq!(limiter.admit_at(start), Some(0));
        for i in 1..=500 {
            assert_eq!(limiter.admit_at(start + Duration::from_millis(i)), None);
        }
        assert_eq!(limiter.admit_at(start + Duration::from_secs(10)), Some(500));
        assert_eq!(limiter.admit_at(start + Duration::from_secs(11)), None);
        assert_eq!(limiter.admit_at(start + Duration::from_secs(21)), Some(1));
    }
}
