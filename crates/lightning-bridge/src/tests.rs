//! The bridge driven over real localhost sockets, the way a phone or an attacker on the LAN
//! reaches it. Grouped below by what is being held: the listener's limits, authentication
//! before any body, the signed channel, uploads, downloads, and what a stranger can learn.

use crate::signed::{self, SignedRequest, Signer};
use crate::*;
use async_trait::async_trait;
use axum::http::{header, HeaderMap};
use chrono::Utc;
use lightning_proto::{ClipboardItem, ClipboardKind, DevicePlatform, OutboxItem, TrustedDevice};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::{tempdir, TempDir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod page;
mod resumable;

const DESKTOP_NAME: &str = "Win11-Workstation";
const DESKTOP_ID: &str = "q1w2e3r4t5y6u7i8";
const MIB: usize = 1024 * 1024;

// ---------------------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------------------

struct MockDelegate {
    token: String,
    device: Mutex<Option<TrustedDevice>>,
    save_dir: PathBuf,
    latest: Mutex<Option<ClipboardItem>>,
    outbox: Mutex<Vec<OutboxItem>>,
    /// What happened to transfers, in order: "upload a.txt: began", "download a.txt: completed 5".
    log: Arc<Mutex<Vec<String>>>,
    seen: AtomicUsize,
    refuse_connections: AtomicBool,
    /// The pairing code the "desktop" shows, if any. Claiming it spends it.
    pairing_code: Mutex<Option<String>>,
    /// The one-time setup download on offer: its token and the file.
    setup: Mutex<Option<(String, SetupDownload)>>,
    claims: Mutex<Vec<PairingClaim>>,
    /// The devices a relink code was asked for (`/api/v1/session/relink`), in order.
    relinks: Mutex<Vec<Uuid>>,
    lan: Mutex<Vec<IpAddr>>,
    /// The cancel signal of every session begun, by label (the latest one for a label).
    cancels: Mutex<std::collections::HashMap<String, CancellationToken>>,
}

impl MockDelegate {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn session(&self, label: String) -> Box<dyn TransferSession> {
        self.log.lock().unwrap().push(format!("{label}: began"));
        let cancel = CancellationToken::new();
        self.cancels
            .lock()
            .unwrap()
            .insert(label.clone(), cancel.clone());
        Box::new(MockSession {
            label,
            log: self.log.clone(),
            ended: false,
            cancel,
        })
    }

    /// The user presses Stop on the desktop for the transfer `label` ("upload a.txt").
    fn cancel(&self, label: &str) {
        self.cancels.lock().unwrap()[label].cancel();
    }

    /// Wait until the log holds `entry` (transfers end on the server's schedule, not ours).
    async fn wait_for(&self, entry: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.log().iter().any(|line| line == entry) {
            assert!(
                Instant::now() < deadline,
                "never saw {entry:?}; log: {:?}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

struct MockSession {
    label: String,
    log: Arc<Mutex<Vec<String>>>,
    ended: bool,
    cancel: CancellationToken,
}

impl TransferSession for MockSession {
    fn cancel_signal(&self) -> CancellationToken {
        self.cancel.clone()
    }

    fn complete(mut self: Box<Self>, bytes: u64, saved_path: Option<PathBuf>) {
        self.ended = true;
        let saved = saved_path
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .map(|name| format!(" as {name}"))
            .unwrap_or_default();
        self.log
            .lock()
            .unwrap()
            .push(format!("{}: completed {bytes}{saved}", self.label));
    }

    fn fail(mut self: Box<Self>, error: std::io::Error) {
        self.ended = true;
        self.log
            .lock()
            .unwrap()
            .push(format!("{}: failed {:?}", self.label, error.kind()));
    }
}

impl Drop for MockSession {
    fn drop(&mut self) {
        if !self.ended {
            // As the application does: dropped after a cancel is cancelled.
            let how = if self.cancel.is_cancelled() {
                "cancelled"
            } else {
                "interrupted"
            };
            self.log
                .lock()
                .unwrap()
                .push(format!("{}: {how}", self.label));
        }
    }
}

#[async_trait]
impl BridgeDelegate for MockDelegate {
    fn device_name(&self) -> String {
        DESKTOP_NAME.into()
    }
    fn save_dir(&self) -> PathBuf {
        self.save_dir.clone()
    }
    fn accepts_connections_on(&self, local: IpAddr) -> bool {
        local.is_loopback() && !self.refuse_connections.load(Ordering::SeqCst)
    }
    fn lan_addresses(&self) -> Vec<IpAddr> {
        self.lan.lock().unwrap().clone()
    }
    fn pairing_open(&self) -> bool {
        self.pairing_code.lock().unwrap().is_some()
    }
    fn setup_downloads_open(&self) -> bool {
        self.setup.lock().unwrap().is_some()
    }
    fn redeem_setup_download(&self, token: &str) -> Option<SetupDownload> {
        let mut setup = self.setup.lock().unwrap();
        match setup.as_ref() {
            // Spent by its first use; the guide stays open.
            Some((offered, _)) if offered == token => {
                let file = setup.as_ref().unwrap().1.clone();
                *setup = Some((String::new(), file.clone()));
                Some(file)
            }
            _ => None,
        }
    }
    async fn claim_pairing(&self, claim: PairingClaim) -> Result<ClaimedPairing, ClaimRefused> {
        self.claims.lock().unwrap().push(claim.clone());
        let mut code = self.pairing_code.lock().unwrap();
        if code.as_deref() != Some(claim.code.as_str()) {
            return Err(ClaimRefused::Invalid);
        }
        *code = None;
        let device = self.device.lock().unwrap().clone().unwrap();
        Ok(ClaimedPairing {
            device,
            token: self.token.clone(),
            device_key_hex: "00".repeat(32),
            relinked: false,
        })
    }
    async fn relink_code(&self, device: &TrustedDevice) -> Option<String> {
        self.relinks.lock().unwrap().push(device.id);
        Some("relink-code".into())
    }
    async fn verify_token(&self, token: &str) -> Option<TrustedDevice> {
        let device = self.device.lock().unwrap().clone()?;
        (token == self.token).then_some(device)
    }
    async fn find_device_by_id(&self, id: Uuid) -> Option<TrustedDevice> {
        self.device.lock().unwrap().clone().filter(|d| d.id == id)
    }
    async fn device_seen(&self, device: &TrustedDevice) -> Option<TrustedDevice> {
        self.seen.fetch_add(1, Ordering::SeqCst);
        self.find_device_by_id(device.id).await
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
    fn begin_upload(&self, _device: &TrustedDevice, file_name: &str) -> Box<dyn TransferSession> {
        self.session(format!("upload {file_name}"))
    }
    async fn list_outbox(&self, device: &TrustedDevice) -> Vec<OutboxItem> {
        self.outbox
            .lock()
            .unwrap()
            .iter()
            .filter(|i| i.target_device_id == device.id)
            .cloned()
            .collect()
    }
    fn begin_outbox_download(
        &self,
        _device: &TrustedDevice,
        item: &OutboxItem,
    ) -> Box<dyn TransferSession> {
        self.session(format!("download {}", item.name))
    }
    async fn dismiss_outbox_item(&self, device: &TrustedDevice, id: Uuid) -> bool {
        let mut outbox = self.outbox.lock().unwrap();
        let before = outbox.len();
        outbox.retain(|i| !(i.id == id && i.target_device_id == device.id));
        outbox.len() != before
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// HTTPS, bearer tokens accepted: the default.
    Tls,
    /// Plain HTTP with the explicit opt-in for bearer tokens. Used wherever a test speaks raw
    /// HTTP over a socket; the listener and the handlers are the same as under TLS.
    PlainWithBearer,
    /// Plain HTTP without the opt-in: only the signed channel works.
    PlainSignedOnly,
}

struct Fixture {
    dir: TempDir,
    delegate: Arc<MockDelegate>,
    handle: Option<BridgeHandle>,
    addr: SocketAddr,
    base: String,
    client: reqwest::Client,
    token: String,
    device_key: [u8; 32],
    device_id: Uuid,
}

/// Timeouts short enough to wait out in a test.
fn quick_limits() -> BridgeLimits {
    let short = Duration::from_millis(300);
    BridgeLimits {
        handshake_timeout: short,
        header_read_timeout: short,
        body_read_timeout: short,
        transfer_idle_timeout: short,
        shutdown_grace: Duration::from_millis(200),
        ..BridgeLimits::default()
    }
}

impl Fixture {
    async fn start(mode: Mode) -> Self {
        Self::start_with(mode, BridgeLimits::default()).await
    }

    async fn start_with(mode: Mode, limits: BridgeLimits) -> Self {
        let dir = tempdir().unwrap();
        let token = lightning_crypto::generate_pairing_token();
        let device_key = lightning_crypto::derive_device_key(&token);
        let device = TrustedDevice {
            id: Uuid::new_v4(),
            name: "Realme Neo8".into(),
            platform: DevicePlatform::Android,
            iroh_node_id: None,
            bridge_token_hash: Some(lightning_crypto::hash_token(&token)),
            bridge_key_hex: Some(hex::encode(device_key)),
            auto_accept_files: true,
            sync_clipboard: true,
            last_seen_at: None,
            created_at: Utc::now(),
        };
        let device_id = device.id;
        let delegate = Arc::new(MockDelegate {
            token: token.clone(),
            device: Mutex::new(Some(device)),
            save_dir: dir.path().join("saved"),
            latest: Mutex::new(None),
            outbox: Mutex::new(Vec::new()),
            log: Arc::default(),
            seen: AtomicUsize::new(0),
            refuse_connections: AtomicBool::new(false),
            pairing_code: Mutex::new(None),
            setup: Mutex::new(None),
            claims: Mutex::default(),
            relinks: Mutex::default(),
            lan: Mutex::default(),
            cancels: Mutex::default(),
        });
        let (handle, addr, base, client) =
            Self::serve(&delegate, mode, limits, &dir.path().join("tls")).await;
        Self {
            dir,
            delegate,
            handle: Some(handle),
            addr,
            base,
            client,
            token,
            device_key,
            device_id,
        }
    }

    async fn serve(
        delegate: &Arc<MockDelegate>,
        mode: Mode,
        limits: BridgeLimits,
        tls_dir: &Path,
    ) -> (BridgeHandle, SocketAddr, String, reqwest::Client) {
        let handle = start_bridge(
            BridgeStartOptions {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                enable_mdns: false,
                enable_tls: mode == Mode::Tls,
                tls_cert_dir: Some(tls_dir.to_path_buf()),
                desktop_id: DESKTOP_ID.into(),
                allow_insecure_http_bearer: mode == Mode::PlainWithBearer,
                limits,
            },
            delegate.clone(),
        )
        .await
        .expect("bridge starts");
        let addr = handle.local_addr;
        // No pooled connections: the tests' short idle timeouts would close them under
        // the client.
        // reqwest has no crypto provider of its own (`rustls-no-provider`); a plain-HTTP
        // bridge never installs one, and which test ran first must not matter.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut client = reqwest::Client::builder().pool_max_idle_per_host(0);
        // By address (no SNI): the self-signed certificate, trusted as itself.
        let base = match &handle.certificate_der() {
            Some(cert) => {
                client = client.add_root_certificate(reqwest::Certificate::from_der(cert).unwrap());
                format!("https://127.0.0.1:{}", addr.port())
            }
            None => format!("http://127.0.0.1:{}", addr.port()),
        };
        (handle, addr, base, client.build().unwrap())
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.get(self.url(path)).bearer_auth(&self.token)
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.post(self.url(path)).bearer_auth(&self.token)
    }

    /// A request without credentials.
    async fn anonymous(&self, path: &str) -> reqwest::Response {
        self.client.get(self.url(path)).send().await.unwrap()
    }

    async fn signer(&self) -> Signer {
        Signer::new(&self.device_key, self.device_id, self.epoch().await)
    }

    async fn epoch(&self) -> String {
        let health: serde_json::Value =
            self.anonymous("/api/v1/health").await.json().await.unwrap();
        health["epoch"].as_str().unwrap().to_owned()
    }

    /// Send a request built by a [`Signer`].
    async fn send_signed(
        &self,
        method: &str,
        path: &str,
        request: &SignedRequest,
    ) -> reqwest::Response {
        self.signed_builder(method, path, request)
            .send()
            .await
            .unwrap()
    }

    fn signed_builder(
        &self,
        method: &str,
        path: &str,
        request: &SignedRequest,
    ) -> reqwest::RequestBuilder {
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut builder = self.client.request(method, self.url(path));
        for (name, value) in &request.headers {
            builder = builder.header(*name, value);
        }
        builder.body(request.body.clone())
    }

    /// Queue a file for the phone and return the item.
    fn queue(&self, name: &str, contents: &[u8]) -> OutboxItem {
        let path = self.dir.path().join(format!("source-{}", Uuid::new_v4()));
        std::fs::write(&path, contents).unwrap();
        self.queue_path(name, path)
    }

    fn queue_path(&self, name: &str, path: PathBuf) -> OutboxItem {
        let item = OutboxItem {
            id: Uuid::new_v4(),
            target_device_id: self.device_id,
            name: name.into(),
            size_bytes: std::fs::metadata(&path).unwrap().len(),
            path,
            is_temp_archive: false,
            downloads: 0,
            last_downloaded_at: None,
            created_at: Utc::now(),
        };
        self.delegate.outbox.lock().unwrap().push(item.clone());
        item
    }

    /// A download link for `item`, as a path with its `?t=`.
    async fn link(&self, item: &OutboxItem) -> String {
        let response = self
            .post(&format!("/api/v1/outbox/{}/link", item.id))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let link: serde_json::Value = response.json().await.unwrap();
        link["url"].as_str().unwrap().to_owned()
    }

    async fn upload(&self, parts: &[(Option<&str>, &[u8])]) -> reqwest::Response {
        self.post("/api/v1/files")
            .header("content-type", multipart_type())
            .body(multipart_body(parts))
            .send()
            .await
            .unwrap()
    }

    fn saved_files(&self) -> Vec<String> {
        saved_in(&self.delegate.save_dir)
    }

    async fn shutdown(mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown().await;
        }
    }
}

fn saved_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A file of `len` zero bytes with a marker at each end, without writing `len` bytes.
fn big_file(dir: &Path, len: u64) -> PathBuf {
    use std::io::{Seek, SeekFrom, Write};
    let path = dir.join(format!("big-{}", Uuid::new_v4()));
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(b"HEAD").unwrap();
    file.set_len(len).unwrap();
    file.seek(SeekFrom::Start(len - 4)).unwrap();
    file.write_all(b"TAIL").unwrap();
    path
}

const BOUNDARY: &str = "----LightningTestBoundary";

fn multipart_type() -> String {
    format!("multipart/form-data; boundary={BOUNDARY}")
}

/// A multipart body: `Some(name)` is a file, `None` a plain form field.
fn multipart_body(parts: &[(Option<&str>, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (file_name, contents) in parts {
        body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        match file_name {
            Some(name) => body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
                     Content-Type: application/octet-stream\r\n\r\n"
                )
                .as_bytes(),
            ),
            None => {
                body.extend_from_slice(b"Content-Disposition: form-data; name=\"note\"\r\n\r\n")
            }
        }
        body.extend_from_slice(contents);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

/// The head of a raw upload request for a body of `len` bytes.
fn upload_head(fx: &Fixture, len: usize) -> String {
    format!(
        "POST /api/v1/files HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\
         Content-Type: {}\r\nContent-Length: {len}\r\n\r\n",
        fx.addr,
        fx.token,
        multipart_type()
    )
}

/// Read until the peer closes or resets, or `limit` passes. Returns what arrived and whether
/// the connection ended.
async fn read_until_closed(stream: &mut TcpStream, limit: Duration) -> (Vec<u8>, bool) {
    let mut received = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        match tokio::time::timeout_at(deadline, stream.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return (received, true),
            Ok(Ok(n)) => received.extend_from_slice(&buf[..n]),
            Err(_) => return (received, false),
        }
    }
}

/// Read one response head (through the blank line) from a raw connection.
async fn read_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    let read = async {
        while !head.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte).await {
                Ok(1) => head.push(byte[0]),
                _ => break,
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("a response head arrives");
    String::from_utf8_lossy(&head).into_owned()
}

/// Send `request` on a fresh connection and return the whole response, read until the server
/// closes (so the request asks for `Connection: close`).
async fn exchange(addr: SocketAddr, request: impl AsRef<[u8]>) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_ref()).await.unwrap();
    let (response, closed) = read_until_closed(&mut stream, Duration::from_secs(5)).await;
    assert!(closed, "the server closes the connection");
    String::from_utf8_lossy(&response).into_owned()
}

fn status_of(response: &str) -> &str {
    response.lines().next().unwrap_or_default()
}

/// Whether the peer has closed or reset `stream`, without waiting.
fn is_closed(stream: &TcpStream) -> bool {
    let mut buf = [0u8; 16];
    match stream.try_read(&mut buf) {
        Ok(0) => true,
        Ok(_) => false,
        Err(err) => err.kind() != std::io::ErrorKind::WouldBlock,
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn text_item(text: &str) -> ClipboardItem {
    ClipboardItem {
        id: Uuid::new_v4(),
        kind: ClipboardKind::Text,
        content_hash: lightning_crypto::blake3_hex(text.as_bytes()),
        text: Some(text.into()),
        image_b64: None,
        file_name: None,
        size_bytes: text.len() as u64,
        source_device_id: "desktop".into(),
        source_device_name: DESKTOP_NAME.into(),
        pinned: false,
        created_at: Utc::now(),
    }
}

/// A correctly signed request whose body goes out as it is, not sealed.
async fn signed_unsealed(
    fx: &Fixture,
    signer: &Signer,
    path: &str,
    content_type: &str,
    body: &[u8],
) -> SignedRequest {
    let epoch = fx.epoch().await;
    let timestamp = Utc::now().timestamp();
    let nonce = lightning_crypto::generate_pairing_token();
    let hash = signed::body_hash(body);
    let signature = signed::RequestToSign {
        epoch: &epoch,
        method: "POST",
        path,
        query: "",
        timestamp,
        nonce: &nonce,
        content_type,
        inner_type: "",
        body_hash: &hash,
    }
    .sign(signer.keys());
    SignedRequest {
        headers: vec![
            (signed::DEVICE_HEADER, fx.device_id.to_string()),
            (signed::TIMESTAMP_HEADER, timestamp.to_string()),
            (signed::NONCE_HEADER, nonce),
            ("content-type", content_type.to_owned()),
            (signed::BODY_HASH_HEADER, hash),
            (signed::SIGNATURE_HEADER, signature.clone()),
        ],
        body: body.to_vec(),
        signature,
    }
}

/// Status, headers and body of a response, for [`Signer::open_response`].
async fn parts_of(response: reqwest::Response) -> (u16, HeaderMap, Vec<u8>) {
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = response.bytes().await.unwrap().to_vec();
    (status, headers, body)
}

// ---------------------------------------------------------------------------------------
// The default mode end to end
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn https_with_the_pinned_certificate_carries_clipboard_and_files() {
    let fx = Fixture::start(Mode::Tls).await;
    let handle = fx.handle.as_ref().unwrap();
    assert!(handle.tls_enabled && handle.web_page_enabled);
    assert!(handle.tls_fingerprint.is_some() && !handle.tls_certificate_replaced);

    let push = fx
        .post("/api/v1/clipboard")
        .header("content-type", "text/plain; charset=utf-8")
        .body("机密剪贴板内容 🔒")
        .send()
        .await
        .unwrap();
    assert_eq!(push.status(), 200);
    let pull = fx.get("/api/v1/clipboard?format=raw").send().await.unwrap();
    assert_eq!(pull.status(), 200);
    assert_eq!(pull.text().await.unwrap(), "机密剪贴板内容 🔒");

    let upload = fx
        .upload(&[(Some("../../evil/photo.jpg"), b"photo-bytes-tls")])
        .await;
    assert_eq!(upload.status(), 200);
    assert_eq!(
        std::fs::read(fx.delegate.save_dir.join("photo.jpg")).unwrap(),
        b"photo-bytes-tls"
    );
    assert_eq!(fx.saved_files(), ["photo.jpg"]);

    // Without the token, or with a wrong one, nothing.
    assert_eq!(fx.anonymous("/api/v1/outbox").await.status(), 401);
    let wrong = fx
        .client
        .get(fx.url("/api/v1/outbox"))
        .bearer_auth("not-the-token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    fx.shutdown().await;
}

// ---------------------------------------------------------------------------------------
// SB-01: nothing is read for a caller that has not authenticated, and bodies are bounded
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_request_is_refused_from_its_head_before_any_body_arrives() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let attempts = [
        ("/api/v1/clipboard", String::new()),
        (
            "/api/v1/clipboard",
            "Authorization: Bearer wrong\r\n".into(),
        ),
        ("/api/v1/files", String::new()),
        (
            "/api/v1/clipboard",
            format!(
                "X-Lightning-Device: {}\r\nX-Lightning-Timestamp: {}\r\n\
                 X-Lightning-Nonce: n\r\nX-Lightning-Signature: {}\r\n",
                fx.device_id,
                Utc::now().timestamp(),
                "0".repeat(64)
            ),
        ),
    ];
    for (path, credentials) in attempts {
        let mut stream = TcpStream::connect(fx.addr).await.unwrap();
        // A gigabyte is announced; one kilobyte is all the server could possibly have read
        // when it answers.
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\n{credentials}Content-Type: text/plain\r\n\
             Content-Length: 1073741824\r\n\r\n",
            fx.addr
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&[b'a'; 1024]).await.unwrap();

        let started = Instant::now();
        let response = read_head(&mut stream).await;
        assert_eq!(status_of(&response), "HTTP/1.1 401 Unauthorized", "{path}");
        assert!(started.elapsed() < Duration::from_secs(2));

        // And the server does not wait for the rest: the connection is closed, however
        // slowly the body would have trickled in.
        let (_, closed) = read_until_closed(&mut stream, Duration::from_secs(3)).await;
        assert!(
            closed,
            "{path}: the connection is not kept for the unread body"
        );
    }
    assert!(fx.delegate.latest.lock().unwrap().is_none());
    assert!(fx.saved_files().is_empty());
    fx.shutdown().await;
}

#[tokio::test]
async fn clipboard_pushes_are_bounded_after_authentication_too() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;

    // Announced as larger than any clipboard body may be: refused without reading it.
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    let head = format!(
        "POST /api/v1/clipboard HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\
         Content-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
        fx.addr,
        fx.token,
        MAX_CLIPBOARD_BODY_BYTES + 1
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let response = read_head(&mut stream).await;
    assert_eq!(status_of(&response), "HTTP/1.1 413 Payload Too Large");

    // Text has the same bound as between desktops: one byte over is refused, the bound
    // itself is fine.
    let over = fx
        .post("/api/v1/clipboard")
        .body("a".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1))
        .send()
        .await
        .unwrap();
    assert_eq!(over.status(), 413);
    assert_eq!(
        over.json::<serde_json::Value>().await.unwrap()["error"],
        "too_large"
    );
    assert!(fx.delegate.latest.lock().unwrap().is_none());

    let at_limit = fx
        .post("/api/v1/clipboard")
        .body("a".repeat(MAX_CLIPBOARD_TEXT_BYTES))
        .send()
        .await
        .unwrap();
    assert_eq!(at_limit.status(), 200);
    fx.shutdown().await;
}

#[tokio::test]
async fn a_body_that_trickles_in_is_cut_off() {
    let fx = Fixture::start_with(Mode::PlainWithBearer, quick_limits()).await;
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    let head = format!(
        "POST /api/v1/clipboard HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\
         Content-Type: text/plain\r\nContent-Length: 100\r\n\r\n",
        fx.addr, fx.token
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(b"ten bytes.").await.unwrap();

    let started = Instant::now();
    let response = read_head(&mut stream).await;
    assert_eq!(status_of(&response), "HTTP/1.1 408 Request Timeout");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(fx.delegate.latest.lock().unwrap().is_none());
    fx.shutdown().await;
}

// ---------------------------------------------------------------------------------------
// SB-04: the listener
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_idle_connections_is_bounded_and_reaped() {
    for mode in [Mode::Tls, Mode::PlainWithBearer] {
        let limits = BridgeLimits {
            max_connections: 8,
            max_connections_per_ip: 6,
            ..quick_limits()
        };
        let fx = Fixture::start_with(mode, limits).await;

        // Forty connections that never say a word: no TLS hello, no request.
        let mut flood = Vec::new();
        for _ in 0..40 {
            flood.push(TcpStream::connect(fx.addr).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let held = flood.iter().filter(|s| !is_closed(s)).count();
        assert!(held <= 6, "{held} idle connections held, the limit is 6");

        // The ones that were let in do not stay either.
        let started = Instant::now();
        while flood.iter().any(|s| !is_closed(s)) {
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "idle connections are still open"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // And the bridge still answers.
        assert_eq!(fx.anonymous("/api/v1/health").await.status(), 200);
        fx.shutdown().await;
    }
}

#[tokio::test]
async fn a_stalled_request_head_and_an_idle_keep_alive_connection_are_closed() {
    let fx = Fixture::start_with(Mode::PlainWithBearer, quick_limits()).await;

    // A request line that never ends.
    let mut slow = TcpStream::connect(fx.addr).await.unwrap();
    slow.write_all(b"GET /api/v1/health HT").await.unwrap();
    let (_, closed) = read_until_closed(&mut slow, Duration::from_secs(3)).await;
    assert!(
        closed,
        "a request head that never completes is not waited for"
    );

    // A connection that made one request and then sits there.
    let mut idle = TcpStream::connect(fx.addr).await.unwrap();
    idle.write_all(format!("GET /api/v1/health HTTP/1.1\r\nHost: {}\r\n\r\n", fx.addr).as_bytes())
        .await
        .unwrap();
    let head = read_head(&mut idle).await;
    assert_eq!(status_of(&head), "HTTP/1.1 200 OK");
    assert!(!head.to_ascii_lowercase().contains("connection: close"));
    let (_, closed) = read_until_closed(&mut idle, Duration::from_secs(3)).await;
    assert!(closed, "an idle keep-alive connection is reaped");
    fx.shutdown().await;
}

#[tokio::test]
async fn a_download_nobody_reads_is_cut_off() {
    let fx = Fixture::start_with(Mode::PlainWithBearer, quick_limits()).await;
    let len = 64 * MIB as u64;
    let item = fx.queue_path("video.mp4", big_file(fx.dir.path(), len));

    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    let request = format!(
        "GET /api/v1/outbox/{}/download HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\r\n",
        item.id, fx.addr, fx.token
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    // Take the head and then stop reading, like a phone that left the Wi-Fi without a FIN.
    let head = read_head(&mut stream).await;
    assert_eq!(status_of(&head), "HTTP/1.1 200 OK");

    fx.delegate
        .wait_for("download video.mp4: interrupted")
        .await;
    // What was already in the socket buffers is all there is: the server gave up.
    let (received, closed) = read_until_closed(&mut stream, Duration::from_secs(5)).await;
    assert!(closed);
    assert!((received.len() as u64) < len);
    assert!(!fx.delegate.log().iter().any(|l| l.contains("completed")));
    fx.shutdown().await;
}

#[tokio::test]
async fn shutdown_ends_connections_and_cleans_up_an_upload_in_flight() {
    let limits = BridgeLimits {
        shutdown_grace: Duration::from_millis(200),
        ..BridgeLimits::default()
    };
    let fx = Fixture::start_with(Mode::PlainWithBearer, limits).await;
    let addr = fx.addr;

    // An idle keep-alive connection ...
    let mut idle = TcpStream::connect(addr).await.unwrap();
    idle.write_all(format!("GET /api/v1/health HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(status_of(&read_head(&mut idle).await), "HTTP/1.1 200 OK");

    // ... and an upload that is half way through.
    let body = multipart_body(&[(Some("big.bin"), &vec![7u8; 256 * 1024])]);
    let mut upload = TcpStream::connect(addr).await.unwrap();
    upload
        .write_all(upload_head(&fx, body.len()).as_bytes())
        .await
        .unwrap();
    upload.write_all(&body[..body.len() / 2]).await.unwrap();
    fx.delegate.wait_for("upload big.bin: began").await;

    let delegate = fx.delegate.clone();
    // The upload's temporary file appears a moment after the upload is announced.
    let appeared = Instant::now();
    while saved_in(&delegate.save_dir).len() != 1 {
        assert!(appeared.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let started = Instant::now();
    fx.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown does not wait for a transfer that will not finish"
    );

    for stream in [&mut idle, &mut upload] {
        let (_, closed) = read_until_closed(stream, Duration::from_secs(2)).await;
        assert!(closed, "connections do not outlive the bridge");
    }
    assert!(delegate
        .log()
        .contains(&"upload big.bin: interrupted".to_owned()));
    assert!(
        saved_in(&delegate.save_dir).is_empty(),
        "nothing of the unfinished upload is left"
    );
    assert!(
        TcpStream::connect(addr).await.is_err(),
        "the port is closed"
    );
}

// ---------------------------------------------------------------------------------------
// SB-13: Host, Origin, headers
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn requests_for_another_host_name_are_refused() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let request = |host: Option<&str>| {
        let host = host.map(|h| format!("Host: {h}\r\n")).unwrap_or_default();
        format!("GET /api/v1/health HTTP/1.1\r\n{host}Connection: close\r\n\r\n")
    };

    // A page on attacker-rebind.example whose name now resolves to this machine.
    for rebound in [
        Some("attacker-rebind.example:53318"),
        Some("attacker-rebind.example"),
        Some("192.168.1.2.attacker.example"),
        None,
    ] {
        let response = exchange(fx.addr, request(rebound)).await;
        assert_eq!(
            status_of(&response),
            "HTTP/1.1 421 Misdirected Request",
            "{rebound:?}"
        );
        assert!(!response.contains("epoch"));
    }
    // The page itself is not served to such a name either.
    let page = exchange(
        fx.addr,
        "GET / HTTP/1.1\r\nHost: attacker-rebind.example\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status_of(&page), "HTTP/1.1 421 Misdirected Request");
    // Nor does a valid token help a page that reached the bridge under a foreign name.
    let with_token = exchange(
        fx.addr,
        format!(
            "GET /api/v1/outbox HTTP/1.1\r\nHost: attacker-rebind.example\r\n\
             Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
            fx.token
        ),
    )
    .await;
    assert_eq!(status_of(&with_token), "HTTP/1.1 421 Misdirected Request");

    for ours in [
        fx.addr.to_string(),
        "127.0.0.1".into(),
        "localhost:53318".into(),
        "win11-workstation.local:53318".into(),
        "192.168.1.23:53318".into(),
    ] {
        let response = exchange(fx.addr, request(Some(&ours))).await;
        assert_eq!(status_of(&response), "HTTP/1.1 200 OK", "{ours}");
    }
    fx.shutdown().await;
}

#[tokio::test]
async fn there_is_no_cors_and_other_origins_cannot_use_the_api() {
    let fx = Fixture::start(Mode::Tls).await;
    let host = format!("127.0.0.1:{}", fx.addr.port());
    let evil = "https://evil.example";

    // A preflight, as a browser sends before a cross-origin request with an Authorization
    // header. No header in the answer permits anything.
    let preflight = fx
        .client
        .request(reqwest::Method::OPTIONS, fx.url("/api/v1/clipboard"))
        .header("origin", evil)
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", "authorization")
        .send()
        .await
        .unwrap();
    assert!(!preflight.status().is_success());
    let from_evil = |path: &str| fx.client.get(fx.url(path)).header("origin", evil);
    for response in [
        preflight,
        from_evil("/api/v1/health").send().await.unwrap(),
        from_evil("/api/v1/clipboard")
            .bearer_auth(&fx.token)
            .send()
            .await
            .unwrap(),
        from_evil("/").send().await.unwrap(),
    ] {
        assert!(response
            .headers()
            .keys()
            .all(|name| !name.as_str().starts_with("access-control-")));
    }

    // Even with a stolen token, a request scripted from another origin is turned away.
    let cross = fx
        .post("/api/v1/clipboard")
        .header("origin", evil)
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), 403);
    assert!(fx.delegate.latest.lock().unwrap().is_none());
    assert_eq!(
        from_evil("/api/v1/health").send().await.unwrap().status(),
        403
    );

    // The page's own requests carry its own origin and pass.
    let same = fx
        .post("/api/v1/clipboard")
        .header("origin", format!("https://{host}"))
        .body("from the page")
        .send()
        .await
        .unwrap();
    assert_eq!(same.status(), 200);
    fx.shutdown().await;
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
    let fx = Fixture::start(Mode::Tls).await;
    let item = fx.queue("a.txt", b"hello");
    let responses = [
        fx.anonymous("/").await,
        fx.anonymous("/app.js").await,
        fx.anonymous("/api/v1/health").await,
        fx.anonymous("/api/v1/outbox").await,
        fx.get("/api/v1/outbox").send().await.unwrap(),
        fx.get(&format!("/api/v1/outbox/{}/download", item.id))
            .send()
            .await
            .unwrap(),
        fx.anonymous("/no/such/path").await,
    ];
    for response in &responses {
        let headers = response.headers();
        let path = response.url().path().to_owned();
        assert_eq!(headers["x-content-type-options"], "nosniff", "{path}");
        assert_eq!(headers["x-frame-options"], "DENY", "{path}");
        assert_eq!(headers["referrer-policy"], "no-referrer", "{path}");
        let csp = headers["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'none'"));
        assert!(csp.contains("script-src 'self'") && !csp.contains("unsafe-inline"));
        let cache = headers["cache-control"].to_str().unwrap();
        if path.starts_with("/api/") {
            assert_eq!(cache, "no-store", "{path}");
        } else {
            assert!(cache == "no-cache" || cache == "no-store", "{path}");
        }
    }

    // The page is three same-origin files and nothing inline.
    let [page, script, ..] = responses;
    assert_eq!(
        page.headers()[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    let page = page.text().await.unwrap();
    assert!(page.contains(r#"<script src="/app.js"></script>"#));
    assert_eq!(
        script.headers()[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    let css = fx.anonymous("/app.css").await;
    assert_eq!(
        css.headers()[header::CONTENT_TYPE],
        "text/css; charset=utf-8"
    );
    fx.shutdown().await;
}

// ---------------------------------------------------------------------------------------
// SB-14: what a stranger on the network learns
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn nothing_about_the_desktop_is_told_before_authentication() {
    let fx = Fixture::start(Mode::Tls).await;
    let health: serde_json::Value = fx.anonymous("/api/v1/health").await.json().await.unwrap();
    let mut fields: Vec<&str> = health
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(fields, ["epoch", "protocol", "status"]);

    for path in [
        "/",
        "/app.js",
        "/app.css",
        "/api/v1/health",
        "/api/v1/session",
    ] {
        let body = fx.anonymous(path).await.text().await.unwrap();
        assert!(!body.contains(DESKTOP_NAME), "{path} names the desktop");
        assert!(
            !body.contains(env!("CARGO_PKG_VERSION")),
            "{path} tells the version"
        );
    }

    // A paired phone is told the name.
    let session: serde_json::Value = fx
        .get("/api/v1/session")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["desktop_name"], DESKTOP_NAME);
    assert_eq!(session["device_name"], "Realme Neo8");
    assert_eq!(session["sync_clipboard"], true);
    fx.shutdown().await;
}

#[tokio::test]
async fn connections_that_arrive_outside_the_lan_are_dropped_unanswered() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    // The application says the address this connection arrived on is not the user's network.
    fx.delegate.refuse_connections.store(true, Ordering::SeqCst);
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    let _ = stream
        .write_all(format!("GET /api/v1/health HTTP/1.1\r\nHost: {}\r\n\r\n", fx.addr).as_bytes())
        .await;
    let (received, closed) = read_until_closed(&mut stream, Duration::from_secs(3)).await;
    assert!(closed && received.is_empty(), "not a byte is answered");

    fx.delegate
        .refuse_connections
        .store(false, Ordering::SeqCst);
    assert_eq!(fx.anonymous("/api/v1/health").await.status(), 200);
    fx.shutdown().await;
}

// ---------------------------------------------------------------------------------------
// SB-05 / SD-18 / SB-10: plain HTTP and the signed channel
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn plain_http_takes_no_bearer_credential_and_serves_no_page_that_would_send_one() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    assert!(!fx.handle.as_ref().unwrap().web_page_enabled);
    let item = fx.queue("a.txt", b"hello");

    for response in [
        fx.post("/api/v1/clipboard")
            .body("leaked")
            .send()
            .await
            .unwrap(),
        fx.get("/api/v1/clipboard").send().await.unwrap(),
        fx.get("/api/v1/outbox").send().await.unwrap(),
        fx.get("/api/v1/session").send().await.unwrap(),
        fx.upload(&[(Some("a.txt"), b"x")]).await,
        // A download link is a bearer credential as well.
        fx.anonymous(&format!("/api/v1/outbox/{}/download?t=anything", item.id))
            .await,
    ] {
        assert_eq!(response.status(), 426);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["error"],
            "tls_required"
        );
    }
    assert!(fx.delegate.latest.lock().unwrap().is_none());
    assert!(fx.saved_files().is_empty());

    // The page that is served explains itself and runs no script: it cannot send a token.
    let page = fx.anonymous("/").await.text().await.unwrap();
    assert!(page.contains("HTTPS required") && !page.contains("<script"));

    // Signed clients do not need links, and one issued here would cross the network in
    // the clear together with the file it opens.
    let signer = fx.signer().await;
    let path = format!("/api/v1/outbox/{}/link", item.id);
    let request = signer.request("POST", &path, None).await;
    assert_eq!(fx.send_signed("POST", &path, &request).await.status(), 426);
    fx.shutdown().await;
}

#[tokio::test]
async fn the_signed_channel_seals_clipboard_traffic_both_ways() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    let signer = fx.signer().await;
    let secret = "hunter2-my-bank-password 🔒";

    let push = signer
        .request(
            "POST",
            "/api/v1/clipboard",
            Some(("text/plain; charset=utf-8", secret.as_bytes())),
        )
        .await;
    assert!(
        !contains(&push.body, secret.as_bytes()),
        "the request is sealed"
    );
    let response = fx.send_signed("POST", "/api/v1/clipboard", &push).await;
    assert_eq!(response.status(), 200);
    let (status, headers, sealed) = parts_of(response).await;
    assert_eq!(headers[header::CONTENT_TYPE], E2EE_CONTENT_TYPE);
    assert!(
        !contains(&sealed, secret.as_bytes()),
        "the pushed text is not echoed back"
    );
    let receipt = signer
        .open_response(&push.signature, status, &headers, &sealed)
        .await
        .unwrap();
    let receipt: serde_json::Value = serde_json::from_slice(&receipt).unwrap();
    assert_eq!(
        receipt["content_hash"],
        lightning_crypto::blake3_hex(secret.as_bytes())
    );
    assert!(receipt.get("text").is_none());
    let stored = fx.delegate.latest.lock().unwrap().clone().unwrap();
    assert_eq!(stored.text.as_deref(), Some(secret));

    // Pulling it back: the answer is sealed for this request alone.
    let path = "/api/v1/clipboard?format=raw";
    let pull = signer.request("GET", path, None).await;
    let response = fx.send_signed("GET", path, &pull).await;
    assert_eq!(response.status(), 200);
    let (status, headers, sealed) = parts_of(response).await;
    assert!(
        !contains(&sealed, secret.as_bytes()),
        "the response is sealed"
    );
    assert_eq!(
        headers[signed::INNER_TYPE_HEADER],
        "text/plain; charset=utf-8"
    );
    let text = signer
        .open_response(&pull.signature, status, &headers, &sealed)
        .await
        .unwrap();
    assert_eq!(text, secret.as_bytes());

    // The answer to one request does not open as the answer to another, a changed status
    // is noticed, and so is a body that was swapped for plain bytes.
    assert!(signer
        .open_response(&push.signature, status, &headers, &sealed)
        .await
        .is_err());
    assert!(signer
        .open_response(&pull.signature, 204, &headers, &[])
        .await
        .is_err());
    let mut unsealed = headers.clone();
    unsealed.insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
    assert!(signer
        .open_response(&pull.signature, status, &unsealed, b"forged text")
        .await
        .is_err());

    // A signed request also counts as a sign of life from the phone.
    assert!(fx.delegate.seen.load(Ordering::SeqCst) >= 2);
    fx.shutdown().await;
}

#[tokio::test]
async fn a_signed_request_cannot_be_replayed_not_even_after_a_restart() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    let signer = fx.signer().await;
    let path = "/api/v1/clipboard?format=raw";
    let request = signer.request("GET", path, None).await;

    assert_eq!(fx.send_signed("GET", path, &request).await.status(), 204);
    assert_eq!(fx.send_signed("GET", path, &request).await.status(), 401);

    // The bridge restarts and its memory of nonces is gone, while the request's timestamp
    // is still well inside the allowed window.
    let Fixture {
        dir,
        delegate,
        handle,
        client,
        device_key,
        device_id,
        ..
    } = fx;
    handle.unwrap().shutdown().await;
    let (handle, _, base, _) = Fixture::serve(
        &delegate,
        Mode::PlainSignedOnly,
        BridgeLimits::default(),
        dir.path(),
    )
    .await;
    let send = |request: &SignedRequest| {
        let mut builder = client.get(format!("{base}{path}"));
        for (name, value) in &request.headers {
            builder = builder.header(*name, value);
        }
        builder.send()
    };

    let replay = send(&request).await.unwrap();
    assert_eq!(
        replay.status(),
        401,
        "a request recorded before the restart"
    );
    // The refusal names the epoch to sign, so an honest client recovers in one step.
    let new_epoch = replay.headers()[signed::EPOCH_HEADER]
        .to_str()
        .unwrap()
        .to_owned();
    let signer = Signer::new(&device_key, device_id, new_epoch);
    let fresh = signer.request("GET", path, None).await;
    assert_eq!(send(&fresh).await.unwrap().status(), 204);
    handle.shutdown().await;
}

#[tokio::test]
async fn a_signed_request_cannot_be_altered() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    let signer = fx.signer().await;
    *fx.delegate.latest.lock().unwrap() = Some(text_item("desktop text"));
    let clipboard = "/api/v1/clipboard";

    // The query string: signed as raw, sent as JSON (or the other way round).
    let raw = signer
        .request("GET", "/api/v1/clipboard?format=raw", None)
        .await;
    for tampered in [
        "/api/v1/clipboard",
        "/api/v1/clipboard?format=json",
        "/api/v1/clipboard?format=raw&x=1",
    ] {
        assert_eq!(
            fx.send_signed("GET", tampered, &raw).await.status(),
            401,
            "{tampered}"
        );
    }
    let plain = signer.request("GET", clipboard, None).await;
    let tampered = fx
        .send_signed("GET", "/api/v1/clipboard?format=raw", &plain)
        .await;
    assert_eq!(tampered.status(), 401);
    // A refused attempt does not use the request up: unchanged, it still works.
    let untouched = fx
        .send_signed("GET", "/api/v1/clipboard?format=raw", &raw)
        .await;
    assert_eq!(untouched.status(), 200);

    // Another path or method.
    let list = signer.request("GET", "/api/v1/outbox", None).await;
    assert_eq!(
        fx.send_signed("GET", "/api/v1/session", &list)
            .await
            .status(),
        401
    );
    assert_eq!(
        fx.send_signed("POST", "/api/v1/outbox", &list)
            .await
            .status(),
        401
    );

    // The inner content type decides how the body is read (text or JSON): it is signed.
    let body = br#"{"text":"as json"}"#;
    let push = signer
        .request("POST", clipboard, Some(("text/plain", body)))
        .await;
    let mut retyped = push.clone();
    for (name, value) in &mut retyped.headers {
        if *name == signed::INNER_TYPE_HEADER {
            *value = "application/json".into();
        }
    }
    assert_eq!(
        fx.send_signed("POST", clipboard, &retyped).await.status(),
        401
    );

    // The body: one flipped bit, or the sealed body of another request by the same phone.
    let mut flipped = signer
        .request("POST", clipboard, Some(("text/plain", b"original")))
        .await;
    *flipped.body.last_mut().unwrap() ^= 1;
    assert_eq!(
        fx.send_signed("POST", clipboard, &flipped).await.status(),
        400
    );
    let other = signer
        .request("POST", clipboard, Some(("text/plain", b"another message")))
        .await;
    let mut swapped = signer
        .request("POST", clipboard, Some(("text/plain", b"original")))
        .await;
    swapped.body = other.body.clone();
    let response = fx.send_signed("POST", clipboard, &swapped).await;
    assert_eq!(response.status(), 400);
    let (status, headers, sealed) = parts_of(response).await;
    // The refusal itself is signed and sealed for the phone.
    let refusal = signer
        .open_response(&swapped.signature, status, &headers, &sealed)
        .await
        .unwrap();
    assert!(contains(&refusal, b"body_mismatch"));
    let latest = fx.delegate.latest.lock().unwrap().clone().unwrap();
    assert_eq!(
        latest.text.as_deref(),
        Some("desktop text"),
        "nothing tampered with reached the clipboard"
    );

    // A body that is signed, hash and all, but not sealed would cross the network readable.
    let unsealed = signed_unsealed(&fx, &signer, clipboard, "text/plain", b"in the clear").await;
    assert_eq!(
        fx.send_signed("POST", clipboard, &unsealed).await.status(),
        415
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn stale_and_absurd_timestamps_are_refused_without_harm() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    let signer = fx.signer().await;
    let now = Utc::now().timestamp();
    let path = "/api/v1/outbox";

    for (timestamp, nonce) in [
        (now - 120, "old"),
        (now + 120, "future"),
        // `now - i64::MIN` overflows: this used to panic the handler in debug builds.
        (i64::MIN, "min"),
        (i64::MAX, "max"),
    ] {
        let request = signer.request_at("GET", path, None, timestamp, nonce).await;
        assert_eq!(
            fx.send_signed("GET", path, &request).await.status(),
            401,
            "{nonce}"
        );
    }
    // Inside the window, either side.
    for (timestamp, nonce) in [(now - 30, "slow clock"), (now + 30, "fast clock")] {
        let request = signer.request_at("GET", path, None, timestamp, nonce).await;
        assert_eq!(
            fx.send_signed("GET", path, &request).await.status(),
            200,
            "{nonce}"
        );
    }
    // Garbage where the signed headers should be.
    let mut garbage = signer.request("GET", path, None).await;
    for (name, value) in &mut garbage.headers {
        if *name == signed::TIMESTAMP_HEADER {
            *value = "not a number".into();
        }
    }
    assert_eq!(fx.send_signed("GET", path, &garbage).await.status(), 401);
    fx.shutdown().await;
}

#[tokio::test]
async fn a_signed_upload_is_sealed_and_bound_to_its_request() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    let signer = fx.signer().await;
    let path = "/api/v1/files";
    let inner = multipart_type();
    let genuine = multipart_body(&[(Some("report.pdf"), b"the real report")]);

    let request = signer.request("POST", path, Some((&inner, &genuine))).await;
    assert!(!contains(&request.body, b"the real report"));
    let response = fx.send_signed("POST", path, &request).await;
    assert_eq!(response.status(), 200);
    let (status, headers, sealed) = parts_of(response).await;
    let answer = signer
        .open_response(&request.signature, status, &headers, &sealed)
        .await
        .unwrap();
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(answer["saved_files"][0]["name"], "report.pdf");
    let saved = fx.delegate.save_dir.join("report.pdf");
    assert_eq!(std::fs::read(&saved).unwrap(), b"the real report");

    // Someone on the path swaps the body of a signed upload for another sealed body the same
    // phone sent earlier. It decrypts perfectly well; it is just not what was signed.
    let forged = multipart_body(&[(Some("report.pdf"), b"a swapped file")]);
    let earlier = signer.request("POST", path, Some((&inner, &forged))).await;
    let mut swapped = signer.request("POST", path, Some((&inner, &genuine))).await;
    swapped.body = earlier.body;
    assert_eq!(fx.send_signed("POST", path, &swapped).await.status(), 400);
    // A body cut short, and one with bytes appended.
    let mut truncated = signer.request("POST", path, Some((&inner, &genuine))).await;
    truncated.body.truncate(truncated.body.len() - 8);
    assert_eq!(fx.send_signed("POST", path, &truncated).await.status(), 400);
    let mut extended = signer.request("POST", path, Some((&inner, &genuine))).await;
    extended.body.extend_from_slice(b"trailing bytes");
    assert_eq!(fx.send_signed("POST", path, &extended).await.status(), 400);

    assert_eq!(
        fx.saved_files(),
        ["report.pdf"],
        "no forged file, no leftover"
    );
    assert_eq!(std::fs::read(&saved).unwrap(), b"the real report");
    let log = fx.delegate.log();
    let completed = log.iter().filter(|l| l.contains("completed")).count();
    assert_eq!(completed, 1, "{log:?}");

    // A signed upload that is not sealed is refused before a byte of it is stored.
    let unsealed = signed_unsealed(&fx, &signer, path, &inner, &genuine).await;
    assert_eq!(fx.send_signed("POST", path, &unsealed).await.status(), 415);
    assert_eq!(fx.saved_files(), ["report.pdf"]);
    fx.shutdown().await;
}

#[tokio::test]
async fn a_signed_download_is_sealed_and_ranges_still_work() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    let signer = fx.signer().await;
    let contents = b"0123456789 secret file contents";
    let item = fx.queue("notes.txt", contents);
    let path = format!("/api/v1/outbox/{}/download", item.id);

    let request = signer.request("GET", &path, None).await;
    let response = fx.send_signed("GET", &path, &request).await;
    assert_eq!(response.status(), 200);
    let (status, headers, sealed) = parts_of(response).await;
    assert!(!contains(&sealed, b"secret file contents"));
    assert_eq!(
        headers[signed::INNER_LENGTH_HEADER],
        contents.len().to_string()
    );
    let plain = signer
        .open_response(&request.signature, status, &headers, &sealed)
        .await
        .unwrap();
    assert_eq!(plain, contents);
    fx.delegate
        .wait_for("download notes.txt: completed 31")
        .await;

    // A range: the signed Content-Range says which bytes these are.
    let request = signer.request("GET", &path, None).await;
    let response = fx
        .signed_builder("GET", &path, &request)
        .header("range", "bytes=11-16")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    let (status, headers, sealed) = parts_of(response).await;
    assert_eq!(headers[header::CONTENT_RANGE], "bytes 11-16/31");
    let plain = signer
        .open_response(&request.signature, status, &headers, &sealed)
        .await
        .unwrap();
    assert_eq!(plain, b"secret");
    // Presented as a different range, the signature no longer fits.
    let mut relabelled = headers.clone();
    relabelled.insert(header::CONTENT_RANGE, "bytes 0-5/31".parse().unwrap());
    assert!(signer
        .open_response(&request.signature, status, &relabelled, &sealed)
        .await
        .is_err());

    // A response without a body is signed too.
    let request = signer.request("HEAD", &path, None).await;
    let response = fx.send_signed("HEAD", &path, &request).await;
    let (status, headers, body) = parts_of(response).await;
    assert_eq!(status, 200);
    let opened = signer
        .open_response(&request.signature, status, &headers, &body)
        .await
        .unwrap();
    assert!(opened.is_empty());
    fx.shutdown().await;
}

/// A sealed response whose file fails half-way ends without its final chunk. The client
/// sees that; the server must not count it as delivered either, although the sealing pipe
/// itself closes cleanly.
#[tokio::test]
async fn a_signed_download_whose_file_fails_half_way_is_not_counted() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    let signer = fx.signer().await;
    let len = 64 * MIB as u64;
    let source = big_file(fx.dir.path(), len);
    let item = fx.queue_path("video.mp4", source.clone());
    let path = format!("/api/v1/outbox/{}/download", item.id);

    let request = signer.request("GET", &path, None).await;
    let mut response = fx.send_signed("GET", &path, &request).await;
    assert_eq!(response.status(), 200);
    // The file shrinks while it is being sent.
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_len(MIB as u64)
        .unwrap();
    let mut received = 0usize;
    while let Ok(Some(chunk)) = response.chunk().await {
        received += chunk.len();
    }
    assert!((received as u64) < len, "the response was cut short");

    fx.delegate
        .wait_for("download video.mp4: interrupted")
        .await;
    assert_eq!(
        fx.delegate.log(),
        [
            "download video.mp4: began",
            "download video.mp4: interrupted"
        ]
    );
    fx.shutdown().await;
}

// ---------------------------------------------------------------------------------------
// SB-07: uploads
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn an_interrupted_upload_leaves_nothing_and_is_reported() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let video = vec![1u8; 400 * 1024];
    let body = multipart_body(&[(Some("holiday-video.mp4"), &video)]);
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    stream
        .write_all(upload_head(&fx, body.len()).as_bytes())
        .await
        .unwrap();
    // 300 kB of the video, then the phone leaves the Wi-Fi.
    stream.write_all(&body[..300 * 1024]).await.unwrap();
    fx.delegate
        .wait_for("upload holiday-video.mp4: began")
        .await;
    drop(stream);

    fx.delegate
        .wait_for("upload holiday-video.mp4: interrupted")
        .await;
    assert!(
        fx.saved_files().is_empty(),
        "no truncated file, under any name: {:?}",
        fx.saved_files()
    );
    assert!(!fx.delegate.log().iter().any(|l| l.contains("completed")));

    // The retry is simply the file, not "holiday-video (2).mp4" next to a broken one.
    let retry = fx.upload(&[(Some("holiday-video.mp4"), &video)]).await;
    assert_eq!(retry.status(), 200);
    assert_eq!(fx.saved_files(), ["holiday-video.mp4"]);
    fx.shutdown().await;
}

/// The user presses Stop on the desktop while the phone is sending: the request ends at once
/// with an answer the page can tell from a network failure, and nothing of the file stays,
/// not even its temporary file.
#[tokio::test]
async fn an_upload_cancelled_on_the_desktop_stops_and_leaves_nothing() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let video = vec![1u8; 400 * 1024];
    let body = multipart_body(&[(Some("holiday-video.mp4"), &video)]);
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    stream
        .write_all(upload_head(&fx, body.len()).as_bytes())
        .await
        .unwrap();
    stream.write_all(&body[..300 * 1024]).await.unwrap();
    fx.delegate
        .wait_for("upload holiday-video.mp4: began")
        .await;

    fx.delegate.cancel("upload holiday-video.mp4");
    let head = read_head(&mut stream).await;
    assert_eq!(status_of(&head), "HTTP/1.1 410 Gone");
    let (rest, _) = read_until_closed(&mut stream, Duration::from_secs(2)).await;
    assert!(contains(&rest, b"cancelled_by_desktop"), "{rest:?}");
    fx.delegate
        .wait_for("upload holiday-video.mp4: cancelled")
        .await;
    assert!(
        fx.saved_files().is_empty(),
        "no file and no temporary file: {:?}",
        fx.saved_files()
    );
    let log = fx.delegate.log();
    assert!(
        !log.iter()
            .any(|l| l.contains("completed") || l.contains("failed")),
        "{log:?}"
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn an_upload_that_stalls_is_cut_off_and_cleaned_up() {
    let fx = Fixture::start_with(Mode::PlainWithBearer, quick_limits()).await;
    let body = multipart_body(&[(Some("clip.mp4"), &vec![1u8; 200 * 1024])]);
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    stream
        .write_all(upload_head(&fx, body.len()).as_bytes())
        .await
        .unwrap();
    stream.write_all(&body[..100 * 1024]).await.unwrap();

    // The connection stays open but nothing more comes: a phone that vanished without a FIN.
    let started = Instant::now();
    let response = read_head(&mut stream).await;
    assert_eq!(status_of(&response), "HTTP/1.1 408 Request Timeout");
    assert!(started.elapsed() < Duration::from_secs(3));
    fx.delegate.wait_for("upload clip.mp4: interrupted").await;
    assert!(fx.saved_files().is_empty());
    fx.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_uploads_of_one_name_all_survive() {
    let fx = Arc::new(Fixture::start(Mode::Tls).await);
    // A file is already there under the name.
    std::fs::create_dir_all(&fx.delegate.save_dir).unwrap();
    std::fs::write(fx.delegate.save_dir.join("image.jpg"), "already here").unwrap();

    for round in 0..4 {
        let uploads: Vec<_> = (0..8u8)
            .map(|i| {
                let fx = fx.clone();
                tokio::spawn(async move {
                    // Large enough to be written in several chunks, each upload its own byte.
                    let payload = vec![b'a' + i; 200 * 1024];
                    let response = fx.upload(&[(Some("image.jpg"), &payload)]).await;
                    assert_eq!(response.status(), 200);
                    let saved: serde_json::Value = response.json().await.unwrap();
                    saved["saved_files"][0]["name"].as_str().unwrap().to_owned()
                })
            })
            .collect();
        let mut names = Vec::new();
        for upload in uploads {
            names.push(upload.await.unwrap());
        }
        names.sort();
        names.dedup();
        assert_eq!(
            names.len(),
            8,
            "round {round}: every upload was told its own name"
        );

        // Each name holds exactly one upload's bytes: none lost, none interleaved.
        let mut owners: Vec<u8> = names
            .iter()
            .map(|name| {
                let bytes = std::fs::read(fx.delegate.save_dir.join(name)).unwrap();
                assert_eq!(bytes.len(), 200 * 1024, "{name}");
                assert!(
                    bytes.iter().all(|b| *b == bytes[0]),
                    "{name} is a mix of uploads"
                );
                bytes[0]
            })
            .collect();
        owners.sort_unstable();
        assert_eq!(owners, (0..8).map(|i| b'a' + i).collect::<Vec<u8>>());
        for name in names {
            std::fs::remove_file(fx.delegate.save_dir.join(name)).unwrap();
        }
    }
    assert_eq!(
        std::fs::read_to_string(fx.delegate.save_dir.join("image.jpg")).unwrap(),
        "already here"
    );
    assert_eq!(fx.saved_files(), ["image.jpg"], "no temporary files left");
}

#[tokio::test]
async fn uploads_get_safe_unique_names_and_form_fields_are_not_files() {
    let fx = Fixture::start(Mode::Tls).await;
    let upload = |parts: Vec<(Option<&'static str>, &'static [u8])>| {
        let fx = &fx;
        async move {
            let response = fx.upload(&parts).await;
            assert_eq!(response.status(), 200);
            let saved: serde_json::Value = response.json().await.unwrap();
            saved["saved_files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        }
    };

    // A text field among the files is not saved as "upload-<uuid>.bin".
    let names = upload(vec![
        (None, &b"just a caption"[..]),
        (Some("a.txt"), &b"first"[..]),
        (Some("b.txt"), &b"second"[..]),
    ])
    .await;
    assert_eq!(names, ["a.txt", "b.txt"]);

    // The same name again never replaces what is there.
    assert_eq!(
        upload(vec![(Some("a.txt"), &b"again"[..])]).await,
        ["a (2).txt"]
    );
    assert_eq!(
        std::fs::read(fx.delegate.save_dir.join("a.txt")).unwrap(),
        b"first"
    );

    // Names a phone has no business choosing.
    let names = upload(vec![
        (Some("../../../etc/cron.d/evil"), &b"1"[..]),
        (Some("CON"), &b"2"[..]),
        (Some("invoice\u{202e}gpj.exe"), &b"3"[..]),
        (Some("trailing.txt. "), &b"4"[..]),
    ])
    .await;
    // The path a phone sent goes; what the rest becomes is `safe_path`'s rule for this
    // platform (Windows also defuses `CON` and trailing dots).
    let platform = |raw: &str| lightning_storage::safe_path::sanitize_file_name(raw);
    let expected = [
        "evil".to_owned(),
        platform("CON"),
        platform("invoice\u{202e}gpj.exe"),
        platform("trailing.txt. "),
    ];
    assert_eq!(names, expected);
    assert!(
        !expected[2].contains('\u{202e}'),
        "the direction override is gone"
    );

    let mut saved = vec![
        "a (2).txt".to_owned(),
        "a.txt".to_owned(),
        "b.txt".to_owned(),
    ];
    saved.extend(expected);
    saved.sort();
    assert_eq!(fx.saved_files(), saved);
    assert!(fx
        .delegate
        .log()
        .contains(&"upload a.txt: completed 5 as a (2).txt".to_owned()));
    fx.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_upload_does_not_write_through_a_symlink_in_the_folder() {
    let fx = Fixture::start(Mode::Tls).await;
    std::fs::create_dir_all(&fx.delegate.save_dir).unwrap();
    let target = fx.dir.path().join("somewhere-else.txt");
    std::os::unix::fs::symlink(&target, fx.delegate.save_dir.join("link.txt")).unwrap();

    let response = fx.upload(&[(Some("link.txt"), b"payload")]).await;
    assert_eq!(response.status(), 200);
    assert!(
        !target.exists(),
        "nothing was written where the link points"
    );
    assert_eq!(
        std::fs::read(fx.delegate.save_dir.join("link (2).txt")).unwrap(),
        b"payload"
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn a_request_cut_in_its_second_file_saves_neither() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let body = multipart_body(&[
        (Some("one.bin"), &vec![1u8; 64 * 1024]),
        (Some("two.bin"), &vec![2u8; 256 * 1024]),
    ]);
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    stream
        .write_all(upload_head(&fx, body.len()).as_bytes())
        .await
        .unwrap();
    stream.write_all(&body[..200 * 1024]).await.unwrap();
    fx.delegate.wait_for("upload two.bin: began").await;
    drop(stream);

    // The page would send both again, so keeping the first would duplicate it.
    fx.delegate.wait_for("upload one.bin: interrupted").await;
    fx.delegate.wait_for("upload two.bin: interrupted").await;
    assert!(fx.saved_files().is_empty());
    fx.shutdown().await;
}

/// The files of one request wait for its end together. A phone sending a few hundred photos
/// at once must not hold a file descriptor for each (a macOS app starts with 256).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn files_waiting_for_the_rest_of_their_request_hold_no_descriptor() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let names: Vec<String> = (0..20).map(|i| format!("photo-{i}.jpg")).collect();
    let photo = vec![7u8; 4 * 1024];
    let mut parts: Vec<(Option<&str>, &[u8])> = names
        .iter()
        .map(|n| (Some(n.as_str()), photo.as_slice()))
        .collect();
    let last = vec![8u8; 256 * 1024];
    parts.push((Some("last.jpg"), &last));
    let body = multipart_body(&parts);

    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    stream
        .write_all(upload_head(&fx, body.len()).as_bytes())
        .await
        .unwrap();
    // Everything up to the middle of the last file, then nothing for a while.
    stream
        .write_all(&body[..body.len() - 128 * 1024])
        .await
        .unwrap();
    fx.delegate.wait_for("upload last.jpg: began").await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while fx.saved_files().len() < 21 {
        assert!(Instant::now() < deadline, "every file is staged");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let save_dir = fx.delegate.save_dir.canonicalize().unwrap();
    let open_in_save_dir = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok())
        .filter(|target| target.starts_with(&save_dir))
        .count();
    assert_eq!(open_in_save_dir, 1, "only the file being written is open");
    drop(stream);
    fx.delegate.wait_for("upload last.jpg: interrupted").await;
    fx.shutdown().await;
}

// ---------------------------------------------------------------------------------------
// SB-08 / MW-06 / MW-07: downloads
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn the_outbox_is_scoped_to_the_device_and_hides_where_files_live() {
    let fx = Fixture::start(Mode::Tls).await;
    let mine = fx.queue("照片 1.txt", b"hello phone");
    let mut someone_elses = fx.queue("other.txt", b"not yours");
    someone_elses.target_device_id = Uuid::new_v4();
    fx.delegate.outbox.lock().unwrap()[1] = someone_elses.clone();
    let download_of = |id: Uuid| format!("/api/v1/outbox/{id}/download");

    let list = fx
        .get("/api/v1/outbox")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(list.contains(&mine.id.to_string()));
    assert!(!list.contains(&someone_elses.id.to_string()));
    assert!(!list.contains("source-"), "the desktop path is not sent");

    // Another device's item: no link, no download.
    let foreign = fx
        .post(&format!("/api/v1/outbox/{}/link", someone_elses.id))
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 404);
    let foreign = fx.get(&download_of(someone_elses.id)).send().await.unwrap();
    assert_eq!(foreign.status(), 404);

    // A link downloads without any header, with the UTF-8 name preserved.
    let link = fx.link(&mine).await;
    let download = fx.anonymous(&link).await;
    assert_eq!(download.status(), 200);
    let disposition = download.headers()[header::CONTENT_DISPOSITION]
        .to_str()
        .unwrap();
    assert!(disposition.contains("filename*=UTF-8''%E7%85%A7%E7%89%87%201.txt"));
    assert_eq!(
        download.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(download.text().await.unwrap(), "hello phone");

    // A link for one item cannot be spent on another, and a made-up one is worth nothing.
    let token = link.split("?t=").nth(1).unwrap();
    let swapped = fx
        .anonymous(&format!("{}?t={token}", download_of(someone_elses.id)))
        .await;
    assert_eq!(swapped.status(), 401);
    let invented = fx
        .anonymous(&format!("{}?t=invented", download_of(mine.id)))
        .await;
    assert_eq!(invented.status(), 401);

    // Scripted clients download with the normal credentials instead of a link.
    let direct = fx.get(&download_of(mine.id)).send().await.unwrap();
    assert_eq!(direct.status(), 200);
    assert_eq!(direct.text().await.unwrap(), "hello phone");
    fx.shutdown().await;
}

#[tokio::test]
async fn a_link_survives_probes_and_retries_and_counts_one_download() {
    let fx = Fixture::start(Mode::Tls).await;
    let item = fx.queue("photo.jpg", b"0123456789");
    let link = fx.url(&fx.link(&item).await);

    // What a download manager does before it fetches: HEAD, and a one-byte probe.
    let head = fx.client.head(&link).send().await.unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "10");
    assert_eq!(head.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(head.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert!(head.headers().contains_key(header::ETAG));
    assert!(head.headers().contains_key(header::LAST_MODIFIED));
    assert!(fx.delegate.log().is_empty(), "a HEAD is not a download");

    let probe = fx
        .client
        .get(&link)
        .header("range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), 206);
    assert_eq!(probe.headers()[header::CONTENT_RANGE], "bytes 0-0/10");
    assert_eq!(probe.text().await.unwrap(), "0");
    // Some probe the end instead. Carrying the last byte does not make it a download.
    let probe = fx
        .client
        .get(&link)
        .header("range", "bytes=-1")
        .send()
        .await
        .unwrap();
    assert_eq!(probe.status(), 206);
    assert_eq!(probe.text().await.unwrap(), "9");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fx.delegate.log(), ["download photo.jpg: began"]);

    // The actual download, on the same link.
    let download = fx.client.get(&link).send().await.unwrap();
    assert_eq!(download.status(), 200);
    assert_eq!(download.text().await.unwrap(), "0123456789");
    fx.delegate
        .wait_for("download photo.jpg: completed 10")
        .await;

    // Tapping the notification's "retry" fetches again; it is the same download.
    let again = fx.client.get(&link).send().await.unwrap();
    assert_eq!(again.text().await.unwrap(), "0123456789");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        fx.delegate.log(),
        [
            "download photo.jpg: began",
            "download photo.jpg: completed 10"
        ]
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn ranges_and_validators_let_a_download_resume() {
    let fx = Fixture::start(Mode::Tls).await;
    let item = fx.queue("data.bin", b"0123456789");
    let path = format!("/api/v1/outbox/{}/download", item.id);
    let head = fx
        .client
        .head(fx.url(&path))
        .bearer_auth(&fx.token)
        .send()
        .await
        .unwrap();
    let etag = head.headers()[header::ETAG].to_str().unwrap().to_owned();
    let ranged = |range: &'static str| fx.get(&path).header("range", range);

    let tail = ranged("bytes=4-").send().await.unwrap();
    assert_eq!(tail.status(), 206);
    assert_eq!(tail.headers()[header::CONTENT_RANGE], "bytes 4-9/10");
    assert_eq!(tail.headers()[header::CONTENT_LENGTH], "6");
    assert_eq!(tail.text().await.unwrap(), "456789");

    let middle = ranged("bytes=2-5").send().await.unwrap();
    assert_eq!(middle.text().await.unwrap(), "2345");
    let suffix = ranged("bytes=-3").send().await.unwrap();
    assert_eq!(suffix.headers()[header::CONTENT_RANGE], "bytes 7-9/10");
    assert_eq!(suffix.text().await.unwrap(), "789");

    // Past the end.
    let beyond = ranged("bytes=10-").send().await.unwrap();
    assert_eq!(beyond.status(), 416);
    assert_eq!(beyond.headers()[header::CONTENT_RANGE], "bytes */10");

    // Resuming against the version the client has: the rest. Against another: all of it.
    let resume = ranged("bytes=4-")
        .header("if-range", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resume.status(), 206);
    assert_eq!(resume.text().await.unwrap(), "456789");
    let stale = ranged("bytes=4-")
        .header("if-range", "\"another-version\"")
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), 200);
    assert_eq!(stale.text().await.unwrap(), "0123456789");

    // Android's DownloadManager resumes with If-Match.
    let matched = ranged("bytes=4-")
        .header("if-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(matched.status(), 206);
    assert_eq!(matched.text().await.unwrap(), "456789");
    let mismatched = ranged("bytes=4-")
        .header("if-match", "\"another-version\"")
        .send()
        .await
        .unwrap();
    assert_eq!(mismatched.status(), 412);

    // Without a link nothing ties one request to the next, so only a response that carried
    // the whole file counts as a download: the one against a stale If-Range. Not "4-" or
    // "-3", which also end with the last byte, and not the refusals.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        fx.delegate.log(),
        [
            "download data.bin: began",
            "download data.bin: completed 10"
        ]
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn a_download_cut_short_is_not_counted_and_resumes_on_the_same_link() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let len = 64 * MIB as u64;
    let item = fx.queue_path("video.mp4", big_file(fx.dir.path(), len));
    let link = fx.link(&item).await;

    // The browser's downloader starts, gets the first megabyte, and the Wi-Fi blips.
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    stream
        .write_all(format!("GET {link} HTTP/1.1\r\nHost: {}\r\n\r\n", fx.addr).as_bytes())
        .await
        .unwrap();
    let head = read_head(&mut stream).await;
    assert_eq!(status_of(&head), "HTTP/1.1 200 OK");
    let mut first = vec![0u8; MIB];
    stream.read_exact(&mut first).await.unwrap();
    assert_eq!(&first[..4], b"HEAD");
    drop(stream);

    // Nothing was delivered, so nothing is recorded as delivered.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fx.delegate.log(), ["download video.mp4: began"]);

    // It resumes where it stopped, with the link it already has.
    let mut resumed = fx
        .client
        .get(fx.url(&link))
        .header("range", format!("bytes={MIB}-"))
        .send()
        .await
        .unwrap();
    assert_eq!(resumed.status(), 206);
    assert_eq!(
        resumed.headers()[header::CONTENT_RANGE],
        format!("bytes {MIB}-{}/{len}", len - 1)
    );
    let mut received = 0u64;
    let mut tail = Vec::new();
    while let Some(chunk) = resumed.chunk().await.unwrap() {
        received += chunk.len() as u64;
        tail.extend_from_slice(&chunk);
        let keep = tail.len().saturating_sub(4);
        tail.drain(..keep);
    }
    assert_eq!(received, len - MIB as u64);
    assert_eq!(tail, b"TAIL");

    fx.delegate
        .wait_for(&format!("download video.mp4: completed {len}"))
        .await;
    let log = fx.delegate.log();
    assert_eq!(log.len(), 2, "one download, begun once: {log:?}");
    fx.shutdown().await;
}

/// The user presses Stop on the desktop while the phone downloads: the response breaks off,
/// the download ends as cancelled (not counted, not interrupted), the browser's resume is
/// refused with `cancelled_by_desktop`, and the list says so until the phone asks again.
#[tokio::test]
async fn a_download_cancelled_on_the_desktop_stops_and_is_not_resumed() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let len = 64 * MIB as u64;
    let item = fx.queue_path("video.mp4", big_file(fx.dir.path(), len));
    let link = fx.link(&item).await;

    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    stream
        .write_all(format!("GET {link} HTTP/1.1\r\nHost: {}\r\n\r\n", fx.addr).as_bytes())
        .await
        .unwrap();
    let head = read_head(&mut stream).await;
    assert_eq!(status_of(&head), "HTTP/1.1 200 OK");
    let mut first = vec![0u8; MIB];
    stream.read_exact(&mut first).await.unwrap();

    fx.delegate.cancel("download video.mp4");
    fx.delegate.wait_for("download video.mp4: cancelled").await;
    let (rest, closed) = read_until_closed(&mut stream, Duration::from_secs(5)).await;
    assert!(closed, "the response breaks off");
    assert!(
        ((MIB + rest.len()) as u64) < len,
        "the file was not sent to its end"
    );
    assert_eq!(
        fx.delegate.log(),
        ["download video.mp4: began", "download video.mp4: cancelled"]
    );

    // The browser resumes with the link it has: refused, in a way the page recognises.
    let resumed = fx
        .client
        .get(fx.url(&link))
        .header("range", format!("bytes={MIB}-"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        error_of(resumed).await,
        (410, "cancelled_by_desktop".into())
    );
    let listed: serde_json::Value = fx
        .get("/api/v1/outbox")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed[0]["cancelled_by_desktop"], true);
    assert_eq!(listed[0]["downloads"], 0);

    // The phone taps Download again: a new download, and the note is gone.
    let again = fx.link(&item).await;
    let listed: serde_json::Value = fx
        .get("/api/v1/outbox")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(listed[0].get("cancelled_by_desktop").is_none(), "{listed}");
    let body = fx
        .client
        .get(fx.url(&again))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(body.len() as u64, len);
    fx.delegate
        .wait_for(&format!("download video.mp4: completed {len}"))
        .await;
    fx.shutdown().await;
}

/// Between two requests of a download (the browser paused it, or will resume later) no
/// response is running, and a cancel still ends it at once.
#[tokio::test]
async fn a_download_cancelled_between_requests_ends_at_once() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    let len = 8 * MIB as u64;
    let item = fx.queue_path("album.zip", big_file(fx.dir.path(), len));
    let link = fx.link(&item).await;
    let part = fx
        .client
        .get(fx.url(&link))
        .header("range", "bytes=0-1023")
        .send()
        .await
        .unwrap();
    assert_eq!(part.bytes().await.unwrap().len(), 1024);
    fx.delegate.wait_for("download album.zip: began").await;

    fx.delegate.cancel("download album.zip");
    fx.delegate.wait_for("download album.zip: cancelled").await;
    let rest = fx
        .client
        .get(fx.url(&link))
        .header("range", "bytes=1024-")
        .send()
        .await
        .unwrap();
    assert_eq!(error_of(rest).await, (410, "cancelled_by_desktop".into()));
    fx.shutdown().await;
}

#[tokio::test]
async fn a_link_lives_while_it_is_used_then_expires_and_closes_what_was_left_unfinished() {
    let limits = BridgeLimits {
        download_link_ttl: Duration::from_millis(400),
        ..BridgeLimits::default()
    };
    let fx = Fixture::start_with(Mode::PlainWithBearer, limits).await;
    let len = 256 * MIB as u64;
    let item = fx.queue_path("movie.mkv", big_file(fx.dir.path(), len));
    let link = fx.link(&item).await;

    // A slow download: three times the link's lifetime, and still not done.
    let mut stream = TcpStream::connect(fx.addr).await.unwrap();
    stream
        .write_all(format!("GET {link} HTTP/1.1\r\nHost: {}\r\n\r\n", fx.addr).as_bytes())
        .await
        .unwrap();
    assert_eq!(status_of(&read_head(&mut stream).await), "HTTP/1.1 200 OK");
    let mut chunk = vec![0u8; MIB];
    for _ in 0..12 {
        stream.read_exact(&mut chunk).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // A second segment, or a resume, is still welcome: the link is alive because it is in use.
    let probe = fx.client.head(fx.url(&link)).send().await.unwrap();
    assert_eq!(probe.status(), 200);

    // The phone gives up. Left alone for its lifetime, the link is gone ...
    drop(stream);
    fx.delegate
        .wait_for("download movie.mkv: interrupted")
        .await;
    assert_eq!(fx.anonymous(&link).await.status(), 401);
    // ... and the download it stood for was closed as unfinished, never as delivered.
    assert_eq!(
        fx.delegate.log(),
        [
            "download movie.mkv: began",
            "download movie.mkv: interrupted"
        ]
    );
    fx.shutdown().await;
}

#[tokio::test]
async fn a_link_dies_with_its_item_its_file_or_its_device() {
    let fx = Fixture::start(Mode::Tls).await;
    let item = fx.queue("a.txt", b"hello");
    let link = fx.link(&item).await;
    assert_eq!(fx.anonymous(&link).await.status(), 200);

    // The file behind the item is moved away: the link says so, and no new one is issued.
    let moved = fx.dir.path().join("moved");
    std::fs::rename(&item.path, &moved).unwrap();
    assert_eq!(fx.anonymous(&link).await.status(), 410);
    let no_link = fx
        .post(&format!("/api/v1/outbox/{}/link", item.id))
        .send()
        .await
        .unwrap();
    assert_eq!(no_link.status(), 410);
    std::fs::rename(&moved, &item.path).unwrap();
    assert_eq!(fx.anonymous(&link).await.status(), 200);

    // The item is removed on the desktop.
    let removed = std::mem::take(&mut *fx.delegate.outbox.lock().unwrap());
    assert_eq!(fx.anonymous(&link).await.status(), 404);
    *fx.delegate.outbox.lock().unwrap() = removed;
    assert_eq!(fx.anonymous(&link).await.status(), 200);

    // The phone is unpaired.
    *fx.delegate.device.lock().unwrap() = None;
    assert_eq!(fx.anonymous(&link).await.status(), 401);
    fx.shutdown().await;
}

#[tokio::test]
async fn a_phone_can_dismiss_its_own_items_only() {
    let fx = Fixture::start(Mode::Tls).await;
    let mine = fx.queue("a.txt", b"hello");
    let mut other = fx.queue("b.txt", b"other");
    other.target_device_id = Uuid::new_v4();
    fx.delegate.outbox.lock().unwrap()[1] = other.clone();

    let delete = |id: Uuid| fx.client.delete(fx.url(&format!("/api/v1/outbox/{id}")));
    let authed = |id: Uuid| delete(id).bearer_auth(&fx.token);
    assert_eq!(authed(other.id).send().await.unwrap().status(), 404);
    assert_eq!(authed(mine.id).send().await.unwrap().status(), 204);
    assert_eq!(authed(mine.id).send().await.unwrap().status(), 404);
    let left: Vec<Uuid> = fx
        .delegate
        .outbox
        .lock()
        .unwrap()
        .iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(left, [other.id]);
    // Without credentials, nothing.
    assert_eq!(delete(other.id).send().await.unwrap().status(), 401);
    fx.shutdown().await;
}

// ---------------------------------------------------------------------------------------
// Clipboard (MW-02, SB-05a)
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn the_raw_clipboard_says_when_the_latest_item_is_not_text() {
    let fx = Fixture::start(Mode::Tls).await;
    let raw = || fx.get("/api/v1/clipboard?format=raw");

    // Nothing copied yet.
    let empty = raw().send().await.unwrap();
    assert_eq!(empty.status(), 204);
    assert!(!empty.headers().contains_key("x-lightning-clipboard-kind"));

    // An image is the latest item: there is no text to give, and the answer says why
    // instead of handing over an empty string to paste.
    let image = ClipboardItem {
        kind: ClipboardKind::ImagePng,
        text: None,
        image_b64: Some("iVBORw0KGgo=".into()),
        ..text_item("")
    };
    *fx.delegate.latest.lock().unwrap() = Some(image);
    let not_text = raw().send().await.unwrap();
    assert_eq!(not_text.status(), 204);
    assert_eq!(
        not_text.headers()["x-lightning-clipboard-kind"],
        "image_png"
    );
    assert!(not_text.bytes().await.unwrap().is_empty());
    // The JSON form still carries the image, for clients that can use it.
    let json: serde_json::Value = fx
        .get("/api/v1/clipboard")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(json["kind"], "image_png");
    assert_eq!(json["image_b64"], "iVBORw0KGgo=");

    *fx.delegate.latest.lock().unwrap() = Some(text_item("plain text"));
    let text = raw().send().await.unwrap();
    assert_eq!(text.status(), 200);
    assert_eq!(text.text().await.unwrap(), "plain text");

    // Clipboard sync switched off for this phone on the desktop.
    fx.delegate
        .device
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .sync_clipboard = false;
    assert_eq!(raw().send().await.unwrap().status(), 403);
    let push = fx.post("/api/v1/clipboard").body("x").send().await.unwrap();
    assert_eq!(push.status(), 403);
    fx.shutdown().await;
}

#[tokio::test]
async fn a_push_is_acknowledged_without_sending_the_text_back() {
    let fx = Fixture::start(Mode::Tls).await;
    let response = fx
        .post("/api/v1/clipboard")
        .header("content-type", "application/json")
        .body(r#"{"text":"copied on the phone"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(!body.contains("copied on the phone"));
    let receipt: serde_json::Value = serde_json::from_str(&body).unwrap();
    let mut fields: Vec<&str> = receipt
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(fields, ["content_hash", "id"]);
    let stored = fx.delegate.latest.lock().unwrap().clone().unwrap();
    assert_eq!(stored.text.as_deref(), Some("copied on the phone"));

    // What cannot go on a clipboard is refused, not stored.
    for (content_type, body, expected) in [
        ("text/plain", b"   ".to_vec(), 400),
        ("text/plain", vec![0xff, 0xfe, 0xfd], 400),
        ("application/json", b"{}".to_vec(), 400),
        ("application/json", b"not json".to_vec(), 400),
        (
            "application/json",
            br#"{"image_b64":"bm90IGEgcG5n"}"#.to_vec(),
            415,
        ),
    ] {
        let response = fx
            .post("/api/v1/clipboard")
            .header("content-type", content_type)
            .body(body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{content_type}: {body:?}");
    }
    let stored = fx.delegate.latest.lock().unwrap().clone().unwrap();
    assert_eq!(stored.text.as_deref(), Some("copied on the phone"));
    fx.shutdown().await;
}

/// `Signer::open_response` takes the header map of the HTTP client in use. This pins down
/// that the test client's is that very type, so the signed-channel tests above check real
/// response headers and not a conversion of them.
#[test]
fn response_headers_are_the_type_the_test_client_hands_out() {
    fn takes(_: &HeaderMap) {}
    takes(&reqwest::header::HeaderMap::new());
}

// ---------------------------------------------------------------------------------------
// SB-03 / MW-10: claiming a pairing code
// ---------------------------------------------------------------------------------------

impl Fixture {
    fn show_code(&self, code: &str) {
        *self.delegate.pairing_code.lock().unwrap() = Some(code.into());
    }

    async fn claim(&self, code: &str) -> reqwest::Response {
        self.client
            .post(self.url("/api/v1/pair"))
            .json(&serde_json::json!({
                "code": code,
                "device_name": "Pixel\n9",
                "platform": "android",
            }))
            .send()
            .await
            .unwrap()
    }
}

async fn error_of(response: reqwest::Response) -> (u16, String) {
    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.unwrap();
    (
        status,
        body["error"].as_str().unwrap_or_default().to_owned(),
    )
}

#[tokio::test]
async fn the_pair_route_exists_only_while_a_code_is_shown() {
    let fx = Fixture::start(Mode::Tls).await;
    assert_eq!(
        error_of(fx.claim("anything").await).await,
        (404, "not_found".into())
    );
    assert!(fx.delegate.claims.lock().unwrap().is_empty(), "never asked");
}

#[tokio::test]
async fn a_code_is_traded_once_for_the_credentials() {
    let fx = Fixture::start(Mode::Tls).await;
    fx.show_code("the-code");

    assert_eq!(
        error_of(fx.claim("wrong").await).await,
        (403, "pairing_invalid".into())
    );
    let response = fx.claim("the-code").await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "no-store",
        "the answer holds the token"
    );
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["token"], fx.token.as_str());
    assert_eq!(body["device_id"], fx.device_id.to_string());
    assert_eq!(body["device_key"].as_str().unwrap().len(), 64);
    assert_eq!(body["desktop_id"], DESKTOP_ID);
    assert_eq!(body["desktop_name"], DESKTOP_NAME);
    assert_eq!(body["relinked"], false);

    // What the phone said about itself reached the desktop, cleaned, with its address.
    let claim = fx.delegate.claims.lock().unwrap().last().cloned().unwrap();
    assert_eq!(claim.device_name.as_deref(), Some("Pixel9"));
    assert_eq!(claim.platform, Some(DevicePlatform::Android));
    assert!(claim.remote.is_loopback());

    // Spent: the route is gone again.
    assert_eq!(fx.claim("the-code").await.status(), 404);

    // The credentials work, and the session names the desktop the same way.
    let session: serde_json::Value = fx
        .client
        .get(fx.url("/api/v1/session"))
        .bearer_auth(body["token"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["desktop_id"], DESKTOP_ID);
}

/// A page opened by address moves to the `.local` name: it learns the name from its session
/// and asks, signed in, for a one-time code that re-links its own device. No long-lived
/// credential goes into the link.
#[tokio::test]
async fn a_signed_in_page_gets_a_relink_code_for_itself_on_the_local_name() {
    let fx = Fixture::start(Mode::Tls).await;
    let label = crate::mdns::host_label(DESKTOP_NAME, DESKTOP_ID);
    let session: serde_json::Value = fx
        .get("/api/v1/session")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["local_host"], format!("{label}.local"));

    // Not without credentials, and the desktop is never asked.
    let anonymous = fx
        .client
        .post(fx.url("/api/v1/session/relink"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);
    let wrong = fx
        .client
        .post(fx.url("/api/v1/session/relink"))
        .bearer_auth("not-the-token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    assert!(fx.delegate.relinks.lock().unwrap().is_empty());

    let response = fx.post("/api/v1/session/relink").send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body: serde_json::Value = response.json().await.unwrap();
    let pin = fx.handle.as_ref().unwrap().tls_pin.clone().unwrap();
    assert_eq!(
        body["url"],
        format!(
            "https://{label}.local:{}/#pair=relink-code&id={DESKTOP_ID}&fp={pin}&relink=1",
            fx.addr.port()
        )
    );
    assert!(!body["url"].as_str().unwrap().contains(&fx.token));
    // Always for the device that asked: the request has no way to name another one.
    assert_eq!(*fx.delegate.relinks.lock().unwrap(), vec![fx.device_id]);

    // A few are plenty; past that, refused without asking the desktop.
    for _ in 1..5 {
        assert_eq!(
            fx.post("/api/v1/session/relink")
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
    }
    assert_eq!(
        error_of(fx.post("/api/v1/session/relink").send().await.unwrap()).await,
        (429, "too_many_attempts".into())
    );
    assert_eq!(fx.delegate.relinks.lock().unwrap().len(), 5);
}

/// Over plain HTTP without the opt-in the page cannot work on any origin, and the code would
/// travel in the clear: refused even on the signed channel.
#[tokio::test]
async fn no_relink_code_over_plain_http() {
    let fx = Fixture::start(Mode::PlainSignedOnly).await;
    let request = fx
        .signer()
        .await
        .request("POST", "/api/v1/session/relink", None)
        .await;
    let response = fx
        .send_signed("POST", "/api/v1/session/relink", &request)
        .await;
    assert_eq!(response.status(), 426);
    assert!(fx.delegate.relinks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn wrong_codes_lock_the_route_even_for_the_right_one() {
    let fx = Fixture::start(Mode::Tls).await;
    fx.show_code("the-code");
    for _ in 0..5 {
        assert_eq!(fx.claim("guess").await.status(), 403);
    }
    let locked = fx.claim("the-code").await;
    assert_eq!(locked.headers()[header::RETRY_AFTER], "60");
    assert_eq!(error_of(locked).await, (429, "too_many_attempts".into()));
    assert_eq!(
        fx.delegate.claims.lock().unwrap().len(),
        5,
        "a locked-out claim never reaches the desktop"
    );

    // Garbage counts as a wrong code too.
    let fx = Fixture::start(Mode::Tls).await;
    fx.show_code("the-code");
    for _ in 0..5 {
        let response = fx
            .client
            .post(fx.url("/api/v1/pair"))
            .body("not json")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
    }
    assert_eq!(fx.claim("the-code").await.status(), 429);
}

#[tokio::test]
async fn claims_are_small_same_origin_and_never_in_the_clear() {
    let fx = Fixture::start(Mode::Tls).await;
    fx.show_code("the-code");
    let huge = fx
        .client
        .post(fx.url("/api/v1/pair"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(vec![b' '; 64 * 1024])
        .send()
        .await
        .unwrap();
    assert_eq!(huge.status(), 413);
    let cross = fx
        .client
        .post(fx.url("/api/v1/pair"))
        .header(header::ORIGIN, "https://evil.example")
        .json(&serde_json::json!({ "code": "the-code" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), 403);
    assert!(fx.delegate.claims.lock().unwrap().is_empty());

    // Over plain HTTP the answer would hand the token to everyone on the network.
    let plain = Fixture::start(Mode::PlainSignedOnly).await;
    plain.show_code("the-code");
    assert_eq!(
        error_of(plain.claim("the-code").await).await,
        (426, "tls_required".into())
    );
    assert!(plain.delegate.claims.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------------------------------
// SB-02 / MW-17 / AD-04: a client that pins the key from the QR
// ---------------------------------------------------------------------------------------

/// What a native client does with the `fp` from the pairing QR: accept the server if, and
/// only if, its key hashes to the pin. Names and issuers do not matter to it.
#[derive(Debug)]
struct PinnedKey {
    pin: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for PinnedKey {
    fn verify_server_cert(
        &self,
        end_entity: &rustls_pki_types::CertificateDer<'_>,
        _intermediates: &[rustls_pki_types::CertificateDer<'_>],
        _server_name: &rustls_pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let parsed = rustls::server::ParsedCertificate::try_from(end_entity)?;
        let spki = parsed.subject_public_key_info();
        let hash = ring::digest::digest(&ring::digest::SHA256, spki.as_ref());
        if hash.as_ref() == self.pin {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("key does not match the pin".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn pinned_client(pin: &str) -> reqwest::Client {
    use base64::Engine as _;
    let pin = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(pin)
        .unwrap()
        .try_into()
        .unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedKey { pin, provider }))
        .with_no_client_auth();
    reqwest::Client::builder()
        .use_preconfigured_tls(config)
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_pinned_client_trusts_the_bridge_across_certificate_reissues_and_nothing_else() {
    let fx = Fixture::start(Mode::Tls).await;
    let handle = fx.handle.as_ref().unwrap();
    let pin = handle.tls_pin.clone().unwrap();
    let client = pinned_client(&pin);
    let health = |client: reqwest::Client| {
        let url = fx.url("/api/v1/health");
        async move { client.get(url).send().await.map(|r| r.status()) }
    };
    assert_eq!(health(client.clone()).await.unwrap(), 200);

    // The desktop moved to another network: the certificate is re-issued for the new
    // address, over the same key.
    let before = handle.certificate_der().unwrap();
    handle
        .cover_addresses(DESKTOP_NAME, vec!["192.168.77.7".parse().unwrap()])
        .await
        .unwrap();
    assert_ne!(handle.certificate_der().unwrap(), before);
    assert_eq!(handle.tls_pin.as_deref(), Some(pin.as_str()));
    assert_eq!(health(client).await.unwrap(), 200, "the pin still holds");

    // Another desktop's pin: refused before a byte of HTTP.
    let other = tempdir().unwrap();
    let stranger = crate::tls::load_or_create(Some(other.path()), "other", &[]).unwrap();
    assert!(health(pinned_client(&stranger.pin())).await.is_err());
}

/// A connection that arrives on an address the certificate does not name yet (a new DHCP
/// lease) gets a certificate that names it, and the machine's other LAN addresses.
#[tokio::test]
async fn a_connection_on_a_new_local_address_gets_a_certificate_for_it() {
    let fx = Fixture::start(Mode::Tls).await;
    let handle = fx.handle.as_ref().unwrap();
    let lan: IpAddr = "192.168.77.7".parse().unwrap();
    let new_lease: IpAddr = "10.9.0.9".parse().unwrap();
    *fx.delegate.lan.lock().unwrap() = vec![lan];
    let certificate =
        crate::tls::load_or_create(Some(&fx.dir.path().join("tls")), "x", &[]).unwrap();
    let pin = certificate.pin();
    let tls = crate::listener::Tls {
        acceptor: certificate.acceptor(),
        certificate: certificate.clone(),
        redirect: axum::Router::new(),
    };
    let delegate: Arc<dyn BridgeDelegate> = fx.delegate.clone();
    let config = crate::listener::ListenerConfig {
        limits: BridgeLimits::default(),
        tls: None,
        app: axum::Router::new(),
        delegate,
        desktop_id: "".into(),
        mdns: None,
    };
    assert!(!certificate.covers(new_lease));
    crate::listener::cover_local_address(&tls, new_lease, &config).await;
    assert!(certificate.covers(new_lease) && certificate.covers(lan));
    assert_eq!(certificate.pin(), pin);
    assert_eq!(
        handle.tls_pin.as_deref(),
        Some(pin.as_str()),
        "one identity per data dir"
    );
}

#[tokio::test]
async fn a_setup_download_exists_only_while_offered_and_works_once() {
    let fx = Fixture::start(Mode::Tls).await;
    let get = |token: &str| {
        let request = fx.client.get(fx.url(&format!("/api/v1/setup/{token}")));
        async move { request.send().await.unwrap() }
    };
    // No guide open: no such route, and nothing counted.
    for _ in 0..8 {
        assert_eq!(get("abc").await.status(), 404);
    }

    let handle = fx.handle.as_ref().unwrap();
    *fx.delegate.setup.lock().unwrap() = Some((
        "the-token".into(),
        SetupDownload {
            file_name: "Lightning.mobileconfig".into(),
            content_type: "application/x-apple-aspen-config".into(),
            body: b"<plist/>".to_vec(),
            installs_root: handle.ca_fingerprint(),
        },
    ));
    assert_eq!(get("wrong").await.status(), 404);
    assert_eq!(get("bad%20token").await.status(), 404);
    // A probe does not spend it.
    let head = fx
        .client
        .head(fx.url("/api/v1/setup/the-token"))
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), 405);
    assert!(!handle.ios_profile_outdated());
    let response = get("the-token").await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/x-apple-aspen-config"
    );
    assert!(response.headers()[header::CONTENT_DISPOSITION]
        .to_str()
        .unwrap()
        .contains("Lightning.mobileconfig"));
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"<plist/>");
    // Used.
    assert_eq!(get("the-token").await.status(), 404);
    // And recorded: a later change of the root (a rename) means that iPhone needs a new one.
    assert!(!handle.ios_profile_outdated());
    handle
        .cover_addresses("Renamed Desk", Vec::new())
        .await
        .unwrap();
    assert!(handle.ios_profile_outdated());

    // Unknown tokens from one address: refused for a while, without asking the delegate.
    // Three failures so far (the used token among them); five per minute are allowed.
    for _ in 0..2 {
        assert_eq!(get("guess").await.status(), 404);
    }
    let refused = get("guess").await;
    assert_eq!(refused.status(), 429);
    assert!(refused.headers().contains_key(header::RETRY_AFTER));
}

#[tokio::test]
async fn setup_downloads_need_tls() {
    let fx = Fixture::start(Mode::PlainWithBearer).await;
    *fx.delegate.setup.lock().unwrap() = Some((
        "t".into(),
        SetupDownload {
            file_name: "x".into(),
            content_type: "text/plain".into(),
            body: Vec::new(),
            installs_root: None,
        },
    ));
    let response = fx
        .client
        .get(fx.url("/api/v1/setup/t"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 426);
}

/// A client that connects by the desktop's `.local` name sends SNI and gets the certificate
/// signed by the root: trusting only the root (an iPhone with the profile) is enough. By
/// address it gets the self-signed one, which the root does not vouch for.
#[tokio::test]
async fn by_name_the_root_vouches_for_the_bridge_and_by_address_it_does_not() {
    let fx = Fixture::start(Mode::Tls).await;
    let handle = fx.handle.as_ref().unwrap();
    let root = reqwest::Certificate::from_der(&handle.ca_certificate_der().unwrap()).unwrap();
    let host = format!(
        "{}.local",
        crate::mdns::host_label(DESKTOP_NAME, DESKTOP_ID)
    );
    let client = reqwest::Client::builder()
        .add_root_certificate(root.clone())
        .resolve(&host, fx.addr)
        .build()
        .unwrap();
    let response = client
        .get(format!("https://{host}:{}/api/v1/health", fx.addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    let by_address = reqwest::Client::builder()
        .tls_certs_only([root])
        .build()
        .unwrap();
    assert!(by_address
        .get(format!(
            "https://127.0.0.1:{}/api/v1/health",
            fx.addr.port()
        ))
        .send()
        .await
        .is_err());
}
