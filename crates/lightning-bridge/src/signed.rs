//! The signed channel: how a client talks to the bridge when it cannot rely on TLS (the
//! bridge runs in plain-HTTP mode, or the client does not trust the self-signed certificate).
//!
//! Everything is keyed by the 32-byte device key the phone got when it was paired. Four keys
//! are derived from it, one per purpose, so no key is ever used for two things:
//!
//! ```text
//! request MAC    blake3::derive_key("lightning-bridge v2 request mac",   device_key)
//! request body   blake3::derive_key("lightning-bridge v2 request body",  device_key)
//! response MAC   blake3::derive_key("lightning-bridge v2 response mac",  device_key)
//! response body  blake3::derive_key("lightning-bridge v2 response body", device_key)
//! ```
//!
//! **Requests** carry `X-Lightning-Device`, `X-Lightning-Timestamp` (Unix seconds, within
//! [`MAX_CLOCK_SKEW_SECS`] of the server), `X-Lightning-Nonce` (never reused),
//! `X-Lightning-Body-Hash` when there is a body, and `X-Lightning-Signature`, the keyed BLAKE3
//! of [`RequestToSign::canonical`] under the request MAC key. That covers the method, the
//! path, the query string, both content types and the body, and the server's epoch: a value
//! from `/api/v1/health` that changes on every start, so a request recorded before a restart
//! is worthless after it even though the nonces the server had seen are gone.
//!
//! A request body is always sealed: `Content-Type: application/vnd.lightning.e2ee`, the real
//! type in `X-Lightning-Inner-Type`, the bytes encrypted with the request body key in the
//! `LENC` stream format of `lightning_crypto::encrypt_stream`. The body hash is the BLAKE3 of
//! those encrypted bytes, so the server can check the signature before it reads any of them
//! and compare the hash once it has.
//!
//! **Responses** to a signed request are sealed the same way with a key only that request
//! can derive ([`ChannelKeys::response_body_key`]), and carry `X-Lightning-Signature` over
//! [`ResponseToSign::canonical`]: the request's signature, the status and the headers a
//! client acts on. A response cannot be replayed for another request, and a forged status is
//! detected even when there is no body.
//!
//! [`Signer`] is the client side, used by the tests and as the reference implementation.

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use futures::Stream;
use lightning_crypto::CipherError;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use thiserror::Error;
use tokio::task::JoinHandle;
use tokio_util::io::{ReaderStream, StreamReader};
use uuid::Uuid;

pub const E2EE_CONTENT_TYPE: &str = "application/vnd.lightning.e2ee";
pub const DEVICE_HEADER: &str = "x-lightning-device";
pub const TIMESTAMP_HEADER: &str = "x-lightning-timestamp";
pub const NONCE_HEADER: &str = "x-lightning-nonce";
pub const SIGNATURE_HEADER: &str = "x-lightning-signature";
pub const BODY_HASH_HEADER: &str = "x-lightning-body-hash";
pub const INNER_TYPE_HEADER: &str = "x-lightning-inner-type";
/// `Content-Length` of a sealed response before it was encrypted.
pub const INNER_LENGTH_HEADER: &str = "x-lightning-inner-length";
/// On a rejected signed request: the epoch the client should have signed.
pub const EPOCH_HEADER: &str = "x-lightning-epoch";

/// How far a request's timestamp may be from the server's clock, either way.
pub const MAX_CLOCK_SKEW_SECS: u64 = 60;

const PIPE_BYTES: usize = 64 * 1024;

/// The keys of one device's signed channel.
#[derive(Clone)]
pub struct ChannelKeys {
    request_mac: [u8; 32],
    request_body: [u8; 32],
    response_mac: [u8; 32],
    response_body: [u8; 32],
}

impl ChannelKeys {
    pub fn derive(device_key: &[u8; 32]) -> Self {
        Self {
            request_mac: blake3::derive_key("lightning-bridge v2 request mac", device_key),
            request_body: blake3::derive_key("lightning-bridge v2 request body", device_key),
            response_mac: blake3::derive_key("lightning-bridge v2 response mac", device_key),
            response_body: blake3::derive_key("lightning-bridge v2 response body", device_key),
        }
    }

