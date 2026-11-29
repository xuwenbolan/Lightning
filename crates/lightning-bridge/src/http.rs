//! What every request and response goes through, whatever the route: the Host and Origin
//! checks, the response headers, and the error body.

use axum::body::{BodyDataStream, Bytes};
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use futures::Stream;
use std::net::IpAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

/// The page loads its own script, stylesheet, icons and manifest and talks to its own
/// origin. Nothing else: no inline script, no other origin, no framing.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    connect-src 'self'; img-src 'self' data:; manifest-src 'self'; base-uri 'none'; \
    form-action 'none'; frame-ancestors 'none'";

/// A refusal, as the client sees it: a status and a stable machine-readable code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ApiError {
    pub(crate) status: StatusCode,
    pub(crate) code: &'static str,
}

impl ApiError {
    pub(crate) const fn new(status: StatusCode, code: &'static str) -> Self {
        Self { status, code }
    }

    pub(crate) const UNAUTHORIZED: Self = Self::new(StatusCode::UNAUTHORIZED, "unauthorized");
    /// A bearer credential arrived over plain HTTP, where anyone on the network can read it.
    pub(crate) const TLS_REQUIRED: Self = Self::new(StatusCode::UPGRADE_REQUIRED, "tls_required");
    pub(crate) const CLIPBOARD_SYNC_OFF: Self =
        Self::new(StatusCode::FORBIDDEN, "clipboard_sync_off");
    pub(crate) const NOT_FOUND: Self = Self::new(StatusCode::NOT_FOUND, "not_found");
    /// The item is still queued but the file behind it is gone from the desktop.
    pub(crate) const SOURCE_GONE: Self = Self::new(StatusCode::GONE, "source_gone");
    /// The user stopped this transfer on the desktop. Distinct from every network failure:
    /// the page must not try again by itself.
    pub(crate) const CANCELLED_BY_DESKTOP: Self =
        Self::new(StatusCode::GONE, "cancelled_by_desktop");
    pub(crate) const BAD_REQUEST: Self = Self::new(StatusCode::BAD_REQUEST, "bad_request");
    pub(crate) const TOO_LARGE: Self = Self::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large");
    pub(crate) const TIMEOUT: Self = Self::new(StatusCode::REQUEST_TIMEOUT, "timeout");
    pub(crate) const UNSUPPORTED_TYPE: Self =
        Self::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_type");
    /// A signed request whose body is not sealed, or does not match what was signed.
    pub(crate) const BODY_NOT_SEALED: Self =
        Self::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "body_not_sealed");
    pub(crate) const BODY_MISMATCH: Self = Self::new(StatusCode::BAD_REQUEST, "body_mismatch");
    pub(crate) const BUSY: Self = Self::new(StatusCode::SERVICE_UNAVAILABLE, "busy");
    pub(crate) const NO_SPACE: Self = Self::new(StatusCode::INSUFFICIENT_STORAGE, "no_space");
    pub(crate) const INTERNAL: Self = Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal");
    pub(crate) const PRECONDITION_FAILED: Self =
        Self::new(StatusCode::PRECONDITION_FAILED, "precondition_failed");
    /// The pairing code is unknown, expired, already used, or meant for a removed phone.
    pub(crate) const PAIRING_INVALID: Self = Self::new(StatusCode::FORBIDDEN, "pairing_invalid");
    pub(crate) const TOO_MANY_ATTEMPTS: Self =
        Self::new(StatusCode::TOO_MANY_REQUESTS, "too_many_attempts");
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(serde_json::json!({ "error": self.code }))).into_response()
    }
}

