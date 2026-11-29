//! `GET /api/v1/setup/{token}`: one-time downloads for setting up an iPhone (the
//! configuration profile with the bridge's root CA, pre-made Shortcuts).
//!
//! Like pairing, this is reached by someone who is not paired yet, so it is fenced in the
//! same way: it exists only while the desktop shows a setup guide (otherwise it answers like
//! any unknown path), each token is random, single-use and short-lived (the application keeps
//! only its hash), and an address, then everyone, is refused for a while after a few unknown
//! tokens. What it hands out holds no secret: the profile carries a public certificate and a
//! link. The token keeps the route from serving whoever scans the network, and makes a QR
//! that was photographed useless once it has been used.
//!
//! What it does not stop: someone who can intercept the phone's connection (ARP spoofing on
//! the same Wi-Fi) can hand the phone a profile of their own instead. The phone has no
//! trusted way to check it before installing; the user compares the root's SHA-256 that iOS
//! shows in the profile's details with the one the desktop shows.

use crate::delegate::SetupDownload;
use crate::http::ApiError;
use crate::listener::PeerIp;
use crate::server::AppState;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use std::time::Instant;
use tracing::debug;

/// Longer than any token the application hands out (43 characters of base64url).
const MAX_TOKEN_LEN: usize = 128;

pub(crate) async fn download(
    State(state): State<AppState>,
    Extension(PeerIp(peer)): Extension<PeerIp>,
    method: Method,
    Path(token): Path<String>,
) -> Response {
    // Axum answers HEAD with the GET handler; a probe must not spend the token.
    if method != Method::GET {
        return (
            [(header::ALLOW, HeaderValue::from_static("GET"))],
            ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
        )
            .into_response();
    }
    // To the network there is no such route while no guide is open.
    if !state.delegate.setup_downloads_open() {
        return ApiError::NOT_FOUND.into_response();
    }
    // The guide only works over TLS: the phone installs the root that signs this
    // certificate, and the token in the address should not cross the network in the clear.
    if !state.tls_enabled {
        return ApiError::TLS_REQUIRED.into_response();
    }
    let throttle = &state.setup_throttle;
    if !throttle.allows(peer, Instant::now()) {
        let mut response = ApiError::TOO_MANY_ATTEMPTS.into_response();
        response.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from(crate::pair::FAILURE_WINDOW.as_secs()),
        );
        return response;
    }
    let well_formed = !token.is_empty()
        && token.len() <= MAX_TOKEN_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let found = if well_formed {
        state.delegate.redeem_setup_download(&token)
    } else {
        None
    };
    let Some(file) = found else {
        throttle.failed(peer, Instant::now());
        debug!("refused a setup download with an unknown token");
        return ApiError::NOT_FOUND.into_response();
    };
    if let (Some(root), Some(certificate)) = (file.installs_root.clone(), state.certificate.clone())
    {
        // Writes the root's record. A profile built before the root changed is not recorded:
        // the phone that installs it still needs a new one.
        let current =
            tokio::task::spawn_blocking(move || certificate.mark_profile_handed_out(&root))
                .await
                .unwrap_or(false);
        if !current {
            debug!("handed out a setup profile with a root that has changed since");
        }
    }
    file_response(file)
}

fn file_response(file: SetupDownload) -> Response {
    let content_type = HeaderValue::from_str(&file.content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let disposition = HeaderValue::from_str(&content_disposition(&file.file_name))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        file.body,
    )
        .into_response()
}

/// `attachment` with the name twice: plain ASCII for old clients, and the UTF-8 name
/// (RFC 6266 / RFC 5987) for the rest, so a Chinese Shortcut name arrives intact.
fn content_disposition(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_survive_in_both_spellings() {
        assert_eq!(
            content_disposition("Lightning.mobileconfig"),
            "attachment; filename=\"Lightning.mobileconfig\"; \
             filename*=UTF-8''Lightning.mobileconfig"
        );
        let header = content_disposition("发送剪贴板.shortcut");
        assert!(header.contains("filename=\"_____.shortcut\""), "{header}");
        assert!(header.contains("filename*=UTF-8''%E5%8F%91"), "{header}");
        // Nothing that could end the quoted string or the header.
        let header = content_disposition("a\"b\r\n.txt");
        assert!(!header.contains("a\"b") && !header.contains('\r'));
    }
}