    /// The key request bodies are sealed with.
    pub fn request_body_key(&self) -> &[u8; 32] {
        &self.request_body
    }

    /// The key the response to the request signed `request_signature` is sealed with.
    pub fn response_body_key(&self, request_signature: &str) -> [u8; 32] {
        *blake3::keyed_hash(&self.response_body, request_signature.as_bytes()).as_bytes()
    }
}

/// Hex BLAKE3 of a request body as it goes over the wire.
pub fn body_hash(body: &[u8]) -> String {
    blake3::hash(body).to_hex().to_string()
}

/// Everything about a request that its signature covers.
#[derive(Debug, Clone, Copy)]
pub struct RequestToSign<'a> {
    pub epoch: &'a str,
    pub method: &'a str,
    pub path: &'a str,
    /// The query string exactly as sent, without the `?`; empty when there is none.
    pub query: &'a str,
    pub timestamp: i64,
    pub nonce: &'a str,
    /// The `Content-Type` header; empty when there is none.
    pub content_type: &'a str,
    /// The `X-Lightning-Inner-Type` header; empty when there is none.
    pub inner_type: &'a str,
    /// [`body_hash`] of the body; of the empty string when there is none.
    pub body_hash: &'a str,
}

impl RequestToSign<'_> {
    /// One field per line. No field can contain a line break (HTTP does not allow one in a
    /// request line or a header value), so the lines cannot be shifted against each other.
    pub fn canonical(&self) -> String {
        format!(
            "lightning-bridge-request-v2\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.epoch,
            self.method,
            self.path,
            self.query,
            self.timestamp,
            self.nonce,
            self.content_type,
            self.inner_type,
            self.body_hash,
        )
    }

    pub fn sign(&self, keys: &ChannelKeys) -> String {
        blake3::keyed_hash(&keys.request_mac, self.canonical().as_bytes())
            .to_hex()
            .to_string()
    }

    /// Constant-time check of a signature given as hex.
    pub fn verify(&self, keys: &ChannelKeys, signature_hex: &str) -> bool {
        let Ok(given) = blake3::Hash::from_hex(signature_hex) else {
            return false;
        };
        // `blake3::Hash` compares in constant time.
        blake3::keyed_hash(&keys.request_mac, self.canonical().as_bytes()) == given
    }
}

/// Everything about a response that its signature covers.
#[derive(Debug, Clone, Copy)]
pub struct ResponseToSign<'a> {
    /// The signature of the request this answers.
    pub request_signature: &'a str,
    pub status: u16,
    pub inner_type: &'a str,
    pub inner_length: &'a str,
    pub content_range: &'a str,
    pub content_disposition: &'a str,
    pub etag: &'a str,
}

impl<'a> ResponseToSign<'a> {
    fn from_headers(request_signature: &'a str, status: u16, headers: &'a HeaderMap) -> Self {
        let get = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
        };
        Self {
            request_signature,
            status,
            inner_type: get(INNER_TYPE_HEADER),
            inner_length: get(INNER_LENGTH_HEADER),
            content_range: get(header::CONTENT_RANGE.as_str()),
            content_disposition: get(header::CONTENT_DISPOSITION.as_str()),
            etag: get(header::ETAG.as_str()),
        }
    }

    pub fn canonical(&self) -> String {
        format!(
            "lightning-bridge-response-v2\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.request_signature,
            self.status,
            self.inner_type,
            self.inner_length,
            self.content_range,
            self.content_disposition,
            self.etag,
        )
    }

    pub fn sign(&self, keys: &ChannelKeys) -> String {
        blake3::keyed_hash(&keys.response_mac, self.canonical().as_bytes())
            .to_hex()
            .to_string()
    }

    pub fn verify(&self, keys: &ChannelKeys, signature_hex: &str) -> bool {
        let Ok(given) = blake3::Hash::from_hex(signature_hex) else {
            return false;
        };
        blake3::keyed_hash(&keys.response_mac, self.canonical().as_bytes()) == given
    }
}

