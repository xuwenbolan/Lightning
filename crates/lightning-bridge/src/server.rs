use crate::mdns::MdnsAdvertiser;
use crate::tls::load_or_generate_tls;
use crate::web_ui::LAN_WEB_HTML;
use async_trait::async_trait;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Multipart, Query, State},
    http::{header, HeaderMap, Method, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as HyperAutoBuilder;
use hyper_util::service::TowerToHyperService;
use lightning_proto::{ClipboardItem, ClipboardKind, TrustedDevice};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tower_http::cors::{Any, CorsLayer};
use tracing::{info, warn};
use uuid::Uuid;

pub const E2EE_CONTENT_TYPE: &str = "application/vnd.lightning.e2ee";
const MAX_CLOCK_SKEW_SECS: i64 = 60;
const NONCE_TTL: Duration = Duration::from_secs(120);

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
    /// Enable native HTTPS (TLS) with persistent self-signed certificate & fingerprint pinning.
    pub enable_tls: bool,
    /// Optional directory to persist `bridge_cert.der` / `bridge_key.der`.
    pub tls_cert_dir: Option<PathBuf>,
    /// Explicitly opt into accepting raw `Authorization: Bearer` over non-TLS HTTP (default: false!).
    /// When false, non-TLS HTTP requests MUST use timestamped keyed-BLAKE3 signed headers.
    pub allow_insecure_http_bearer: bool,
}

impl Default for BridgeStartOptions {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:53318".parse().unwrap(),
            enable_mdns: true,
            enable_tls: true,
            tls_cert_dir: None,
            allow_insecure_http_bearer: false,
        }
    }
}

#[async_trait]
pub trait BridgeDelegate: Send + Sync {
    fn device_name(&self) -> String;
    fn save_dir(&self) -> PathBuf;
    async fn verify_token(&self, token: &str) -> Option<TrustedDevice>;
    async fn find_device_by_id(&self, id: Uuid) -> Option<TrustedDevice>;
    async fn get_latest_clipboard(&self) -> Option<ClipboardItem>;
    async fn on_incoming_clipboard(
        &self,
        device: &TrustedDevice,
        item: ClipboardItem,
    ) -> Result<(), String>;
    async fn on_file_uploaded(
        &self,
        device: &TrustedDevice,
        file_name: String,
        saved_path: PathBuf,
        bytes: u64,
    );
}

#[derive(Default)]
struct NonceReplayCache {
    seen: Mutex<HashMap<String, Instant>>,
}

impl NonceReplayCache {
    /// Returns `true` if nonce is fresh and records it; `false` if replayed.
    fn check_and_insert(&self, device_id: &str, nonce: &str) -> bool {
        let mut map = self.seen.lock().expect("nonce cache lock");
        let now = Instant::now();
        map.retain(|_, exp| *exp > now);
        let key = format!("{device_id}:{nonce}");
        if map.contains_key(&key) {
            return false;
        }
        map.insert(key, now + NONCE_TTL);
        true
    }
}

#[derive(Clone)]
struct AppState {
    delegate: Arc<dyn BridgeDelegate>,
    tls_enabled: bool,
    allow_insecure_http_bearer: bool,
    tls_fingerprint: Option<String>,
    nonces: Arc<NonceReplayCache>,
}

#[derive(Debug, Deserialize)]
struct ClipboardQuery {
    format: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClipboardJsonRequest {
    text: Option<String>,
    image_b64: Option<String>,
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    device_name: String,
    protocol: &'static str,
    tls_enabled: bool,
    tls_fingerprint: Option<String>,
}

#[derive(Debug, Serialize)]
struct UploadResponse {
    saved_files: Vec<UploadedFileInfo>,
}

#[derive(Debug, Serialize)]
struct UploadedFileInfo {
    name: String,
    bytes: u64,
}

pub struct BridgeHandle {
    pub local_addr: SocketAddr,
    pub tls_enabled: bool,
    pub tls_fingerprint: Option<String>,
    pub cert_der: Option<Vec<u8>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    _mdns: Option<MdnsAdvertiser>,
}

impl BridgeHandle {
    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(mdns) = self._mdns.take() {
            mdns.stop();
        }
    }
}

