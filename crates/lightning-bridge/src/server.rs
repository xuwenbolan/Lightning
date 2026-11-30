//! Starting and stopping the bridge, and the table of routes.

use crate::auth::{self, NonceCache};
use crate::delegate::BridgeDelegate;
use crate::http::{self, ApiError};
use crate::listener::{self, ListenerConfig};
use crate::mdns::{MdnsAdvertiser, SharedMdns};
use crate::outbox::{self, DownloadLinks};
use crate::pair::{self, PairingThrottle, RelinkThrottle};
use crate::resumable::{self, ResumableUploads};
use crate::tls::{self, BridgeCertificate};
use crate::{clipboard, setup, upload, web_ui};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use serde::Serialize;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::info;

/// How often expired download links and resumable uploads are dropped (and the transfers
/// they stood for closed), at most. Shorter when they themselves are short-lived.
const LINK_SWEEP_INTERVAL: Duration = Duration::from_secs(30);
const MIN_LINK_SWEEP_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("failed to bind bridge listener: {0}")]
    Bind(#[from] std::io::Error),
    #[error("TLS initialization failed: {0}")]
    Tls(String),
}

#[derive(Debug, Clone)]
pub struct BridgeStartOptions {
    pub bind_addr: SocketAddr,
    pub enable_mdns: bool,
    /// Serve HTTPS with the bridge's own self-signed certificate (see [`crate::tls`]).
    pub enable_tls: bool,
    /// Where the key and certificate are kept. Without one, every start is a new identity.
    pub tls_cert_dir: Option<PathBuf>,
    /// A short, stable id of this desktop, as the pairing QR carries it: in the mDNS record
    /// and in the answers to pairing and session requests, so a native client can tell this
    /// desktop from others at any address.
    pub desktop_id: String,
    /// Explicitly opt into accepting raw `Authorization: Bearer` over non-TLS HTTP (default: false!).
    /// When false, non-TLS HTTP requests MUST use the signed channel (see [`crate::signed`]).
    pub allow_insecure_http_bearer: bool,
    pub limits: BridgeLimits,
}

impl Default for BridgeStartOptions {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:53318".parse().unwrap(),
            enable_mdns: true,
            enable_tls: true,
            tls_cert_dir: None,
            desktop_id: String::new(),
            allow_insecure_http_bearer: false,
            limits: BridgeLimits::default(),
        }
    }
}

/// The bounds on what a client can make the bridge hold or wait for. The defaults suit a
/// handful of phones; tests shrink them.
#[derive(Debug, Clone)]
pub struct BridgeLimits {
    /// Connections served at once. Each costs a file descriptor, and desktop apps on macOS
    /// start with only 256 for everything.
    pub max_connections: usize,
    /// Of those, how many one remote address may hold: a browser uses up to six, a download
    /// manager fetching in segments a few more.
    pub max_connections_per_ip: usize,
    pub handshake_timeout: Duration,
    /// How long a request head may take, and how long a keep-alive connection may sit idle.
    pub header_read_timeout: Duration,
    /// How long the whole body of a small request (a clipboard push) may take.
    pub body_read_timeout: Duration,
    /// How long an upload may go without a byte arriving, or a response without a byte
    /// being taken, before the peer is considered gone.
    pub transfer_idle_timeout: Duration,
    /// How long requests in flight get to finish when the bridge shuts down.
    pub shutdown_grace: Duration,
    /// How long a download link stays valid after it was last used.
    pub download_link_ttl: Duration,
    /// How long a resumable upload waits for its next piece before it is dropped with what
    /// had arrived. Long enough for a phone whose browser was frozen with the screen off.
    pub resumable_upload_ttl: Duration,
}

impl Default for BridgeLimits {
    fn default() -> Self {
        Self {
            max_connections: 96,
            max_connections_per_ip: 24,
            handshake_timeout: Duration::from_secs(10),
            header_read_timeout: Duration::from_secs(30),
            body_read_timeout: Duration::from_secs(30),
            transfer_idle_timeout: Duration::from_secs(60),
            shutdown_grace: Duration::from_secs(1),
            download_link_ttl: Duration::from_secs(600),
            resumable_upload_ttl: Duration::from_secs(30 * 60),
        }
    }
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) delegate: Arc<dyn BridgeDelegate>,
    pub(crate) tls_enabled: bool,
    pub(crate) allow_insecure_http_bearer: bool,
    pub(crate) limits: BridgeLimits,
    /// Random per start. Signed requests cover it, so one recorded before a restart cannot
    /// be replayed after it.
    pub(crate) epoch: Arc<str>,
    pub(crate) nonces: Arc<NonceCache>,
    pub(crate) download_links: Arc<DownloadLinks>,
    pub(crate) resumable_uploads: Arc<ResumableUploads>,
    pub(crate) desktop_id: Arc<str>,
    pub(crate) pairing_throttle: Arc<PairingThrottle>,
    /// Unknown setup download tokens, counted like wrong pairing codes.
    pub(crate) setup_throttle: Arc<PairingThrottle>,
    /// Relink codes asked for by signed-in phones (`/api/v1/session/relink`).
    pub(crate) relink_throttle: Arc<RelinkThrottle>,
    /// With TLS: the certificate, told when a setup profile with its root has gone out.
    pub(crate) certificate: Option<Arc<BridgeCertificate>>,
    /// The port the bridge listens on, for links to its `.local` name.
    pub(crate) port: u16,
}

