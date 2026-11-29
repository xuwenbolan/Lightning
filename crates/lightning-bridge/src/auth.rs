//! Who is asking. Every API route except `/api/v1/health` sits behind [`require_auth`],
//! which decides from the request head alone: no body byte is read for a caller that has
//! not proved it is a paired phone.
//!
//! Three kinds of credential:
//! - `Authorization: Bearer <token>`, the token from pairing. Anyone who sees it can use
//!   it, so it is accepted only over TLS (or over plain HTTP when the user opted into that).
//! - A signed request (see [`crate::signed`]), which reveals nothing reusable and therefore
//!   works over plain HTTP too. Its responses are sealed on the way out.
//! - `?t=<link>` on a download, for the browser's own downloader, which cannot send headers.
//!   A link is a bearer credential for one file, so the same transport rule applies.

use crate::delegate::TransferSession;
use crate::http::ApiError;
use crate::outbox::DownloadLink;
use crate::server::AppState;
use crate::signed::{
    self, ChannelKeys, RequestToSign, SignedSession, BODY_HASH_HEADER, DEVICE_HEADER, EPOCH_HEADER,
    INNER_TYPE_HEADER, MAX_CLOCK_SKEW_SECS, NONCE_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER,
};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use futures::Stream;
use lightning_proto::TrustedDevice;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tracing::debug;
use uuid::Uuid;

/// A nonce is remembered for as long as its request could still pass the timestamp check:
/// one stamped at the far end of the allowed skew stays valid for twice the skew. The margin
/// covers the clock being stepped in between.
const NONCE_TTL: Duration = Duration::from_secs(2 * MAX_CLOCK_SKEW_SECS + 10);
/// More than any set of honest phones produces in [`NONCE_TTL`]. Past this, signed requests
/// are refused rather than remembered.
const MAX_NONCES: usize = 50_000;
const MAX_NONCE_LEN: usize = 128;

/// The paired device behind a request, put into the request's extensions by [`require_auth`].
#[derive(Clone)]
pub(crate) struct Authed {
    pub(crate) device: TrustedDevice,
    pub(crate) channel: Channel,
}

#[derive(Clone)]
pub(crate) enum Channel {
    Bearer,
    Link(Arc<DownloadLink>),
    Signed(Arc<SignedSession>),
}

impl Authed {
    pub(crate) fn signed(&self) -> Option<&SignedSession> {
        match &self.channel {
            Channel::Signed(session) => Some(session),
            _ => None,
        }
    }
}

pub(crate) async fn require_auth(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    // The head alone decides. (Split off also because a body is not `Sync`, so a borrowed
    // request could not be held across an await.)
    let (head, body) = request.into_parts();
    let authed = match authenticate(&state, &head).await {
        Ok(authed) => authed,
        Err(refusal) => return refusal.into_response(&state),
    };
    let mut request = Request::from_parts(head, body);
    let signed = match &authed.channel {
        Channel::Signed(session) => Some(session.clone()),
        _ => None,
    };
    let head_only = request.method() == Method::HEAD;
    request.extensions_mut().insert(authed);

    let mut response = next.run(request).await;
    let delivery = response.extensions_mut().remove::<Delivery>();
    if let Some(session) = signed {
        response = signed::seal_response(&session, response, head_only);
    }
    match delivery {
        // Outermost, after sealing: the transfer is done when the last byte of what actually
        // goes over the wire has been handed on.
        Some(delivery) if !head_only => {
            let (parts, body) = response.into_parts();
            let declared_length = parts
                .headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            let tracked = TrackedBody::new(body.into_data_stream(), delivery, declared_length);
            Response::from_parts(parts, Body::from_stream(tracked))
        }
        _ => response,
    }
}

/// Why a request was refused before it reached a handler.
struct Refusal {
    error: ApiError,
    /// The signature did not verify: tell the client the epoch, in case it signed an old one.
    hint_epoch: bool,
}

impl From<ApiError> for Refusal {
    fn from(error: ApiError) -> Self {
        Self {
            error,
            hint_epoch: false,
        }
    }
}

impl Refusal {
    fn into_response(self, state: &AppState) -> Response {
        let mut response = self.error.into_response();
        if self.hint_epoch {
            if let Ok(epoch) = HeaderValue::from_str(&state.epoch) {
                response
                    .headers_mut()
                    .insert(HeaderName::from_static(EPOCH_HEADER), epoch);
            }
        }
        response
    }
}