pub fn build_router(
    delegate: Arc<dyn BridgeDelegate>,
    tls_enabled: bool,
    allow_insecure_http_bearer: bool,
    tls_fingerprint: Option<String>,
) -> Router {
    let state = AppState {
        delegate,
        tls_enabled,
        allow_insecure_http_bearer,
        tls_fingerprint,
        nonces: Arc::new(NonceReplayCache::default()),
    };
    Router::new()
        .route("/", get(index_handler))
        .route("/api/v1/health", get(health_handler))
        .route(
            "/api/v1/clipboard",
            get(get_clipboard_handler).post(post_clipboard_handler),
        )
        .route("/api/v1/files", post(upload_files_handler))
        .layer(DefaultBodyLimit::disable())
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .with_state(state)
}

pub async fn start_bridge(
    opts: BridgeStartOptions,
    version: &str,
    delegate: Arc<dyn BridgeDelegate>,
) -> Result<BridgeHandle, BridgeError> {
    let device_name = delegate.device_name();
    let listener = TcpListener::bind(opts.bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let tls_material = if opts.enable_tls {
        let host_label: String = device_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect::<String>()
            .to_lowercase();
        let mut sans = vec!["localhost".into(), "127.0.0.1".into()];
        if !host_label.is_empty() {
            sans.push(format!("{host_label}.local"));
        }
        Some(load_or_generate_tls(opts.tls_cert_dir.as_deref(), sans).map_err(BridgeError::Tls)?)
    } else {
        None
    };

    let tls_fingerprint = tls_material
        .as_ref()
        .map(|m| m.cert_fingerprint_blake3.clone());
    let cert_der = tls_material.as_ref().map(|m| m.cert_der.clone());

    let app = build_router(
        delegate,
        opts.enable_tls,
        opts.allow_insecure_http_bearer,
        tls_fingerprint.clone(),
    );

    let mdns = if opts.enable_mdns {
        Some(MdnsAdvertiser::start(
            &device_name,
            local_addr.port(),
            version,
        ))
    } else {
        None
    };

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    if let Some(material) = tls_material {
        let acceptor = material.acceptor;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((tcp_stream, _peer)) = accepted else {
                            continue;
                        };
                        let acceptor = acceptor.clone();
                        let svc = app.clone();
                        tokio::spawn(async move {
                            let Ok(tls_stream) = acceptor.accept(tcp_stream).await else {
                                return;
                            };
                            let io = TokioIo::new(tls_stream);
                            let hyper_svc = TowerToHyperService::new(svc);
                            let _ = HyperAutoBuilder::new(TokioExecutor::new())
                                .serve_connection(io, hyper_svc)
                                .await;
                        });
                    }
                }
            }
        });
    } else {
        tokio::spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = server.await {
                warn!(%err, "LAN bridge server exited with error");
            }
        });
    }

    info!(
        %local_addr,
        tls = opts.enable_tls,
        "Lightning LAN bridge listening"
    );

    Ok(BridgeHandle {
        local_addr,
        tls_enabled: opts.enable_tls,
        tls_fingerprint,
        cert_der,
        shutdown_tx: Some(shutdown_tx),
        _mdns: mdns,
    })
}