/// Seal `plaintext` with `key` in the `LENC` stream format.
pub async fn seal(key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
    let mut sealed = Vec::with_capacity(plaintext.len() + 64);
    lightning_crypto::encrypt_stream(
        plaintext,
        &mut sealed,
        key,
        lightning_crypto::DEFAULT_CHUNK_SIZE,
    )
    .await
    .expect("sealing into memory cannot fail");
    sealed
}

/// Open what [`seal`] produced. Fails on a wrong key, a changed byte or a cut-off stream.
pub async fn open(key: &[u8; 32], sealed: &[u8]) -> Result<Vec<u8>, CipherError> {
    let mut plaintext = Vec::with_capacity(sealed.len());
    lightning_crypto::decrypt_stream(sealed, &mut plaintext, key).await?;
    Ok(plaintext)
}

/// What the server remembers of a signed request while it answers it.
pub(crate) struct SignedSession {
    pub(crate) keys: ChannelKeys,
    pub(crate) request_signature: String,
    /// The body hash the request declared (and signed).
    pub(crate) declared_body_hash: String,
    /// The signed `X-Lightning-Inner-Type`, i.e. the type of the body once opened.
    pub(crate) inner_type: Option<String>,
    /// Whether the request said its body is sealed.
    pub(crate) body_is_sealed: bool,
}

/// Seal a response for the client whose request `session` belongs to: the body encrypted
/// with that request's key (streamed, so a download is never held in memory), the status
/// and the meaningful headers signed. `head_only`: the request was a HEAD, there is no body.
pub(crate) fn seal_response(
    session: &SignedSession,
    response: Response,
    head_only: bool,
) -> Response {
    let (mut parts, body) = response.into_parts();
    let has_body = !head_only
        && parts.status != StatusCode::NO_CONTENT
        && parts.status != StatusCode::NOT_MODIFIED
        && !parts.status.is_informational();

    if let Some(inner_type) = parts.headers.remove(header::CONTENT_TYPE) {
        parts
            .headers
            .insert(HeaderName::from_static(INNER_TYPE_HEADER), inner_type);
    }
    // The sealed body is longer than the plain one and is sent chunked.
    if let Some(length) = parts.headers.remove(header::CONTENT_LENGTH) {
        parts
            .headers
            .insert(HeaderName::from_static(INNER_LENGTH_HEADER), length);
    }
    let signature = ResponseToSign::from_headers(
        &session.request_signature,
        parts.status.as_u16(),
        &parts.headers,
    )
    .sign(&session.keys);
    if let Ok(value) = HeaderValue::from_str(&signature) {
        parts
            .headers
            .insert(HeaderName::from_static(SIGNATURE_HEADER), value);
    }

    if !has_body {
        return Response::from_parts(parts, Body::empty());
    }
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(E2EE_CONTENT_TYPE),
    );
    let key = session.keys.response_body_key(&session.request_signature);
    let (mut sealed_tx, sealed_rx) = tokio::io::duplex(PIPE_BYTES);
    let sealing = tokio::spawn(async move {
        let plain = StreamReader::new(crate::http::io_stream(body.into_data_stream()));
        tokio::pin!(plain);
        lightning_crypto::encrypt_stream(
            &mut plain,
            &mut sealed_tx,
            &key,
            lightning_crypto::DEFAULT_CHUNK_SIZE,
        )
        .await
        .map(drop)
    });
    let sealed = Body::from_stream(SealedBody {
        sealed: ReaderStream::with_capacity(sealed_rx, PIPE_BYTES),
        sealing: Some(sealing),
    });
    Response::from_parts(parts, sealed)
}

/// The sealed bytes of a response, ending the way the sealing ended.
///
/// The pipe reads as a clean end of stream however the sealing task stops, also when the
/// plain body failed half-way (the file could not be read, or shrank). The client notices
/// the missing final chunk, but the server has to notice as well: a response that ends
/// cleanly counts as delivered. So the end of the pipe is passed on only once the task has
/// reported success, and as an error otherwise.
struct SealedBody {
    sealed: ReaderStream<tokio::io::DuplexStream>,
    sealing: Option<JoinHandle<Result<(), CipherError>>>,
}