impl AppState {
    fn new(
        delegate: Arc<dyn BridgeDelegate>,
        opts: &BridgeStartOptions,
        certificate: Option<Arc<BridgeCertificate>>,
        port: u16,
    ) -> Self {
        Self {
            delegate,
            tls_enabled: opts.enable_tls,
            allow_insecure_http_bearer: opts.allow_insecure_http_bearer,
            limits: opts.limits.clone(),
            epoch: lightning_crypto::generate_pairing_token().into(),
            nonces: Arc::new(NonceCache::default()),
            download_links: Arc::new(DownloadLinks::new(opts.limits.download_link_ttl)),
            resumable_uploads: Arc::new(ResumableUploads::new(opts.limits.resumable_upload_ttl)),
            desktop_id: opts.desktop_id.as_str().into(),
            pairing_throttle: Arc::new(PairingThrottle::default()),
            setup_throttle: Arc::new(PairingThrottle::default()),
            relink_throttle: Arc::new(RelinkThrottle::default()),
            certificate,
            port,
        }
    }

    /// Whether a credential that anyone who sees it can reuse (the bearer token, a download
    /// link) may be accepted: only where the transport hides it, or where the user has
    /// explicitly said plain HTTP is fine.
    pub(crate) fn bearer_allowed(&self) -> bool {
        self.tls_enabled || self.allow_insecure_http_bearer
    }
}

pub struct BridgeHandle {
    pub local_addr: SocketAddr,
    pub tls_enabled: bool,
    /// SHA-256 of the certificate's public key, as colon-separated hex for people
    /// ([`BridgeCertificate::fingerprint`]). The same across certificate re-issues.
    pub tls_fingerprint: Option<String>,
    /// The same hash as the pin native clients compare ([`BridgeCertificate::pin`]).
    pub tls_pin: Option<String>,
    /// The stored key could not be used and a new one was generated: clients that trusted
    /// or pinned the old one have to trust this one.
    pub tls_certificate_replaced: bool,
    /// Whether the web page works in this mode. It signs in with the bearer token, which
    /// plain HTTP only carries when the user opted into that.
    pub web_page_enabled: bool,
    certificate: Option<Arc<BridgeCertificate>>,
    /// For the host label in the certificate ([`crate::mdns::host_label`]).
    desktop_id: String,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    mdns: Option<SharedMdns>,
}

impl BridgeHandle {
    /// The certificate served right now (DER), if TLS is on. It changes when it is
    /// re-issued for new addresses; its key does not.
    pub fn certificate_der(&self) -> Option<Vec<u8>> {
        self.certificate.as_ref().map(|c| c.certificate_der())
    }

    /// The root CA that signs the certificate (DER), if TLS is on: what an iPhone installs to
    /// trust the bridge. Stable across re-issues of the certificate.
    pub fn ca_certificate_der(&self) -> Option<Vec<u8>> {
        self.certificate.as_ref().map(|c| c.ca_certificate_der())
    }

    /// SHA-256 of the root CA (DER), colon hex, as iOS shows it in the profile's details.
    pub fn ca_fingerprint(&self) -> Option<String> {
        self.certificate.as_ref().map(|c| c.ca_fingerprint())
    }

    /// The certificate served to clients that connect by name (`<label>.local`), signed by
    /// the root.
    pub fn local_certificate_der(&self) -> Option<Vec<u8>> {
        self.certificate.as_ref().map(|c| c.local_certificate_der())
    }

    /// An iPhone setup profile with an earlier root was handed out and the root has changed
    /// since: that iPhone has to install the profile again.
    pub fn ios_profile_outdated(&self) -> bool {
        self.certificate
            .as_ref()
            .is_some_and(|c| c.ios_profile_outdated())
    }