/// Authenticate incoming request using either:
/// 1. Zero-trust signed headers (`X-Lightning-Device`, `X-Lightning-Timestamp`, `X-Lightning-Nonce`,
///    `X-Lightning-Signature` keyed-BLAKE3 over method/path/ts/nonce/body_hash) — safe even over HTTP.
/// 2. `Authorization: Bearer <token>` — permitted ONLY when TLS is enabled, or if the user
///    explicitly opted into `allow_insecure_http_bearer = true`.
async fn authenticate(
    headers: &HeaderMap,
    method: &Method,
    uri: &Uri,
    body_for_sig: &[u8],
    state: &AppState,
) -> Result<(TrustedDevice, Option<[u8; 32]>), StatusCode> {
    // Path A: Zero-trust timestamped keyed-BLAKE3 signed request
    if let (Some(dev_hdr), Some(ts_hdr), Some(nonce_hdr), Some(sig_hdr)) = (
        headers
            .get("x-lightning-device")
            .and_then(|v| v.to_str().ok()),
        headers
            .get("x-lightning-timestamp")
            .and_then(|v| v.to_str().ok()),
        headers
            .get("x-lightning-nonce")
            .and_then(|v| v.to_str().ok()),
        headers
            .get("x-lightning-signature")
            .and_then(|v| v.to_str().ok()),
    ) {
        let dev_id = Uuid::parse_str(dev_hdr.trim()).map_err(|_| StatusCode::UNAUTHORIZED)?;
        let ts: i64 = ts_hdr
            .trim()
            .parse()
            .map_err(|_| StatusCode::UNAUTHORIZED)?;
        let now = Utc::now().timestamp();
        if (now - ts).abs() > MAX_CLOCK_SKEW_SECS {
            warn!("rejected signed bridge request outside clock skew window");
            return Err(StatusCode::UNAUTHORIZED);
        }
        let nonce = nonce_hdr.trim();
        if nonce.is_empty() || nonce.len() > 128 {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let device = state
            .delegate
            .find_device_by_id(dev_id)
            .await
            .ok_or(StatusCode::UNAUTHORIZED)?;
        let key_hex = device
            .bridge_key_hex
            .as_deref()
            .ok_or(StatusCode::UNAUTHORIZED)?;
        let key_vec = hex::decode(key_hex).map_err(|_| StatusCode::UNAUTHORIZED)?;
        let key: [u8; 32] = key_vec.try_into().map_err(|_| StatusCode::UNAUTHORIZED)?;

        let path = uri.path();
        if !lightning_crypto::verify_bridge_request(
            &key,
            method.as_str(),
            path,
            ts,
            nonce,
            body_for_sig,
            sig_hdr.trim(),
        ) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if !state.nonces.check_and_insert(&dev_id.to_string(), nonce) {
            warn!("rejected replayed bridge nonce");
            return Err(StatusCode::UNAUTHORIZED);
        }
        return Ok((device, Some(key)));
    }

    // Path B: Bearer token (strictly requires TLS unless explicitly opted in)
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !state.tls_enabled && !state.allow_insecure_http_bearer {
        warn!("rejected plaintext Bearer token over non-TLS HTTP bridge");
        return Err(StatusCode::UPGRADE_REQUIRED);
    }
    let token = auth
        .strip_prefix("Bearer ")
        .or_else(|| auth.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or(StatusCode::UNAUTHORIZED)?;

    let device = state
        .delegate
        .verify_token(token)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let key = device
        .bridge_key_hex
        .as_deref()
        .and_then(|h| hex::decode(h).ok())
        .and_then(|v| <[u8; 32]>::try_from(v).ok());
    Ok((device, key))
}

async fn index_handler() -> Html<&'static str> {
    Html(LAN_WEB_HTML)
}

async fn health_handler(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        device_name: state.delegate.device_name(),
        protocol: "lightning-bridge/1",
        tls_enabled: state.tls_enabled,
        tls_fingerprint: state.tls_fingerprint.clone(),
    })
}

async fn get_clipboard_handler(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<ClipboardQuery>,
) -> Result<Response, StatusCode> {
    let (device, _) = authenticate(&headers, &method, &uri, b"", &state).await?;
    if !device.sync_clipboard {
        return Err(StatusCode::FORBIDDEN);
    }

    let Some(item) = state.delegate.get_latest_clipboard().await else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };

    if query.format.as_deref() == Some("raw") {
        let text = item.text.unwrap_or_default();
        return Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response());
    }

    Ok(Json(item).into_response())
}

