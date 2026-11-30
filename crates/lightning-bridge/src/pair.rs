//! `POST /api/v1/pair`: a phone trades the one-time code from the pairing QR for its
//! long-lived credentials.
//!
//! The only route besides health that takes a request from someone who is not paired, so it
//! is fenced in: it exists only while the desktop shows a code, needs a transport that hides
//! the answer (TLS, or plain HTTP that the user explicitly allowed bearer tokens on), reads
//! at most a few KiB, and refuses an address, and then everyone, after a few wrong codes.
//! Codes carry 256 random bits, so the limits are not what keeps them from being guessed;
//! they keep a scanner from turning the route into a load or a log flood.
//!
//! What it does not stop: someone who can intercept the phone's first connection (ARP
//! spoofing on the same Wi-Fi) can relay the claim and keep the answer. A browser accepts
//! whatever self-signed certificate it is shown once the user taps through the warning; only
//! a client that pins the key from the QR closes that gap.

use crate::auth::{Authed, Channel};
use crate::clipboard::read_bounded;
use crate::delegate::{ClaimRefused, PairingClaim};
use crate::http::ApiError;
use crate::listener::PeerIp;
use crate::server::AppState;
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use lightning_proto::DevicePlatform;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use tracing::debug;
use uuid::Uuid;

/// Larger than any honest claim (a code, a name, a platform).
const MAX_CLAIM_BYTES: usize = 4 * 1024;
const MAX_CODE_LEN: usize = 128;
/// A phone name longer than this is cut.
const MAX_NAME_CHARS: usize = 64;

/// Wrong codes counted over this window.
pub(crate) const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Wrong codes one address may send in the window. A person retyping a code needs one or
/// two; a stale QR opened a few times a few more.
const MAX_FAILURES_PER_IP: usize = 5;
/// Wrong codes from all addresses together. Past this nobody can pair until the window has
/// passed: someone on the network could keep pairing blocked, but never get a code through.
const MAX_FAILURES: usize = 20;

#[derive(Deserialize)]
struct ClaimRequest {
    code: String,
    #[serde(default)]
    device_name: Option<String>,
    #[serde(default)]
    platform: Option<DevicePlatform>,
}

/// Returned once. The phone stores it; nothing in it is ever shown again.
#[derive(Serialize)]
struct ClaimResponse {
    device_id: Uuid,
    device_name: String,
    /// `Authorization: Bearer <token>` (TLS only).
    token: String,
    /// The device key for the signed channel, hex.
    device_key: String,
    desktop_id: String,
    desktop_name: String,
    /// The code re-linked a phone that was paired before: same id, queue and settings.
    relinked: bool,
}

pub(crate) async fn claim(
    State(state): State<AppState>,
    Extension(PeerIp(peer)): Extension<PeerIp>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match claim_inner(&state, peer, &headers, body).await {
        Ok(response) => Json(response).into_response(),
        Err(ApiError::TOO_MANY_ATTEMPTS) => {
            let mut response = ApiError::TOO_MANY_ATTEMPTS.into_response();
            response.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from(FAILURE_WINDOW.as_secs()),
            );
            response
        }
        Err(error) => error.into_response(),
    }
}

async fn claim_inner(
    state: &AppState,
    peer: IpAddr,
    headers: &HeaderMap,
    body: Body,
) -> Result<ClaimResponse, ApiError> {
    // Not even the throttle's answer while no code is shown: to the network there is no
    // such route.
    if !state.delegate.pairing_open() {
        return Err(ApiError::NOT_FOUND);
    }
    // The answer is a bearer credential.
    if !state.bearer_allowed() {
        return Err(ApiError::TLS_REQUIRED);
    }
    let throttle = &state.pairing_throttle;
    if !throttle.allows(peer, Instant::now()) {
        return Err(ApiError::TOO_MANY_ATTEMPTS);
    }
    let declared_length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared_length.is_some_and(|len| len > MAX_CLAIM_BYTES as u64) {
        return Err(ApiError::TOO_LARGE);
    }
    let body = tokio::time::timeout(
        state.limits.body_read_timeout,
        read_bounded(body, MAX_CLAIM_BYTES),
    )
    .await
    .map_err(|_| ApiError::TIMEOUT)??;

    let refused = |error: ApiError| {
        throttle.failed(peer, Instant::now());
        error
    };
    let request: ClaimRequest =
        serde_json::from_slice(&body).map_err(|_| refused(ApiError::BAD_REQUEST))?;
    let code = request.code.trim();
    if code.is_empty() || code.len() > MAX_CODE_LEN {
        return Err(refused(ApiError::PAIRING_INVALID));
    }
    let claim = PairingClaim {
        code: code.to_owned(),
        device_name: request
            .device_name
            .map(|name| clean_name(&name))
            .filter(|name| !name.is_empty()),
        platform: request.platform,
        remote: peer,
    };
    match state.delegate.claim_pairing(claim).await {
        Ok(claimed) => Ok(ClaimResponse {
            device_id: claimed.device.id,
            device_name: claimed.device.name,
            token: claimed.token,
            device_key: claimed.device_key_hex,
            desktop_id: state.desktop_id.to_string(),
            desktop_name: state.delegate.device_name(),
            relinked: claimed.relinked,
        }),
        Err(ClaimRefused::Invalid) => {
            debug!("refused a pairing claim with an unknown code");
            Err(refused(ApiError::PAIRING_INVALID))
        }
        Err(ClaimRefused::Failed) => Err(ApiError::INTERNAL),
    }
}

/// Codes one signed-in phone may ask for in [`FAILURE_WINDOW`] to move its page. One is
/// all an honest page needs; each new one replaces the previous one anyway.
const MAX_RELINKS_PER_DEVICE: usize = 5;