async fn authenticate(state: &AppState, request: &Parts) -> Result<Authed, Refusal> {
    let headers = &request.headers;
    if headers.contains_key(SIGNATURE_HEADER) {
        return authenticate_signed(state, request).await;
    }
    if let Some(token) = link_token(request) {
        if !state.bearer_allowed() {
            return Err(ApiError::TLS_REQUIRED.into());
        }
        return authenticate_link(state, &token).await.map_err(Into::into);
    }
    let token = bearer_token(headers).ok_or(ApiError::UNAUTHORIZED)?;
    if !state.bearer_allowed() {
        // Logged at debug: this line is reachable by anyone on the network, as often as
        // they like.
        debug!("refused a bearer token sent over plain HTTP");
        return Err(ApiError::TLS_REQUIRED.into());
    }
    let device = state
        .delegate
        .verify_token(token)
        .await
        .ok_or(ApiError::UNAUTHORIZED)?;
    Ok(Authed {
        device,
        channel: Channel::Bearer,
    })
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// The `t` parameter of a download URL. Only downloads take links.
fn link_token(request: &Parts) -> Option<String> {
    if !request.uri.path().ends_with("/download") {
        return None;
    }
    request
        .uri
        .query()?
        .split('&')
        .find_map(|pair| pair.strip_prefix("t="))
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
}

async fn authenticate_link(state: &AppState, token: &str) -> Result<Authed, ApiError> {
    let link = state
        .download_links
        .get(token)
        .ok_or(ApiError::UNAUTHORIZED)?;
    // Looked up again on every use: unpairing the phone ends its links at once.
    let device = state
        .delegate
        .find_device_by_id(link.device_id)
        .await
        .ok_or(ApiError::UNAUTHORIZED)?;
    let device = state
        .delegate
        .device_seen(&device)
        .await
        .ok_or(ApiError::UNAUTHORIZED)?;
    Ok(Authed {
        device,
        channel: Channel::Link(link),
    })
}

async fn authenticate_signed(state: &AppState, request: &Parts) -> Result<Authed, Refusal> {
    let headers = &request.headers;
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
    };
    let device_id = text(DEVICE_HEADER)
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or(ApiError::UNAUTHORIZED)?;
    let timestamp: i64 = text(TIMESTAMP_HEADER)
        .and_then(|v| v.parse().ok())
        .ok_or(ApiError::UNAUTHORIZED)?;
    let nonce = text(NONCE_HEADER)
        .filter(|n| !n.is_empty() && n.len() <= MAX_NONCE_LEN)
        .ok_or(ApiError::UNAUTHORIZED)?;
    let signature = text(SIGNATURE_HEADER).ok_or(ApiError::UNAUTHORIZED)?;

    // `abs_diff`: the timestamp is attacker-chosen and `now - i64::MIN` overflows.
    if Utc::now().timestamp().abs_diff(timestamp) > MAX_CLOCK_SKEW_SECS {
        debug!("refused a signed request outside the clock skew window");
        return Err(ApiError::UNAUTHORIZED.into());
    }

    let device = state
        .delegate
        .find_device_by_id(device_id)
        .await
        .ok_or(ApiError::UNAUTHORIZED)?;
    let device_key: [u8; 32] = device
        .bridge_key_hex
        .as_deref()
        .and_then(|hex_key| hex::decode(hex_key).ok())
        .and_then(|key| key.try_into().ok())
        .ok_or(ApiError::UNAUTHORIZED)?;
    let keys = ChannelKeys::derive(&device_key);

    let content_type = text(header::CONTENT_TYPE.as_str()).unwrap_or_default();
    let inner_type = text(INNER_TYPE_HEADER).unwrap_or_default();
    let empty_body_hash = signed::body_hash(b"");
    let declared_body_hash = text(BODY_HASH_HEADER).unwrap_or(&empty_body_hash);
    let to_sign = RequestToSign {
        epoch: &state.epoch,
        method: request.method.as_str(),
        path: request.uri.path(),
        query: request.uri.query().unwrap_or_default(),
        timestamp,
        nonce,
        content_type,
        inner_type,
        body_hash: declared_body_hash,
    };
    if !to_sign.verify(&keys, signature) {
        return Err(Refusal {
            error: ApiError::UNAUTHORIZED,
            hint_epoch: true,
        });
    }
    // Only now: a nonce is remembered for requests that carried a valid signature, so
    // nobody without a device key can fill the cache.
    match state.nonces.remember(device_id, nonce) {
        NonceCheck::Fresh => {}
        NonceCheck::Replayed => {
            debug!("refused a replayed signed request");
            return Err(ApiError::UNAUTHORIZED.into());
        }
        NonceCheck::Full => return Err(ApiError::BUSY.into()),
    }
    let device = state
        .delegate
        .device_seen(&device)
        .await
        .ok_or(ApiError::UNAUTHORIZED)?;

    let session = SignedSession {
        keys,
        request_signature: signature.to_owned(),
        declared_body_hash: declared_body_hash.to_owned(),
        inner_type: (!inner_type.is_empty()).then(|| inner_type.to_owned()),
        body_is_sealed: content_type.starts_with(signed::E2EE_CONTENT_TYPE),
    };
    Ok(Authed {
        device,
        channel: Channel::Signed(Arc::new(session)),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NonceCheck {
    Fresh,
    Replayed,
    Full,
}

/// The nonces of signed requests accepted recently.
#[derive(Default)]
pub(crate) struct NonceCache {
    seen: Mutex<HashMap<(Uuid, String), Instant>>,
}

impl NonceCache {
    pub(crate) fn remember(&self, device_id: Uuid, nonce: &str) -> NonceCheck {
        self.remember_at(device_id, nonce, Instant::now())
    }

    fn remember_at(&self, device_id: Uuid, nonce: &str, now: Instant) -> NonceCheck {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (device_id, nonce.to_owned());
        if seen.get(&key).is_some_and(|expires| *expires > now) {
            return NonceCheck::Replayed;
        }
        if seen.len() >= MAX_NONCES {
            seen.retain(|_, expires| *expires > now);
            if seen.len() >= MAX_NONCES {
                return NonceCheck::Full;
            }
        }
        seen.insert(key, now + NONCE_TTL);
        // Amortised: a full sweep only when the map has doubled since the last one.
        if seen.len().is_power_of_two() && seen.len() >= 1024 {
            seen.retain(|_, expires| *expires > now);
        }
        NonceCheck::Fresh
    }
}

/// What a handler attaches to a streamed response (as a response extension) to learn how
/// the stream ended. [`require_auth`] wraps the final body with it.
#[derive(Clone)]
pub(crate) struct Delivery(Arc<Mutex<Option<Box<dyn DeliveryWatcher>>>>);

pub(crate) trait DeliveryWatcher: Send {
    /// A chunk was handed to the connection.
    fn sent(&mut self, _bytes: usize) {}
    /// The whole body was handed to the connection. Not called if the stream is dropped
    /// before its end: the watcher is simply dropped.
    fn finished(self: Box<Self>);
}

impl Delivery {
    pub(crate) fn new(watcher: impl DeliveryWatcher + 'static) -> Self {
        Self(Arc::new(Mutex::new(Some(Box::new(watcher)))))
    }

    fn with<R>(&self, f: impl FnOnce(&mut Option<Box<dyn DeliveryWatcher>>) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

struct TrackedBody {
    inner: axum::body::BodyDataStream,
    delivery: Option<Delivery>,
    /// Bytes still to go when the response declared its length. hyper stops polling a body
    /// once it has written `Content-Length` bytes and drops it without asking for its end,
    /// so the end has to be recognised by the count.
    remaining: Option<u64>,
}

impl TrackedBody {
    fn new(
        inner: axum::body::BodyDataStream,
        delivery: Delivery,
        declared_length: Option<u64>,
    ) -> Self {
        let mut body = Self {
            inner,
            delivery: Some(delivery),
            remaining: declared_length,
        };
        // An empty file: hyper never polls the body at all, and the head is the whole of it.
        if body.remaining == Some(0) {
            body.finish();
        }
        body
    }

    fn finish(&mut self) {
        if let Some(delivery) = self.delivery.take() {
            if let Some(watcher) = delivery.with(Option::take) {
                watcher.finished();
            }
        }
    }
}

impl Stream for TrackedBody {
    type Item = Result<axum::body::Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let polled = Pin::new(&mut self.inner).poll_next(cx);
        match &polled {
            Poll::Ready(Some(Ok(chunk))) => {
                let len = chunk.len();
                if let Some(delivery) = &self.delivery {
                    delivery.with(|watcher| {
                        if let Some(watcher) = watcher {
                            watcher.sent(len);
                        }
                    });
                }
                if let Some(remaining) = self.remaining.as_mut() {
                    *remaining = remaining.saturating_sub(len as u64);
                    if *remaining == 0 {
                        self.finish();
                    }
                }
            }
            Poll::Ready(None) => self.finish(),
            // An error ends the stream without `finished`.
            Poll::Ready(Some(Err(_))) => self.delivery = None,
            Poll::Pending => {}
        }
        polled
    }
}

/// A [`DeliveryWatcher`] for one request that carries a file to its last byte: the transfer
/// is complete when the body is, and interrupted if the body is dropped first.
pub(crate) struct WholeTransfer {
    pub(crate) session: Box<dyn TransferSession>,
    pub(crate) total_bytes: u64,
}

impl DeliveryWatcher for WholeTransfer {
    fn finished(self: Box<Self>) {
        self.session.complete(self.total_bytes, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nonce_is_fresh_once_and_per_device() {
        let cache = NonceCache::default();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let t0 = Instant::now();
        assert_eq!(cache.remember_at(a, "n1", t0), NonceCheck::Fresh);
        assert_eq!(cache.remember_at(a, "n1", t0), NonceCheck::Replayed);
        assert_eq!(cache.remember_at(b, "n1", t0), NonceCheck::Fresh);
        assert_eq!(cache.remember_at(a, "n2", t0), NonceCheck::Fresh);
    }

    /// The old cache forgot a nonce after exactly twice the skew, the very moment a request
    /// stamped at the far edge of the window stopped being valid: a race an attacker could win.
    #[test]
    fn a_nonce_outlives_every_timestamp_it_could_be_replayed_with() {
        let window = Duration::from_secs(2 * MAX_CLOCK_SKEW_SECS);
        assert!(NONCE_TTL > window);

        let cache = NonceCache::default();
        let device = Uuid::new_v4();
        let t0 = Instant::now();
        assert_eq!(cache.remember_at(device, "n", t0), NonceCheck::Fresh);
        assert_eq!(
            cache.remember_at(device, "n", t0 + window),
            NonceCheck::Replayed
        );
        // Long after, the entry is gone and the name can be used again (its old request
        // no longer passes the timestamp check).
        assert_eq!(
            cache.remember_at(device, "n", t0 + NONCE_TTL + Duration::from_secs(1)),
            NonceCheck::Fresh
        );
    }

    #[test]
    fn the_cache_is_bounded_and_recovers_when_entries_expire() {
        let cache = NonceCache::default();
        let device = Uuid::new_v4();
        let t0 = Instant::now();
        for i in 0..MAX_NONCES {
            assert_eq!(
                cache.remember_at(device, &i.to_string(), t0),
                NonceCheck::Fresh
            );
        }
        assert_eq!(cache.remember_at(device, "one more", t0), NonceCheck::Full);
        assert!(cache.seen.lock().unwrap().len() <= MAX_NONCES);
        let later = t0 + NONCE_TTL + Duration::from_secs(1);
        assert_eq!(cache.remember_at(device, "later", later), NonceCheck::Fresh);
        assert_eq!(cache.seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn bearer_tokens_are_read_whatever_the_case_of_the_scheme() {
        let with = |value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::AUTHORIZATION, HeaderValue::from_static(value));
            headers
        };
        assert_eq!(bearer_token(&with("Bearer abc")), Some("abc"));
        assert_eq!(bearer_token(&with("bearer abc")), Some("abc"));
        assert_eq!(bearer_token(&with("BEARER  abc ")), Some("abc"));
        assert_eq!(bearer_token(&with("Bearer ")), None);
        assert_eq!(bearer_token(&with("Basic abc")), None);
        assert_eq!(bearer_token(&with("abc")), None);
        assert_eq!(bearer_token(&HeaderMap::new()), None);
    }
}