async fn post_clipboard_handler(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, StatusCode> {
    let (device, device_key) = authenticate(&headers, &method, &uri, &body, &state).await?;
    if !device.sync_clipboard {
        return Err(StatusCode::FORBIDDEN);
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/plain");

    // Optional application-layer E2EE decryption (`application/vnd.lightning.e2ee`)
    let (effective_body, inner_is_json) = if content_type.starts_with(E2EE_CONTENT_TYPE) {
        let key = device_key.ok_or(StatusCode::UNAUTHORIZED)?;
        let mut decrypted = Vec::new();
        lightning_crypto::decrypt_stream(body.as_ref(), &mut decrypted, &key)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let is_json = headers
            .get("x-lightning-inner-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/json"));
        (decrypted, is_json)
    } else {
        (body.to_vec(), content_type.starts_with("application/json"))
    };

    let item = if inner_is_json {
        let req: ClipboardJsonRequest =
            serde_json::from_slice(&effective_body).map_err(|_| StatusCode::BAD_REQUEST)?;
        if let Some(img) = req.image_b64 {
            let hash = lightning_crypto::blake3_hex(img.as_bytes());
            ClipboardItem {
                id: Uuid::new_v4(),
                kind: ClipboardKind::ImagePng,
                content_hash: hash,
                text: None,
                size_bytes: img.len() as u64,
                image_b64: Some(img),
                file_name: None,
                source_device_id: device.id.to_string(),
                source_device_name: device.name.clone(),
                pinned: false,
                created_at: Utc::now(),
            }
        } else {
            let text = req.text.unwrap_or_default();
            let hash = lightning_crypto::blake3_hex(text.as_bytes());
            ClipboardItem {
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
            }
        }
    } else {
        let text = String::from_utf8(effective_body).map_err(|_| StatusCode::BAD_REQUEST)?;
        let hash = lightning_crypto::blake3_hex(text.as_bytes());
        ClipboardItem {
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
        }
    };

    state
        .delegate
        .on_incoming_clipboard(&device, item.clone())
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok((StatusCode::OK, Json(item)))
}

async fn upload_files_handler(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<UploadResponse>, StatusCode> {
    // Multipart streaming uploads authenticate via TLS Bearer or header-only signed request
    let (device, _) = authenticate(&headers, &method, &uri, b"", &state).await?;
    let save_dir = state.delegate.save_dir();
    tokio::fs::create_dir_all(&save_dir)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let mut saved_files = Vec::new();

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?
    {
        let raw_name = field
            .file_name()
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("upload-{}.bin", Uuid::new_v4()));
        let safe_name = sanitize_filename(&raw_name);
        let dest_path = unique_dest_path(&save_dir, &safe_name);

        let mut file = tokio::fs::File::create(&dest_path)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let mut total: u64 = 0;

        while let Some(chunk) = field.chunk().await.map_err(|_| StatusCode::BAD_REQUEST)? {
            file.write_all(&chunk)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            total += chunk.len() as u64;
        }
        file.flush()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

        let final_name = dest_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or(safe_name);

        state
            .delegate
            .on_file_uploaded(&device, final_name.clone(), dest_path, total)
            .await;

        saved_files.push(UploadedFileInfo {
            name: final_name,
            bytes: total,
        });
    }

    Ok(Json(UploadResponse { saved_files }))
}

fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .next_back()
        .unwrap_or_else(|| "file.bin".to_string());

    let clean: String = base
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        format!("file-{}.bin", Uuid::new_v4())
    } else {
        clean
    }
}

fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for i in 1..10000 {
        let next = dir.join(format!("{stem} ({i}){ext}"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}-{}{ext}", Uuid::new_v4()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_proto::DevicePlatform;
    use std::sync::Mutex;
    use tempfile::tempdir;

    struct MockDelegate {
        token: String,
        device: TrustedDevice,
        save_dir: PathBuf,
        latest: Mutex<Option<ClipboardItem>>,
        uploaded: Mutex<Vec<(String, u64)>>,
    }

    #[async_trait]
    impl BridgeDelegate for MockDelegate {
        fn device_name(&self) -> String {
            "Win11-Workstation".into()
        }
        fn save_dir(&self) -> PathBuf {
            self.save_dir.clone()
        }
        async fn verify_token(&self, token: &str) -> Option<TrustedDevice> {
            (token == self.token).then(|| self.device.clone())
        }
        async fn find_device_by_id(&self, id: Uuid) -> Option<TrustedDevice> {
            (id == self.device.id).then(|| self.device.clone())
        }
        async fn get_latest_clipboard(&self) -> Option<ClipboardItem> {
            self.latest.lock().unwrap().clone()
        }
        async fn on_incoming_clipboard(
            &self,
            _device: &TrustedDevice,
            item: ClipboardItem,
        ) -> Result<(), String> {
            *self.latest.lock().unwrap() = Some(item);
            Ok(())
        }
        async fn on_file_uploaded(
            &self,
            _device: &TrustedDevice,
            file_name: String,
            _saved_path: PathBuf,
            bytes: u64,
        ) {
            self.uploaded.lock().unwrap().push((file_name, bytes));
        }
    }

    #[tokio::test]
    async fn bridge_rejects_plaintext_bearer_and_enforces_signed_e2ee_and_tls() {
        let dir = tempdir().unwrap();
        let token = lightning_crypto::generate_pairing_token();
        let key = lightning_crypto::derive_device_key(&token);
        let dev_id = Uuid::new_v4();

        let delegate = Arc::new(MockDelegate {
            token: token.clone(),
            device: TrustedDevice {
                id: dev_id,
                name: "iPhone 16 Pro".into(),
                platform: DevicePlatform::Ios,
                iroh_node_id: None,
                bridge_token_hash: Some(lightning_crypto::hash_token(&token)),
                bridge_key_hex: Some(hex::encode(key)),
                auto_accept_files: true,
                sync_clipboard: true,
                last_seen_at: None,
                created_at: Utc::now(),
            },
            save_dir: dir.path().to_path_buf(),
            latest: Mutex::new(None),
            uploaded: Mutex::new(Vec::new()),
        });

        // 1. Non-TLS HTTP mode with default `allow_insecure_http_bearer = false`
        let handle = start_bridge(
            BridgeStartOptions {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                enable_mdns: false,
                enable_tls: false,
                tls_cert_dir: None,
                allow_insecure_http_bearer: false,
            },
            "0.1.0",
            delegate.clone(),
        )
        .await
        .expect("start http bridge");

        let base = format!("http://{}", handle.local_addr);
        let client = reqwest::Client::new();

        // Plaintext Bearer over HTTP MUST be rejected with 426 Upgrade Required!
        let plaintext_bearer = client
            .post(format!("{base}/api/v1/clipboard"))
            .bearer_auth(&token)
            .body("leaked")
            .send()
            .await
            .unwrap();
        assert_eq!(plaintext_bearer.status(), 426);

        // Zero-trust signed + E2EE encrypted clipboard push over HTTP MUST succeed!
        let mut encrypted_body = Vec::new();
        lightning_crypto::encrypt_stream(
            "机密剪贴板内容 🔒".as_bytes(),
            &mut encrypted_body,
            &key,
            lightning_crypto::DEFAULT_CHUNK_SIZE,
        )
        .await
        .unwrap();

        let ts = Utc::now().timestamp();
        let nonce = "nonce-unique-001";
        let sig = lightning_crypto::sign_bridge_request(
            &key,
            "POST",
            "/api/v1/clipboard",
            ts,
            nonce,
            &encrypted_body,
        );

        let e2ee_push = client
            .post(format!("{base}/api/v1/clipboard"))
            .header("content-type", E2EE_CONTENT_TYPE)
            .header("x-lightning-device", dev_id.to_string())
            .header("x-lightning-timestamp", ts.to_string())
            .header("x-lightning-nonce", nonce)
            .header("x-lightning-signature", &sig)
            .body(encrypted_body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(e2ee_push.status(), 200);
        assert_eq!(
            delegate
                .latest
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|c| c.text.as_deref()),
            Some("机密剪贴板内容 🔒")
        );

        // Replaying the EXACT same signed request MUST be rejected with 401!
        let replay = client
            .post(format!("{base}/api/v1/clipboard"))
            .header("content-type", E2EE_CONTENT_TYPE)
            .header("x-lightning-device", dev_id.to_string())
            .header("x-lightning-timestamp", ts.to_string())
            .header("x-lightning-nonce", nonce)
            .header("x-lightning-signature", &sig)
            .body(encrypted_body)
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status(), 401);

        handle.shutdown();

        // 2. HTTPS (TLS) mode with pinned self-signed cert accepts Bearer + multipart upload
        let tls_handle = start_bridge(
            BridgeStartOptions {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                enable_mdns: false,
                enable_tls: true,
                tls_cert_dir: Some(dir.path().join("tls")),
                allow_insecure_http_bearer: false,
            },
            "0.1.0",
            delegate.clone(),
        )
        .await
        .expect("start https bridge");

        assert!(tls_handle.tls_enabled);
        assert!(tls_handle.tls_fingerprint.is_some());
        let cert = reqwest::Certificate::from_der(tls_handle.cert_der.as_ref().unwrap()).unwrap();
        let tls_client = reqwest::Client::builder()
            .add_root_certificate(cert)
            .build()
            .unwrap();

        let https_base = format!("https://127.0.0.1:{}", tls_handle.local_addr.port());
        let pull = tls_client
            .get(format!("{https_base}/api/v1/clipboard?format=raw"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(pull.status(), 200);
        assert_eq!(pull.text().await.unwrap(), "机密剪贴板内容 🔒");

        // Multipart file upload over HTTPS with path traversal filename sanitized
        let boundary = "----LightningTlsBoundary";
        let multipart_body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"../../evil/photo.jpg\"\r\nContent-Type: application/octet-stream\r\n\r\nphoto-bytes-tls\r\n--{boundary}--\r\n"
        );
        let up = tls_client
            .post(format!("{https_base}/api/v1/files"))
            .bearer_auth(&token)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(multipart_body)
            .send()
            .await
            .unwrap();
        assert_eq!(up.status(), 200);
        assert_eq!(
            std::fs::read(dir.path().join("photo.jpg")).unwrap(),
            b"photo-bytes-tls"
        );

        tls_handle.shutdown();
    }
}