#[derive(Serialize)]
pub(crate) struct RelinkResponse {
    /// `https://<label>.local:<port>/#pair=<code>&id=<desktop id>[&fp=<pin>]&relink=1`: the
    /// page opens it, and the page on that origin claims the code like any pairing link.
    url: String,
}

/// `POST /api/v1/session/relink`: a paired page opened by address asks for a one-time code
/// that re-links its own device, to carry its pairing to this desktop's `.local` name (a
/// different origin, so different browser storage). Behind authentication like every API
/// route; no body is read. The device is always the authenticated one: there is no way to
/// ask for another. No long-lived credential goes into the link, only the one-time code.
pub(crate) async fn relink_to_local_name(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
) -> Result<Json<RelinkResponse>, ApiError> {
    // A download link opens exactly one file and nothing else.
    if matches!(authed.channel, Channel::Link(_)) {
        return Err(ApiError::UNAUTHORIZED);
    }
    // The code is a credential for whoever claims it, and the page that claims it uses its
    // bearer token: neither may travel in the clear.
    if !state.bearer_allowed() {
        return Err(ApiError::TLS_REQUIRED);
    }
    if !state
        .relink_throttle
        .allows(authed.device.id, Instant::now())
    {
        return Err(ApiError::TOO_MANY_ATTEMPTS);
    }
    let code = state
        .delegate
        .relink_code(&authed.device)
        .await
        .ok_or(ApiError::UNAUTHORIZED)?;
    let label = crate::mdns::host_label(&state.delegate.device_name(), &state.desktop_id);
    let scheme = if state.tls_enabled { "https" } else { "http" };
    let mut url = format!(
        "{scheme}://{label}.local:{}/#pair={code}&id={}",
        state.port, state.desktop_id
    );
    if let Some(certificate) = &state.certificate {
        url.push_str(&format!("&fp={}", certificate.pin()));
    }
    url.push_str("&relink=1");
    Ok(Json(RelinkResponse { url }))
}

/// Requests for a relink code in the last [`FAILURE_WINDOW`], per signed-in device.
#[derive(Default)]
pub(crate) struct RelinkThrottle {
    recent: Mutex<HashMap<Uuid, VecDeque<Instant>>>,
}

impl RelinkThrottle {
    /// Counts the request when it is allowed.
    pub(crate) fn allows(&self, device: Uuid, now: Instant) -> bool {
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.retain(|_, times| {
            while times
                .front()
                .is_some_and(|t| now.duration_since(*t) >= FAILURE_WINDOW)
            {
                times.pop_front();
            }
            !times.is_empty()
        });
        let times = recent.entry(device).or_default();
        if times.len() >= MAX_RELINKS_PER_DEVICE {
            return false;
        }
        times.push_back(now);
        true
    }
}

/// A name from the network, made fit to show: no control characters, bounded length.
fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Wrong pairing codes in the last [`FAILURE_WINDOW`], per address and in total.
#[derive(Default)]
pub(crate) struct PairingThrottle {
    failures: Mutex<Failures>,
}

#[derive(Default)]
struct Failures {
    all: VecDeque<Instant>,
    by_ip: HashMap<IpAddr, VecDeque<Instant>>,
}

impl PairingThrottle {
    pub(crate) fn allows(&self, ip: IpAddr, now: Instant) -> bool {
        let mut failures = self.lock();
        failures.forget_before(now);
        failures.all.len() < MAX_FAILURES
            && failures
                .by_ip
                .get(&ip)
                .is_none_or(|recent| recent.len() < MAX_FAILURES_PER_IP)
    }

    pub(crate) fn failed(&self, ip: IpAddr, now: Instant) {
        let mut failures = self.lock();
        failures.forget_before(now);
        failures.all.push_back(now);
        failures.by_ip.entry(ip).or_default().push_back(now);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Failures> {
        self.failures.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Failures {
    /// Drop what is older than the window. Bounded: every entry was added by a counted
    /// failure, and the total is capped by refusing past [`MAX_FAILURES`].
    fn forget_before(&mut self, now: Instant) {
        let fresh = |at: &Instant| now.saturating_duration_since(*at) < FAILURE_WINDOW;
        while self.all.front().is_some_and(|at| !fresh(at)) {
            self.all.pop_front();
        }
        self.by_ip.retain(|_, recent| {
            while recent.front().is_some_and(|at| !fresh(at)) {
                recent.pop_front();
            }
            !recent.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_codes_lock_out_an_address_then_everyone_until_the_window_passes() {
        let throttle = PairingThrottle::default();
        let start = Instant::now();
        let ip = |last: u8| IpAddr::from([192, 168, 1, last]);

        for _ in 0..MAX_FAILURES_PER_IP {
            assert!(throttle.allows(ip(10), start));
            throttle.failed(ip(10), start);
        }
        assert!(!throttle.allows(ip(10), start), "this address is out");
        assert!(throttle.allows(ip(11), start), "others are not");

        // Many addresses, a few wrong codes each.
        for last in 20..40 {
            if !throttle.allows(ip(last), start) {
                break;
            }
            throttle.failed(ip(last), start);
        }
        assert!(!throttle.allows(ip(99), start), "a global limit");

        let later = start + FAILURE_WINDOW;
        assert!(throttle.allows(ip(10), later));
        assert!(throttle.allows(ip(99), later));
        assert!(
            throttle.lock().by_ip.is_empty(),
            "nothing is kept after the window"
        );
    }

    #[test]
    fn names_from_the_network_are_made_fit_to_show() {
        assert_eq!(clean_name("  Pixel\u{0}\n 9 "), "Pixel 9");
        assert_eq!(clean_name(&"x".repeat(500)).chars().count(), MAX_NAME_CHARS);
    }
}