    /// SHA-256 of the certificate served right now, colon hex: what a phone's certificate
    /// viewer shows. Changes with every re-issue, unlike [`Self::tls_fingerprint`].
    pub fn certificate_fingerprint(&self) -> Option<String> {
        self.certificate
            .as_ref()
            .map(|c| c.certificate_fingerprint())
    }

    /// Make the certificate name `addresses` (and the `.local` name of `device_name`) before
    /// links to them are handed out. Re-issues it only if something is missing. The mDNS
    /// announcement follows the name too: after a rename, `<new label>.local` answers and
    /// the old name no longer does.
    pub async fn cover_addresses(
        &self,
        device_name: &str,
        addresses: Vec<IpAddr>,
    ) -> Result<(), BridgeError> {
        crate::mdns::follow(self.mdns.as_ref(), device_name);
        let Some(certificate) = self.certificate.clone() else {
            return Ok(());
        };
        let label = crate::mdns::host_label(device_name, &self.desktop_id);
        tokio::task::spawn_blocking(move || certificate.ensure_covers(&label, &addresses))
            .await
            .map_err(|e| BridgeError::Tls(e.to_string()))?
            .map(drop)
            .map_err(BridgeError::Tls)
    }

    /// Stop listening and end every connection. Requests in flight get a moment to finish;
    /// transfers still running after that are cut and reported as interrupted. Dropping the
    /// handle does the same without waiting.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(mdns) = self.mdns.take() {
            mdns.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .withdraw();
        }
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
    }
}

fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route("/api/v1/session", get(session_handler))
        .route("/api/v1/session/relink", post(pair::relink_to_local_name))
        .route(
            "/api/v1/clipboard",
            get(clipboard::get_clipboard).post(clipboard::post_clipboard),
        )
        .route(
            "/api/v1/files",
            // Files have no size limit. The handler streams them to disk, and nothing of the
            // body is read before the request is authenticated.
            post(upload::upload_files).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/v1/uploads", post(resumable::create))
        .route(
            "/api/v1/uploads/{id}",
            // A piece has no size limit either; it is streamed to disk the same way.
            put(resumable::put_piece)
                .layer(DefaultBodyLimit::disable())
                .get(resumable::status)
                .delete(resumable::cancel),
        )
        .route("/api/v1/outbox", get(outbox::list_outbox))
        .route("/api/v1/outbox/{id}", delete(outbox::dismiss_item))
        .route("/api/v1/outbox/{id}/link", post(outbox::issue_link))
        .route("/api/v1/outbox/{id}/download", get(outbox::download_item))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::require_auth,
        ));

    Router::new()
        .route("/api/v1/pair", post(pair::claim))
        .route("/api/v1/setup/{token}", get(setup::download))
        .route("/", get(index_handler))
        .route("/app.css", get(stylesheet_handler))
        .route("/app.js", get(script_handler))
        .route("/manifest.webmanifest", get(manifest_handler))
        .route("/icon-32.png", get(|| icon(web_ui::ICON_32)))
        .route("/icon-180.png", get(|| icon(web_ui::ICON_180)))
        .route("/icon-192.png", get(|| icon(web_ui::ICON_192)))
        .route("/icon-512.png", get(|| icon(web_ui::ICON_512)))
        .route(
            "/icon-maskable-512.png",
            get(|| icon(web_ui::ICON_MASKABLE_512)),
        )
        .route("/api/v1/health", get(health_handler))
        .merge(api)
        .fallback(|| async { ApiError::NOT_FOUND })
        .layer(axum::middleware::from_fn(http::guard))
        .with_state(state)
}