impl Stream for SealedBody {
    type Item = std::io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if let Some(item) = std::task::ready!(Pin::new(&mut this.sealed).poll_next(cx)) {
            return Poll::Ready(Some(item));
        }
        let Some(sealing) = this.sealing.as_mut() else {
            return Poll::Ready(None);
        };
        let outcome = std::task::ready!(Pin::new(sealing).poll(cx));
        this.sealing = None;
        Poll::Ready(match outcome {
            Ok(Ok(())) => None,
            _ => Some(Err(std::io::Error::other(
                "the response could not be sealed",
            ))),
        })
    }
}

impl Drop for SealedBody {
    fn drop(&mut self) {
        // The client went away: stop reading the plain body.
        if let Some(sealing) = self.sealing.take() {
            sealing.abort();
        }
    }
}

/// A request built by [`Signer`]: the headers to send and the (sealed) body.
#[derive(Debug, Clone)]
pub struct SignedRequest {
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
    /// The request's signature; needed to open the response.
    pub signature: String,
}

#[derive(Debug, Error)]
pub enum SignedResponseError {
    #[error("the response is not signed by the paired desktop")]
    BadSignature,
    #[error("the response body could not be opened: {0}")]
    Body(#[from] CipherError),
}

/// The client side of the signed channel.
pub struct Signer {
    keys: ChannelKeys,
    device_id: Uuid,
    epoch: String,
}

impl Signer {
    /// `epoch` is the `epoch` field of `GET /api/v1/health`.
    pub fn new(device_key: &[u8; 32], device_id: Uuid, epoch: impl Into<String>) -> Self {
        Self {
            keys: ChannelKeys::derive(device_key),
            device_id,
            epoch: epoch.into(),
        }
    }

    pub fn keys(&self) -> &ChannelKeys {
        &self.keys
    }

    /// Sign a request stamped now, with a fresh nonce. `body` is the inner content type and
    /// the plain bytes; it is sealed here.
    pub async fn request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<(&str, &[u8])>,
    ) -> SignedRequest {
        let nonce = lightning_crypto::generate_pairing_token();
        self.request_at(
            method,
            path_and_query,
            body,
            chrono::Utc::now().timestamp(),
            &nonce,
        )
        .await
    }

    /// Like [`request`](Self::request) with a given timestamp and nonce.
    pub async fn request_at(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<(&str, &[u8])>,
        timestamp: i64,
        nonce: &str,
    ) -> SignedRequest {
        let (path, query) = path_and_query
            .split_once('?')
            .unwrap_or((path_and_query, ""));
        let mut headers = vec![
            (DEVICE_HEADER, self.device_id.to_string()),
            (TIMESTAMP_HEADER, timestamp.to_string()),
            (NONCE_HEADER, nonce.to_owned()),
        ];
        let (sealed, content_type, inner_type) = match body {
            Some((inner_type, plain)) => (
                seal(&self.keys.request_body, plain).await,
                E2EE_CONTENT_TYPE,
                inner_type,
            ),
            None => (Vec::new(), "", ""),
        };
        let hash = body_hash(&sealed);
        if body.is_some() {
            headers.push(("content-type", content_type.to_owned()));
            headers.push((INNER_TYPE_HEADER, inner_type.to_owned()));
            headers.push((BODY_HASH_HEADER, hash.clone()));
        }
        let signature = RequestToSign {
            epoch: &self.epoch,
            method,
            path,
            query,
            timestamp,
            nonce,
            content_type,
            inner_type,
            body_hash: &hash,
        }
        .sign(&self.keys);
        headers.push((SIGNATURE_HEADER, signature.clone()));
        SignedRequest {
            headers,
            body: sealed,
            signature,
        }
    }