/// Outermost layer: refuse requests that were not meant for this server, and put the
/// security headers on everything that leaves it.
pub(crate) async fn guard(request: Request, next: Next) -> Response {
    let headers = request.headers();
    let mut response = if !host_is_ours(headers) {
        // A page on some other site whose name was re-pointed at this address (DNS
        // rebinding) arrives with that site's name in Host.
        ApiError::new(StatusCode::MISDIRECTED_REQUEST, "unknown_host").into_response()
    } else if request.uri().path().starts_with("/api/") && !origin_is_ours(headers) {
        ApiError::new(StatusCode::FORBIDDEN, "cross_origin").into_response()
    } else {
        next.run(request).await
    };

    let out = response.headers_mut();
    let fixed = [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
    ];
    for (name, value) in fixed {
        out.insert(name, HeaderValue::from_static(value));
    }
    // Clipboard text, file lists and files must not linger in a browser or proxy cache.
    out.entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

/// What plain HTTP on the TLS port gets: a page request is sent on to the same address over
/// HTTPS (the browser keeps the `#fragment`, so a pairing link typed or pasted without its
/// scheme still works); anything else is refused, since whatever it carried has already
/// crossed the network in the clear. The query is dropped rather than repeated.
pub(crate) fn https_redirect() -> Router {
    Router::new()
        .fallback(redirect_to_https)
        .layer(axum::middleware::from_fn(guard))
}

async fn redirect_to_https(method: Method, headers: HeaderMap, uri: Uri) -> Response {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    let (Some(host), true) = (host, method == Method::GET || method == Method::HEAD) else {
        return ApiError::new(StatusCode::UPGRADE_REQUIRED, "tls_required").into_response();
    };
    let location = format!("https://{host}{}", uri.path());
    match HeaderValue::from_str(&location) {
        Ok(location) => (
            StatusCode::TEMPORARY_REDIRECT,
            [
                (header::LOCATION, location),
                (header::CONNECTION, HeaderValue::from_static("close")),
            ],
        )
            .into_response(),
        Err(_) => ApiError::BAD_REQUEST.into_response(),
    }
}

/// Whether `Host` names this machine the way a phone on the LAN would: an IP address,
/// `localhost` or an mDNS `.local` name. A public DNS name can be pointed at a private
/// address by whoever owns it; these cannot.
fn host_is_ours(headers: &HeaderMap) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return false;
    };
    host.to_str().is_ok_and(is_local_authority)
}

/// A same-origin request from the bridge page carries either no `Origin` (GET) or its own.
/// Anything else is another site scripting this one.
fn origin_is_ours(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let (Ok(origin), Some(Ok(host))) = (
        origin.to_str(),
        headers.get(header::HOST).map(HeaderValue::to_str),
    ) else {
        return false;
    };
    origin
        .split_once("://")
        .is_some_and(|(_, authority)| authority.eq_ignore_ascii_case(host))
}

fn is_local_authority(authority: &str) -> bool {
    let host = host_of(authority);
    if host.is_empty() {
        return false;
    }
    if let Some(v6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return v6.parse::<std::net::Ipv6Addr>().is_ok();
    }
    if host.parse::<IpAddr>().is_ok() {
        return true;
    }
    let name = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    name == "localhost"
        || name
            .strip_suffix(".local")
            .is_some_and(|label| !label.is_empty())
}

/// `host` of `host`, `host:port`, `[v6]` and `[v6]:port`.
fn host_of(authority: &str) -> &str {
    if authority.starts_with('[') {
        return match authority.find(']') {
            Some(end) => &authority[..=end],
            None => "",
        };
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        Some(_) => "",
        None => authority,
    }
}

/// A body's data frames as an `io` stream, for `StreamReader`.
pub(crate) fn io_stream(body: BodyDataStream) -> IoStream {
    IoStream(body)
}

pub(crate) struct IoStream(BodyDataStream);

impl Stream for IoStream {
    type Item = std::io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.0)
            .poll_next(cx)
            .map(|item| item.map(|chunk| chunk.map_err(std::io::Error::other)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_addresses_and_local_names_are_this_host() {
        for ours in [
            "192.168.1.23:53318",
            "192.168.1.23",
            "127.0.0.1:8080",
            "localhost",
            "LOCALHOST:53318",
            "desk.local:53318",
            "My-Mac.local.",
            "[::1]:53318",
            "[fe80::1]",
        ] {
            assert!(is_local_authority(ours), "{ours}");
        }
        for not_ours in [
            "",
            "attacker-rebind.example:53318",
            "example.com",
            "192.168.1.23.example.com",
            "local",
            ".local",
            "evil.local.example.com",
            "localhost.example.com",
            "[::1",
            "host:port",
            "1.2.3.4:80:80",
        ] {
            assert!(!is_local_authority(not_ours), "{not_ours}");
        }
    }

    #[test]
    fn an_origin_must_be_the_host_it_was_sent_to() {
        let headers = |host: &'static str, origin: Option<&'static str>| {
            let mut map = HeaderMap::new();
            map.insert(header::HOST, HeaderValue::from_static(host));
            if let Some(origin) = origin {
                map.insert(header::ORIGIN, HeaderValue::from_static(origin));
            }
            map
        };
        assert!(origin_is_ours(&headers("192.168.1.2:53318", None)));
        assert!(origin_is_ours(&headers(
            "192.168.1.2:53318",
            Some("https://192.168.1.2:53318")
        )));
        assert!(!origin_is_ours(&headers(
            "192.168.1.2:53318",
            Some("https://evil.example")
        )));
        assert!(!origin_is_ours(&headers("192.168.1.2:53318", Some("null"))));
        assert!(!origin_is_ours(&headers(
            "192.168.1.2:53318",
            Some("https://192.168.1.2:1")
        )));
    }
}