pub async fn start_bridge(
    opts: BridgeStartOptions,
    delegate: Arc<dyn BridgeDelegate>,
) -> Result<BridgeHandle, BridgeError> {
    let listener = TcpListener::bind(opts.bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let certificate = if opts.enable_tls {
        let label = crate::mdns::host_label(&delegate.device_name(), &opts.desktop_id);
        let addresses = delegate.lan_addresses();
        let dir = opts.tls_cert_dir.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            tls::load_or_create(dir.as_deref(), &label, &addresses)
        })
        .await
        .map_err(|e| BridgeError::Tls(e.to_string()))?;
        Some(loaded.map_err(BridgeError::Tls)?)
    } else {
        None
    };
    let tls_fingerprint = certificate.as_ref().map(|c| c.fingerprint());
    let tls_pin = certificate.as_ref().map(|c| c.pin());
    let tls_certificate_replaced = certificate.as_ref().is_some_and(|c| c.replaced_unusable());

    let state = AppState::new(
        delegate.clone(),
        &opts,
        certificate.clone(),
        local_addr.port(),
    );
    let web_page_enabled = state.bearer_allowed();
    let download_links = state.download_links.clone();
    let resumable_uploads = state.resumable_uploads.clone();
    let app = build_router(state);

    // Uploads that a crash or power cut left half-written.
    let save_dir = delegate.save_dir();
    tokio::task::spawn_blocking(move || upload::sweep_stale_parts(&save_dir));

    let mdns = opts.enable_mdns.then(|| {
        Arc::new(std::sync::Mutex::new(MdnsAdvertiser::start(
            &delegate.device_name(),
            local_addr.port(),
            &opts.desktop_id,
            tls_pin.as_deref(),
        )))
    });

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let serving = tokio::spawn(listener::run(
        listener,
        ListenerConfig {
            limits: opts.limits.clone(),
            tls: certificate.as_ref().map(|certificate| listener::Tls {
                certificate: certificate.clone(),
                acceptor: certificate.acceptor(),
                redirect: http::https_redirect(),
            }),
            app,
            delegate,
            desktop_id: opts.desktop_id.as_str().into(),
            mdns: mdns.clone(),
        },
        shutdown_rx.clone(),
    ));
    let sweep_every = (opts
        .limits
        .download_link_ttl
        .min(opts.limits.resumable_upload_ttl)
        / 2)
    .clamp(MIN_LINK_SWEEP_INTERVAL, LINK_SWEEP_INTERVAL);
    let sweeping = tokio::spawn(sweep(
        download_links,
        resumable_uploads,
        sweep_every,
        shutdown_rx,
    ));

    info!(
        port = local_addr.port(),
        tls = opts.enable_tls,
        "Lightning LAN bridge listening"
    );

    Ok(BridgeHandle {
        local_addr,
        tls_enabled: opts.enable_tls,
        tls_fingerprint,
        tls_pin,
        tls_certificate_replaced,
        web_page_enabled,
        certificate,
        desktop_id: opts.desktop_id.clone(),
        shutdown_tx,
        tasks: vec![serving, sweeping],
        mdns,
    })
}

/// Drop download links and resumable uploads as they expire, and all of them when the bridge
/// stops. A download that was started through a link and never finished, or an upload whose
/// phone never came back, ends here: its session is dropped, which is what tells the
/// application it was interrupted.
async fn sweep(
    links: Arc<DownloadLinks>,
    uploads: Arc<ResumableUploads>,
    every: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.wait_for(|stop| *stop) => break,
            _ = tick.tick() => {
                links.drop_expired();
                uploads.drop_expired();
            }
        }
    }
    links.clear();
    uploads.clear();
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    protocol: &'static str,
    epoch: String,
}

/// Unauthenticated, so it says nothing about the machine or its owner: only that this is a
/// Lightning bridge, and the epoch a signed request has to cover.
async fn health_handler(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        protocol: "lightning-bridge/1",
        epoch: state.epoch.to_string(),
    })
}

#[derive(Debug, Serialize)]
struct SessionResponse {
    /// This desktop's name. Only a paired device gets to see it.
    desktop_name: String,
    desktop_id: String,
    device_id: uuid::Uuid,
    device_name: String,
    sync_clipboard: bool,
    /// `<label>.local`, the name this desktop answers to (and the origin the iPhone's Home
    /// Screen icon opens). A page opened by address offers to move there.
    local_host: String,
}

async fn session_handler(
    State(state): State<AppState>,
    Extension(authed): Extension<auth::Authed>,
) -> Json<SessionResponse> {
    Json(SessionResponse {
        desktop_name: state.delegate.device_name(),
        desktop_id: state.desktop_id.to_string(),
        device_id: authed.device.id,
        device_name: authed.device.name,
        sync_clipboard: authed.device.sync_clipboard,
        local_host: format!(
            "{}.local",
            crate::mdns::host_label(&state.delegate.device_name(), &state.desktop_id)
        ),
    })
}

async fn index_handler(State(state): State<AppState>) -> Response {
    let page = if state.bearer_allowed() {
        web_ui::PAGE_HTML
    } else {
        // The page could only send its token in the clear and be refused every time.
        web_ui::HTTPS_REQUIRED_HTML
    };
    asset("text/html; charset=utf-8", page)
}

async fn stylesheet_handler() -> Response {
    asset("text/css; charset=utf-8", web_ui::PAGE_CSS)
}

async fn script_handler() -> Response {
    asset("text/javascript; charset=utf-8", web_ui::PAGE_JS)
}

async fn manifest_handler() -> Response {
    asset("application/manifest+json", web_ui::MANIFEST)
}

async fn icon(png: &'static [u8]) -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            // The logo does not change while the app runs; a day spares the phone refetching it.
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        png,
    )
        .into_response()
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            // Revalidate each time: the page must match the server that serves it.
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}