    /// Check a response to the request signed `request_signature` and open its body.
    /// An empty `body` is what a response without one (204, HEAD) has.
    pub async fn open_response(
        &self,
        request_signature: &str,
        status: u16,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<Vec<u8>, SignedResponseError> {
        let signature = headers
            .get(SIGNATURE_HEADER)
            .and_then(|v| v.to_str().ok())
            .ok_or(SignedResponseError::BadSignature)?;
        if !ResponseToSign::from_headers(request_signature, status, headers)
            .verify(&self.keys, signature)
        {
            return Err(SignedResponseError::BadSignature);
        }
        let sealed = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with(E2EE_CONTENT_TYPE));
        if !sealed {
            // Only a response that has no body is sent without one. Anything else here was
            // put there by someone other than the desktop.
            return if body.is_empty() {
                Ok(Vec::new())
            } else {
                Err(SignedResponseError::BadSignature)
            };
        }
        let key = self.keys.response_body_key(request_signature);
        Ok(open(&key, body).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample<'a>() -> RequestToSign<'a> {
        RequestToSign {
            epoch: "epoch-1",
            method: "GET",
            path: "/api/v1/clipboard",
            query: "format=raw",
            timestamp: 1_700_000_000,
            nonce: "n-1",
            content_type: "",
            inner_type: "",
            body_hash: "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
        }
    }

    #[test]
    fn the_four_keys_differ_from_each_other_and_from_the_device_key() {
        let device_key = [7u8; 32];
        let keys = ChannelKeys::derive(&device_key);
        let all = [
            device_key,
            keys.request_mac,
            keys.request_body,
            keys.response_mac,
            keys.response_body,
        ];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_ne!(keys.response_body_key("a"), keys.response_body_key("b"));
    }

    /// A fixed vector, so that a change to the canonical form (which would lock out every
    /// existing client) cannot happen unnoticed.
    #[test]
    fn request_signature_vector() {
        let keys = ChannelKeys::derive(&[7u8; 32]);
        let request = sample();
        assert_eq!(
            request.canonical(),
            "lightning-bridge-request-v2\nepoch-1\nGET\n/api/v1/clipboard\nformat=raw\n\
             1700000000\nn-1\n\n\n\
             af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        assert_eq!(request.body_hash, body_hash(b""));
        let signature = request.sign(&keys);
        assert_eq!(
            signature,
            blake3::keyed_hash(
                &blake3::derive_key("lightning-bridge v2 request mac", &[7u8; 32]),
                request.canonical().as_bytes()
            )
            .to_hex()
            .to_string()
        );
        assert!(request.verify(&keys, &signature));
    }

    #[test]
    fn every_signed_field_matters() {
        let keys = ChannelKeys::derive(&[7u8; 32]);
        let signature = sample().sign(&keys);
        let changed: [RequestToSign; 9] = [
            RequestToSign {
                epoch: "epoch-2",
                ..sample()
            },
            RequestToSign {
                method: "POST",
                ..sample()
            },
            RequestToSign {
                path: "/api/v1/outbox",
                ..sample()
            },
            RequestToSign {
                query: "",
                ..sample()
            },
            RequestToSign {
                timestamp: 1_700_000_001,
                ..sample()
            },
            RequestToSign {
                nonce: "n-2",
                ..sample()
            },
            RequestToSign {
                content_type: "text/plain",
                ..sample()
            },
            RequestToSign {
                inner_type: "application/json",
                ..sample()
            },
            RequestToSign {
                body_hash: "00",
                ..sample()
            },
        ];
        for request in changed {
            assert!(!request.verify(&keys, &signature), "{request:?}");
        }
        assert!(!sample().verify(&ChannelKeys::derive(&[8u8; 32]), &signature));
        assert!(!sample().verify(&keys, "not hex"));
        assert!(!sample().verify(&keys, ""));
    }

    #[tokio::test]
    async fn a_sealed_body_opens_only_with_its_key_and_only_whole() {
        let keys = ChannelKeys::derive(&[7u8; 32]);
        let sealed = seal(keys.request_body_key(), "机密 🔒".as_bytes()).await;
        assert_eq!(
            open(keys.request_body_key(), &sealed).await.unwrap(),
            "机密 🔒".as_bytes()
        );
        assert!(open(&keys.response_body_key("x"), &sealed).await.is_err());
        assert!(open(keys.request_body_key(), &sealed[..sealed.len() - 1])
            .await
            .is_err());
        let mut flipped = sealed.clone();
        *flipped.last_mut().unwrap() ^= 1;
        assert!(open(keys.request_body_key(), &flipped).await.is_err());
    }
}
