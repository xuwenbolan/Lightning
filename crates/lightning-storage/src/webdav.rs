//! The OpenList backend: WebDAV for the data, OpenList's JSON API for signed download links.
//!
//! Three rules shape the HTTP handling here:
//!
//! - Nothing waits forever. Connecting, every small request, a download that stops
//!   delivering and an upload the server stops taking all have a time limit
//!   ([`OpenListTimeouts`]).
//! - Requests that carry the account's credentials or change something on the server are
//!   never redirected. A redirect is reported as an error: following it would replay the
//!   password to wherever it points, and would report "deleted" for whatever answered there.
//!   Only downloads follow redirects, because OpenList answers them with one.
//! - The address is checked once, when the backend is built, and everything after that
//!   works on parsed URLs: a bad address is an `InvalidUrl` error, never a panic.

use crate::endpoint::{
    is_local_network, origin_of, parse_configured_url, same_origin, ConfiguredUrl,
};
use crate::fetch::{
    client_builder, download_redirects, receive_e2ee, status_error, CancelOnDrop, Ciphertext,
    E2eeDownload, ProgressFn, ReceivedArchive, TempPath,
};
use crate::zip_stream::{pack_paths_to_zip_with, total_file_bytes, PackControl};
use crate::{FetchPolicy, StorageBackend, StorageError, UploadReceipt};
use async_trait::async_trait;
use bytes::Bytes;
use futures::{Stream, TryStreamExt};
use lightning_crypto::{
    blake3_hex, encode_key, encrypt_stream, encrypted_len, generate_key, CipherError,
    DEFAULT_CHUNK_SIZE,
};
use lightning_proto::{ArchiveEncryption, LightningTicket, SyncClipboardProfileJson};
use reqwest::{header, redirect, Client, Method, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

/// Part of `config.toml`: every field has a default, so a file that lacks one still loads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenListConfig {
    /// WebDAV endpoint URL, e.g. `https://alist.example.com/dav`
    pub endpoint_url: String,
    pub username: String,
    pub password: String,
    /// Subdirectory under WebDAV root used for Lightning drops, e.g. `lightning-drop`.
    /// A config that leaves it out gets the usual folder, not the WebDAV root.
    #[serde(default = "default_base_dir")]
    pub base_dir: String,
    /// Optional OpenList site URL used for API calls and `/d/` direct links
    /// (e.g. `https://alist.example.com`). Defaults to `endpoint_url` with the trailing
    /// `/dav` removed. A trailing `/d` (old meaning of this field) is tolerated.
    pub public_base_url: Option<String>,
    /// Optional HTTP/HTTPS/SOCKS5 proxy URL.
    pub proxy_url: Option<String>,
    /// Accept an `http://` address for a server that is not on this machine or the local
    /// network. Off by default: the account password would cross the internet unencrypted.
    /// Left out of the file while it is off, so files written before it existed stay as
    /// they are.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_insecure_http: bool,
}

fn default_base_dir() -> String {
    "lightning-drop".into()
}

impl OpenListConfig {
    pub fn is_configured(&self) -> bool {
        !self.endpoint_url.trim().is_empty()
    }

    /// Check the settings the way the backend will use them, without connecting anywhere:
    /// for Settings to refuse a value before it is saved. Settings that leave OpenList
    /// unconfigured are valid. The error never repeats the value (it may hold a password).
    pub fn validate(&self) -> Result<(), StorageError> {
        if !self.is_configured() {
            return Ok(());
        }
        self.addresses()?;
        if let Some(proxy) = self.proxy_url.as_deref().map(str::trim) {
            if !proxy.is_empty() && reqwest::Proxy::all(proxy).is_err() {
                return Err(StorageError::InvalidUrl(
                    "the proxy address is not valid".into(),
                ));
            }
        }
        Ok(())
    }

    /// The WebDAV address and the site address (API and `/d/` links), checked.
    fn addresses(&self) -> Result<(ConfiguredUrl, Url), StorageError> {
        let endpoint = parse_configured_url(&self.endpoint_url, "OpenList address")?;
        let site = match self
            .public_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            // A trailing `/d` is what this field meant in early versions.
            Some(raw) => {
                without_last_segment(parse_configured_url(raw, "OpenList site address")?.url, "d")
            }
            None => without_last_segment(endpoint.url.clone(), "dav"),
        };
        for url in [&endpoint.url, &site] {
            if url.scheme() == "http" && !self.allow_insecure_http && !is_local_network(url) {
                return Err(StorageError::InvalidUrl(
                    "the OpenList address uses http:// for a server on the internet, which would \
                     send the password unencrypted; use https://, or allow insecure HTTP for \
                     OpenList in the settings"
                        .into(),
                ));
            }
        }
        Ok((endpoint, site))
    }
}

/// How long the backend waits for a server. The defaults suit real servers; tests shorten
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenListTimeouts {
    /// Establishing a connection.
    pub connect: Duration,
    /// A whole small request: folder operations, deletes, the API.
    pub control: Duration,
    /// A download that delivers nothing for this long has stalled.
    pub read_idle: Duration,
    /// An upload the server takes nothing of for this long has stalled.
    pub upload_idle: Duration,
    /// The least time to wait for the server's answer once a whole upload has been sent.
    /// More is allowed for larger uploads: see [`OpenListTimeouts::upload_answer_for`].
    pub upload_answer: Duration,
}

impl Default for OpenListTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            control: Duration::from_secs(20),
            read_idle: Duration::from_secs(60),
            upload_idle: Duration::from_secs(120),
            upload_answer: Duration::from_secs(120),
        }
    }
}

impl OpenListTimeouts {
    /// How long to wait for the answer to an upload of `len` bytes after its last byte was
    /// sent. OpenList answers only once it has pushed the file on to the storage behind it,
    /// which for a cloud drive can take as long as the upload itself.
    fn upload_answer_for(&self, len: u64) -> Duration {
        /// The slowest onward transfer that is still considered progress.
        const SLOWEST_BYTES_PER_SEC: u64 = 256 * 1024;
        self.upload_answer + Duration::from_secs(len / SLOWEST_BYTES_PER_SEC)
    }
}

/// Which step of archiving a progress report is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchivePhase {
    /// Packing the selection into a ZIP (folders and multiple files only).
    Packing,
    Uploading,
}

/// Called with the phase, the bytes handled so far in it, and its total.
pub type ArchiveProgressFn = Arc<dyn Fn(ArchivePhase, u64, u64) + Send + Sync>;

/// An archive that is now on OpenList.
#[derive(Debug, Clone)]
pub struct ArchivedShare {
    pub ticket: LightningTicket,
    /// The uploaded object, relative to the configured folder.
    pub remote_path: String,
    /// A server-signed address anyone can download the object from. Always there for a
    /// plain archive (it is the link); for an encrypted one only if the server signed one.
    pub public_url: Option<String>,
    /// The name receivers see: the file, or `<folder>.zip`.
    pub name: String,
    /// Bytes of the files that were shared, before packing and encryption.
    pub plain_bytes: u64,
    /// Bytes stored on the server.
    pub uploaded_bytes: u64,
    /// Files shared, counting those inside folders.
    pub file_count: u32,
}

/// What to delete on the server to remove everything a share put there: the encrypted
/// object, or the folder a plain archive got for itself.
pub fn remote_delete_target(share_id: Uuid, encryption: ArchiveEncryption) -> String {
    match encryption {
        ArchiveEncryption::E2ee => format!("{share_id}.lenc"),
        ArchiveEncryption::PlainDirect => share_id.to_string(),
    }
}

/// What a `PROPFIND` says about an object that exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteObject {
    /// Its size, when the server reports one (folders have none).
    pub size: Option<u64>,
}

#[derive(Clone)]
pub struct OpenListWebDavBackend {
    /// For everything that authenticates or changes something: never follows redirects.
    control: Client,
    /// For downloads: follows redirects, and gives up on a stream that stops.
    download: Client,
    /// The WebDAV root, without credentials and without a trailing slash.
    endpoint: Url,
    /// The OpenList site root: the API and the `/d/` links live under it.
    site: Url,
    username: String,
    password: String,
    base_dir: String,
    timeouts: OpenListTimeouts,
}

#[derive(Deserialize)]
struct ApiResp<T> {
    code: u16,
    #[serde(default)]
    message: String,
    data: Option<T>,
}

#[derive(Deserialize)]
struct LoginData {
    token: String,
}

#[derive(Deserialize)]
struct MeData {
    #[serde(default)]
    base_path: String,
}

#[derive(Deserialize)]
struct FsGetData {
    #[serde(default)]
    sign: String,
}

impl OpenListWebDavBackend {
    pub fn new(cfg: &OpenListConfig) -> Result<Self, StorageError> {
        Self::with_timeouts(cfg, OpenListTimeouts::default())
    }

    pub fn with_timeouts(
        cfg: &OpenListConfig,
        timeouts: OpenListTimeouts,
    ) -> Result<Self, StorageError> {
        if !cfg.is_configured() {
            return Err(StorageError::NotConfigured);
        }
        let (endpoint, site) = cfg.addresses()?;

        // What is typed into the account fields wins. Credentials written into the address
        // (`https://user:pass@host/dav`) are used when the fields are empty, and are never
        // left in the address itself.
        let (username, password) = if cfg.username.is_empty() && cfg.password.is_empty() {
            (
                endpoint.username.unwrap_or_default(),
                endpoint.password.unwrap_or_default(),
            )
        } else {
            (cfg.username.clone(), cfg.password.clone())
        };

        let builder = || client_builder(cfg.proxy_url.as_deref(), &timeouts);
        let control = builder()?.redirect(redirect::Policy::none()).build()?;
        // The user's own server may send a download on to storage on the local network.
        let own_server = FetchPolicy {
            allow_local_hosts: true,
        };
        let download = builder()?
            .redirect(download_redirects(own_server))
            .read_timeout(timeouts.read_idle)
            .build()?;

        Ok(Self {
            control,
            download,
            endpoint: endpoint.url,
            site,
            username,
            password,
            base_dir: cfg.base_dir.trim().trim_matches('/').to_string(),
            timeouts,
        })
    }

    /// Whether the account password travels unencrypted (an `http://` address). Only
    /// possible for a server on the local network or with `allow_insecure_http`.
    pub fn uses_cleartext_http(&self) -> bool {
        self.endpoint.scheme() == "http" || self.site.scheme() == "http"
    }

    /// A fingerprint of the account this backend talks to: address, folder and user name.
    /// Two backends with the same fingerprint see the same remote objects.
    pub fn origin_id(&self) -> String {
        let identity = format!("{}\n{}\n{}", self.endpoint, self.base_dir, self.username);
        blake3_hex(identity.as_bytes())[..32].to_owned()
    }

    /// Whether `url` is an address on this backend's own server.
    pub fn serves(&self, url: &Url) -> bool {
        same_origin(url, &self.site) || same_origin(url, &self.endpoint)
    }

    /// Path segments of `remote_path` relative to the WebDAV root (base_dir included).
    fn dav_segments<'a>(&'a self, remote_path: &'a str) -> impl Iterator<Item = &'a str> {
        self.base_dir
            .split('/')
            .chain(remote_path.split('/'))
            .filter(|s| !s.is_empty())
    }

    fn remote_url(&self, remote_path: &str) -> Url {
        join_url(&self.endpoint, self.dav_segments(remote_path))
    }

    pub fn build_remote_url(&self, remote_path: &str) -> String {
        self.remote_url(remote_path).to_string()
    }

    fn api_url(&self, call: &str) -> Url {
        join_url(&self.site, std::iter::once("api").chain(call.split('/')))
    }

    fn apply_auth(&self, req: RequestBuilder) -> RequestBuilder {
        if self.username.is_empty() && self.password.is_empty() {
            req
        } else {
            req.basic_auth(&self.username, Some(&self.password))
        }
    }

    /// Send a small authenticated WebDAV request. It has a time limit and is not redirected.
    async fn send_control(&self, req: RequestBuilder) -> Result<Response, StorageError> {
        let resp = self
            .apply_auth(req)
            .timeout(self.timeouts.control)
            .send()
            .await?;
        refuse_redirect(resp)
    }

    async fn propfind(&self, url: Url) -> Result<Response, StorageError> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("a valid method name");
        self.send_control(self.control.request(propfind, url).header("Depth", "0"))
            .await
    }

    /// Whether `remote_path` exists, and how large it is.
    pub async fn stat(&self, remote_path: &str) -> Result<Option<RemoteObject>, StorageError> {
        let resp = self.propfind(self.remote_url(remote_path)).await?;
        match resp.status() {
            StatusCode::MULTI_STATUS => {
                let body = resp.text().await?;
                Ok(Some(RemoteObject {
                    size: content_length_from_propfind(&body),
                }))
            }
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
            _ => Err(status_error(resp).await),
        }
    }

    async fn api_call<T: serde::de::DeserializeOwned>(
        &self,
        req: RequestBuilder,
        what: &str,
    ) -> Result<T, StorageError> {
        let resp = refuse_redirect(req.timeout(self.timeouts.control).send().await?)?;
        if !resp.status().is_success() {
            return Err(match status_error(resp).await {
                StorageError::HttpStatus { status, message } => StorageError::HttpStatus {
                    status,
                    message: format!("OpenList {what}: {message}"),
                },
                other => other,
            });
        }
        // OpenList reports API errors in the JSON body (`code`), usually with HTTP 200.
        let body: ApiResp<T> = resp.json().await?;
        match (body.code, body.data) {
            (200, Some(data)) => Ok(data),
            (401 | 403, _) => Err(StorageError::Unauthorized),
            (code, _) => Err(StorageError::HttpStatus {
                status: code,
                message: format!("OpenList {what}: {}", body.message),
            }),
        }
    }

    /// Log in to the OpenList API. `None` for an account without a user name (guest access).
    async fn api_token(&self) -> Result<Option<String>, StorageError> {
        if self.username.is_empty() {
            return Ok(None);
        }
        let login: LoginData = self
            .api_call(
                self.control
                    .post(self.api_url("auth/login"))
                    .json(&serde_json::json!({
                        "username": self.username,
                        "password": self.password,
                    })),
                "login",
            )
            .await?;
        Ok(Some(login.token))
    }

    /// Where the account's files sit in the server's global tree. `/d/` paths are global.
    async fn api_base_path(&self, token: Option<&str>) -> Result<String, StorageError> {
        let Some(token) = token else {
            return Ok(String::new());
        };
        let me: MeData = self
            .api_call(
                self.control
                    .get(self.api_url("me"))
                    .header(header::AUTHORIZATION, token),
                "me",
            )
            .await?;
        Ok(me.base_path)
    }

    /// Whether this account can get download links signed: the API answers and accepts the
    /// credentials. Without that, encrypted archives still upload, but their links only
    /// work on devices that use the same account.
    pub async fn check_share_links(&self) -> Result<(), StorageError> {
        let token = self.api_token().await?;
        self.api_base_path(token.as_deref()).await.map(drop)
    }

    /// Build a browser-usable OpenList direct link (`/d/...?sign=...`) for an uploaded file.
    ///
    /// The `/d/` signature is an HMAC keyed with the OpenList *admin* token, so it must never
    /// be computed client-side. Instead we log in with the (scoped) WebDAV account and ask
    /// `/api/fs/get` for the server-computed `sign`. `/d/` paths are global, so the account's
    /// `base_path` (from `/api/me`) is prepended. The sign's lifetime follows the server's
    /// `link_expiration` setting (`0` = never expires; Lightning TTL cleanup deletes the file).
    ///
    /// The link is built from the site address with any credentials already removed.
    pub async fn direct_link(&self, remote_path: &str) -> Result<String, StorageError> {
        let token = self.api_token().await?;
        let base_path = self.api_base_path(token.as_deref()).await?;

        let user_path = format!(
            "/{}",
            self.dav_segments(remote_path).collect::<Vec<_>>().join("/")
        );
        let mut request = self
            .control
            .post(self.api_url("fs/get"))
            .json(&serde_json::json!({ "path": user_path }));
        if let Some(token) = &token {
            request = request.header(header::AUTHORIZATION, token);
        }
        let obj: FsGetData = self.api_call(request, "fs/get").await?;

        let segments = std::iter::once("d")
            .chain(base_path.split('/'))
            .chain(self.dav_segments(remote_path))
            .filter(|s| !s.is_empty());
        let mut url = join_url(&self.site, segments);
        if !obj.sign.is_empty() {
            url.query_pairs_mut().append_pair("sign", &obj.sign);
        }
        Ok(url.to_string())
    }

    /// Upload `body`, which is exactly `len` bytes, to `remote_path`.
    ///
    /// A streamed upload cannot have one time limit: a large file legitimately takes hours.
    /// Instead it is watched. If the server takes no bytes for `upload_idle`, or does not
    /// answer within [`OpenListTimeouts::upload_answer_for`] after the last one, it has
    /// stalled and the upload ends with a timeout.
    async fn put_stream<S>(
        &self,
        remote_path: &str,
        body: S,
        len: u64,
        progress: Option<ProgressFn>,
    ) -> Result<(), StorageError>
    where
        S: Stream<Item = io::Result<Bytes>> + Send + 'static,
    {
        let meter = Arc::new(UploadMeter::default());
        let counted = {
            let meter = meter.clone();
            body.inspect_ok(move |chunk| {
                let sent = meter.add(chunk.len() as u64);
                if let Some(progress) = &progress {
                    progress(sent.min(len), len);
                }
            })
        };
        let request = self
            .apply_auth(
                self.control
                    .put(self.remote_url(remote_path))
                    .header(header::CONTENT_LENGTH, len)
                    .body(reqwest::Body::wrap_stream(counted)),
            )
            .send();
        tokio::pin!(request);

        let tick = (self.timeouts.upload_idle / 4)
            .clamp(Duration::from_millis(20), Duration::from_secs(2));
        let resp = loop {
            tokio::select! {
                resp = &mut request => break resp?,
                () = tokio::time::sleep(tick) => {
                    let all_sent = meter.sent() >= len;
                    let (limit, what) = if all_sent {
                        (
                            self.timeouts.upload_answer_for(len),
                            "the server did not confirm the upload in time",
                        )
                    } else {
                        (self.timeouts.upload_idle, "the upload stalled")
                    };
                    if meter.idle() > limit {
                        return Err(StorageError::Io(io::Error::new(
                            io::ErrorKind::TimedOut,
                            what,
                        )));
                    }
                }
            }
        };
        check_write_status(refuse_redirect(resp)?).await
    }

    /// "Created" is not taken on trust: a proxy in between, or a full disk behind the
    /// server, can leave less than was sent. A link is only handed out for an object the
    /// server reports at its full size.
    async fn confirm_stored(&self, remote_path: &str, expected: u64) -> Result<(), StorageError> {
        match self.stat(remote_path).await? {
            None => Err(StorageError::Remote(
                "the server accepted the upload but does not have the file".into(),
            )),
            Some(RemoteObject { size: Some(stored) }) if stored != expected => Err(
                StorageError::Remote(format!("the server stored {stored} of {expected} bytes")),
            ),
            Some(_) => Ok(()),
        }
    }

    async fn upload_plain(
        &self,
        remote_path: &str,
        local_path: &Path,
        progress: Option<ProgressFn>,
    ) -> Result<u64, StorageError> {
        let len = tokio::fs::metadata(local_path).await?.len();
        let file = tokio::fs::File::open(local_path).await?;
        debug!(bytes = len, "uploading to OpenList");
        // `take`: a file that grows while it is read must not overrun the declared length.
        self.put_stream(
            remote_path,
            ReaderStream::new(file.take(len)),
            len,
            progress,
        )
        .await?;
        self.confirm_stored(remote_path, len).await?;
        Ok(len)
    }

    /// Encrypt `local_path` while uploading it. The ciphertext goes straight into the
    /// request, so no encrypted copy is ever written to disk; its length is known up front
    /// from the plain length.
    async fn upload_encrypted(
        &self,
        remote_path: &str,
        local_path: &Path,
        key: [u8; 32],
        progress: Option<ProgressFn>,
    ) -> Result<u64, StorageError> {
        /// Ciphertext waiting between the encryptor and the connection.
        const PIPE_BYTES: usize = 1024 * 1024;

        let plain_len = tokio::fs::metadata(local_path).await?.len();
        let cipher_len = encrypted_len(plain_len, DEFAULT_CHUNK_SIZE);
        let file = tokio::fs::File::open(local_path).await?;
        let (pipe_in, pipe_out) = tokio::io::duplex(PIPE_BYTES);
        let mut encrypting = AbortOnDrop(tokio::spawn(async move {
            encrypt_stream(file.take(plain_len), pipe_in, &key, DEFAULT_CHUNK_SIZE).await
        }));
        debug!(
            bytes = cipher_len,
            "uploading encrypted archive to OpenList"
        );

        let sent = self
            .put_stream(
                remote_path,
                ReaderStream::new(pipe_out),
                cipher_len,
                progress,
            )
            .await;
        // The request is over, so the encryptor has either finished or lost its reader.
        let encrypted = (&mut encrypting.0).await;
        match (sent, encrypted) {
            // Reading the source failed: that is the cause, whatever the request then said.
            (_, Ok(Err(CipherError::Io(err)))) if err.kind() != io::ErrorKind::BrokenPipe => {
                return Err(StorageError::Io(err))
            }
            (Err(err), _) => return Err(err),
            (Ok(()), Ok(Ok(written))) if written == cipher_len => {}
            (Ok(()), Ok(Ok(_))) => {
                return Err(StorageError::Io(io::Error::other(
                    "the file changed while it was being uploaded",
                )))
            }
            (Ok(()), Ok(Err(err))) => return Err(err.into()),
            (Ok(()), Err(join)) => return Err(StorageError::Io(io::Error::other(join))),
        }
        self.confirm_stored(remote_path, cipher_len).await?;
        Ok(cipher_len)
    }

    /// Archive local file(s)/folder(s) to OpenList in either E2EE zero-knowledge mode
    /// or PlainDirect mode (for OpenList direct link / browser download).
    ///
    /// A single file is uploaded as it is; anything else is packed into a ZIP in `temp_dir`
    /// first. That ZIP holds plaintext and is removed however this ends, including when the
    /// returned future is dropped. If the upload or what follows it fails, what reached the
    /// server is deleted again.
    pub async fn archive_paths(
        &self,
        share_id: Uuid,
        paths: &[PathBuf],
        encryption: ArchiveEncryption,
        temp_dir: &Path,
        progress: Option<ArchiveProgressFn>,
    ) -> Result<ArchivedShare, StorageError> {
        let Some(first) = paths.first() else {
            return Err(StorageError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "no paths provided",
            )));
        };
        tokio::fs::create_dir_all(temp_dir).await?;
        let first_meta = tokio::fs::metadata(first).await?;
        let is_zip = !(paths.len() == 1 && first_meta.is_file());
        let name = payload_name(share_id, paths, is_zip);

        let payload = if !is_zip {
            Payload {
                path: first.clone(),
                name,
                is_zip: false,
                plain_bytes: first_meta.len(),
                file_count: 1,
                _temp: None,
            }
        } else {
            let zip = TempPath::new(temp_dir.join(format!("{share_id}.zip")));
            let cancel = Arc::new(AtomicBool::new(false));
            // Packing runs on a blocking thread, which a dropped future does not stop.
            let _stop_when_dropped = CancelOnDrop(cancel.clone());
            let job = {
                let (paths, dest) = (paths.to_vec(), zip.path().to_path_buf());
                let progress = progress.clone();
                move || {
                    let total = total_file_bytes(&paths);
                    let report = |done: u64| {
                        if let Some(progress) = &progress {
                            progress(ArchivePhase::Packing, done, total.max(done));
                        }
                    };
                    pack_paths_to_zip_with(
                        &paths,
                        &dest,
                        PackControl {
                            cancel: Some(&cancel),
                            progress: Some(&report),
                        },
                    )
                }
            };
            let summary = tokio::task::spawn_blocking(job)
                .await
                .map_err(|err| StorageError::Zip(err.to_string()))??;
            Payload {
                path: zip.path().to_path_buf(),
                name,
                is_zip: true,
                plain_bytes: summary.bytes,
                file_count: summary.files,
                _temp: Some(zip),
            }
        };

        self.ensure_dir("").await?;
        match self
            .upload_payload(share_id, &payload, encryption, progress)
            .await
        {
            Ok(archived) => Ok(archived),
            Err(err) => {
                // Nothing will ever point at whatever part of this the server kept.
                if let Err(cleanup) = self
                    .delete(&remote_delete_target(share_id, encryption))
                    .await
                {
                    warn!(
                        share_id = %share_id,
                        kind = cleanup.kind(),
                        "could not remove a failed upload from OpenList"
                    );
                }
                Err(err)
            }
        }
    }

    async fn upload_payload(
        &self,
        share_id: Uuid,
        payload: &Payload,
        encryption: ArchiveEncryption,
        progress: Option<ArchiveProgressFn>,
    ) -> Result<ArchivedShare, StorageError> {
        let payload_bytes = tokio::fs::metadata(&payload.path).await?.len();
        let upload_progress: Option<ProgressFn> = progress.map(|progress| {
            Arc::new(move |done, total| progress(ArchivePhase::Uploading, done, total))
                as ProgressFn
        });
        match encryption {
            ArchiveEncryption::E2ee => {
                let key = generate_key();
                let remote_path = format!("{share_id}.lenc");
                let uploaded_bytes = self
                    .upload_encrypted(&remote_path, &payload.path, key, upload_progress)
                    .await?;
                // The signed address is what lets someone without this OpenList account
                // download the (still encrypted) object. Not every account can get one
                // (the API may be unreachable or refuse the login); the archive is then
                // still good for the user's own devices.
                let fetch_url = match self.direct_link(&remote_path).await {
                    Ok(url) => Some(url),
                    Err(err) => {
                        warn!(
                            share_id = %share_id,
                            kind = err.kind(),
                            "OpenList did not sign a download address; the link will only \
                             work with this OpenList account"
                        );
                        None
                    }
                };
                Ok(ArchivedShare {
                    ticket: LightningTicket::OpenListE2ee {
                        share_id,
                        remote_path: remote_path.clone(),
                        key_b64: encode_key(&key),
                        file_name: payload.name.clone(),
                        is_zip: payload.is_zip,
                        total_bytes: payload_bytes,
                        fetch_url: fetch_url.clone(),
                    },
                    remote_path,
                    public_url: fetch_url,
                    name: payload.name.clone(),
                    plain_bytes: payload.plain_bytes,
                    uploaded_bytes,
                    file_count: payload.file_count,
                })
            }
            ArchiveEncryption::PlainDirect => {
                let remote_path = format!("{share_id}/{}", payload.name);
                self.ensure_dir(&share_id.to_string()).await?;
                let uploaded_bytes = self
                    .upload_plain(&remote_path, &payload.path, upload_progress)
                    .await?;
                // A raw WebDAV URL needs credentials, so it is useless to the recipient:
                // without a signed link there is no share.
                let download_url = self.direct_link(&remote_path).await?;
                Ok(ArchivedShare {
                    ticket: LightningTicket::OpenListDirect {
                        share_id,
                        download_url: download_url.clone(),
                        file_name: payload.name.clone(),
                        total_bytes: payload_bytes,
                    },
                    remote_path,
                    public_url: Some(download_url),
                    name: payload.name.clone(),
                    plain_bytes: payload.plain_bytes,
                    uploaded_bytes,
                    file_count: payload.file_count,
                })
            }
        }
    }

    /// Download and decrypt an `OpenListE2ee` share from this account into `req.dest_dir`,
    /// continuing a partial download left by an earlier attempt.
    pub async fn download_e2ee_archive(
        &self,
        remote_path: &str,
        req: &E2eeDownload<'_>,
    ) -> Result<ReceivedArchive, StorageError> {
        let credentials = (!self.username.is_empty() || !self.password.is_empty())
            .then_some((self.username.as_str(), self.password.as_str()));
        receive_e2ee(
            Ciphertext {
                client: &self.download,
                url: self.remote_url(remote_path),
                basic_auth: credentials,
                from_link: false,
                cache_key: format!("dav\n{}\n{remote_path}", self.origin_id()),
            },
            req,
        )
        .await
    }

    /// SyncClipboard-compatible WebDAV clipboard push (`SyncClipboard.json` + optional `/file/`).
    pub async fn push_sync_clipboard(
        &self,
        profile: &SyncClipboardProfileJson,
        binary_data: Option<Vec<u8>>,
    ) -> Result<(), StorageError> {
        self.ensure_dir("clipboard").await?;
        if let Some(bytes) = binary_data {
            self.ensure_dir("clipboard/file").await?;
            self.upload_bytes(&format!("clipboard/file/{}", profile.data_name), bytes)
                .await?;
        }
        let json = serde_json::to_vec_pretty(profile)?;
        self.upload_bytes("clipboard/SyncClipboard.json", json)
            .await?;
        Ok(())
    }

    /// SyncClipboard-compatible WebDAV clipboard pull.
    pub async fn pull_sync_clipboard(
        &self,
    ) -> Result<Option<(SyncClipboardProfileJson, Option<Vec<u8>>)>, StorageError> {
        let json_bytes = match self.download_bytes("clipboard/SyncClipboard.json").await {
            Ok(b) => b,
            Err(StorageError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let profile: SyncClipboardProfileJson = serde_json::from_slice(&json_bytes)?;
        let bin = if profile.has_data && !profile.data_name.is_empty() {
            Some(
                self.download_bytes(&format!("clipboard/file/{}", profile.data_name))
                    .await?,
            )
        } else {
            None
        };
        Ok(Some((profile, bin)))
    }
}

/// The name receivers see for an archive of `paths`: a single file keeps its name, a folder
/// becomes `<folder>.zip`, several items `lightning-<share id>.zip`. Looks at the file
/// system, so a caller can show the same name before the archive exists.
pub fn archive_name(share_id: Uuid, paths: &[PathBuf]) -> String {
    let is_zip = match paths {
        [only] => !std::fs::metadata(only).is_ok_and(|meta| meta.is_file()),
        _ => true,
    };
    payload_name(share_id, paths, is_zip)
}

fn payload_name(share_id: Uuid, paths: &[PathBuf], is_zip: bool) -> String {
    let name_of = |path: &Path, fallback: &str| {
        path.file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| fallback.into())
    };
    match paths {
        [only] if !is_zip => name_of(only, "file.bin"),
        [only] => format!("{}.zip", name_of(only, "archive")),
        _ => format!("lightning-{share_id}.zip"),
    }
}

/// What gets uploaded for a share: the single file itself, or a ZIP of the selection.
struct Payload {
    path: PathBuf,
    name: String,
    is_zip: bool,
    plain_bytes: u64,
    file_count: u32,
    /// The packed ZIP, which holds plaintext: removed when the payload is dropped.
    _temp: Option<TempPath>,
}

/// Counts what an upload has handed to the connection, and when it last did.
struct UploadMeter {
    sent: AtomicU64,
    started: Instant,
    /// Milliseconds after `started` at which bytes were last taken.
    last_ms: AtomicU64,
}

impl Default for UploadMeter {
    fn default() -> Self {
        Self {
            sent: AtomicU64::new(0),
            started: Instant::now(),
            last_ms: AtomicU64::new(0),
        }
    }
}

impl UploadMeter {
    fn add(&self, bytes: u64) -> u64 {
        let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_ms.store(elapsed, Ordering::Relaxed);
        self.sent.fetch_add(bytes, Ordering::Relaxed) + bytes
    }

    fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    fn idle(&self) -> Duration {
        let last = Duration::from_millis(self.last_ms.load(Ordering::Relaxed));
        self.started.elapsed().saturating_sub(last)
    }
}

/// Stops a spawned task when its owner is dropped.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `base` with `segments` appended as percent-encoded path segments, so file names
/// containing `#`, `?`, `%` or spaces stay intact.
fn join_url<'a>(base: &Url, segments: impl IntoIterator<Item = &'a str>) -> Url {
    let mut url = base.clone();
    // Cannot fail: every base here went through `parse_configured_url`, which only lets
    // http(s) URLs through, and those always have path segments.
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty().extend(segments);
    }
    url
}

fn without_last_segment(mut url: Url, segment: &str) -> Url {
    let is_last = url.path_segments().and_then(|mut s| s.next_back()) == Some(segment);
    if is_last {
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop();
        }
    }
    url
}

/// A redirect is an answer to report, not an instruction to follow: see the module docs.
fn refuse_redirect(resp: Response) -> Result<Response, StorageError> {
    if !resp.status().is_redirection() {
        return Ok(resp);
    }
    let target = resp
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| resp.url().join(location).ok())
        // Only where it leads, not the whole address.
        .map(|url| origin_of(&url));
    Err(StorageError::HttpStatus {
        status: resp.status().as_u16(),
        message: match target {
            Some(target) => format!(
                "the server redirects to {target}; set the OpenList address to where the \
                 server really is"
            ),
            None => "the server answered with a redirect".into(),
        },
    })
}

async fn check_write_status(resp: Response) -> Result<(), StorageError> {
    match resp.status() {
        s if s.is_success() => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
        _ => Err(status_error(resp).await),
    }
}

/// The value of the first `getcontentlength` property in a `PROPFIND` answer, whatever
/// namespace prefix the server uses for it.
fn content_length_from_propfind(body: &str) -> Option<u64> {
    const PROPERTY: &str = "getcontentlength";
    let lower = body.to_ascii_lowercase();
    let after_name = &lower[lower.find(PROPERTY)? + PROPERTY.len()..];
    let tag_end = after_name.find('>')?;
    if after_name[..tag_end].trim_end().ends_with('/') {
        // `<D:getcontentlength/>`: the property exists but has no value.
        return None;
    }
    let value = &after_name[tag_end + 1..];
    value[..value.find('<')?].trim().parse().ok()
}

#[async_trait]
impl StorageBackend for OpenListWebDavBackend {
    /// Check that the address is a WebDAV folder this account can use, creating the
    /// configured folder if it is not there yet.
    async fn test_connection(&self) -> Result<(), StorageError> {
        let url = self.remote_url("");
        let mut created = false;
        loop {
            let resp = self.propfind(url.clone()).await?;
            return match resp.status() {
                // Only this answer proves a WebDAV server: a web page at the same
                // address answers 200 to anything.
                StatusCode::MULTI_STATUS => Ok(()),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
                StatusCode::NOT_FOUND if !created => {
                    // The folder may simply not exist yet.
                    self.ensure_dir("").await?;
                    created = true;
                    continue;
                }
                status if status.is_success() => Err(StorageError::Remote(
                    "the address answers, but not as a WebDAV folder; the OpenList address \
                     usually ends in /dav"
                        .into(),
                )),
                _ => Err(status_error(resp).await),
            };
        }
    }

    async fn ensure_dir(&self, remote_dir: &str) -> Result<(), StorageError> {
        let mkcol = Method::from_bytes(b"MKCOL").expect("a valid method name");
        let segments: Vec<&str> = self.dav_segments(remote_dir).collect();

        for depth in 1..=segments.len() {
            let url = join_url(&self.endpoint, segments[..depth].iter().copied());
            let resp = self
                .apply_auth(self.control.request(mkcol.clone(), url.clone()))
                .timeout(self.timeouts.control)
                .send()
                .await?;
            match resp.status() {
                // Created, or there already (405; some servers say 409 or plain success).
                StatusCode::CREATED
                | StatusCode::OK
                | StatusCode::NO_CONTENT
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::CONFLICT => {}
                // "It exists, and its address ends in a slash" is how some servers say
                // the folder is there. Any other redirect is refused like everywhere else.
                status if status.is_redirection() && redirects_to_itself(&resp, &url) => {}
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    return Err(StorageError::Unauthorized);
                }
                _ => return Err(status_error(refuse_redirect(resp)?).await),
            }
        }
        Ok(())
    }

    async fn upload_bytes(
        &self,
        remote_path: &str,
        data: Vec<u8>,
    ) -> Result<UploadReceipt, StorageError> {
        let len = data.len() as u64;
        let resp = self
            .send_control(self.control.put(self.remote_url(remote_path)).body(data))
            .await?;
        check_write_status(resp).await?;
        Ok(UploadReceipt {
            remote_path: remote_path.to_string(),
            public_url: None,
            bytes_uploaded: len,
        })
    }

    async fn upload_file(
        &self,
        remote_path: &str,
        local_path: &Path,
    ) -> Result<UploadReceipt, StorageError> {
        let bytes_uploaded = self.upload_plain(remote_path, local_path, None).await?;
        Ok(UploadReceipt {
            remote_path: remote_path.to_string(),
            public_url: None,
            bytes_uploaded,
        })
    }

    async fn download_bytes(&self, remote_path: &str) -> Result<Vec<u8>, StorageError> {
        let resp = self
            .apply_auth(self.download.get(self.remote_url(remote_path)))
            .timeout(self.timeouts.control)
            .send()
            .await?;
        match resp.status() {
            s if s.is_success() => Ok(resp.bytes().await?.to_vec()),
            StatusCode::NOT_FOUND => Err(StorageError::NotFound(remote_path.to_string())),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
            _ => Err(status_error(resp).await),
        }
    }

    /// Delete an object, or a folder with everything in it. Succeeds only when it is gone:
    /// already missing counts, and a server that says "deleted" is asked again whether the
    /// object is really no longer there.
    async fn delete(&self, remote_path: &str) -> Result<(), StorageError> {
        if remote_path.split('/').all(str::is_empty) {
            // That would be the whole drop folder, with everyone's shares in it.
            return Err(StorageError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to delete the storage folder itself",
            )));
        }
        let resp = self
            .send_control(self.control.delete(self.remote_url(remote_path)))
            .await?;
        match resp.status() {
            StatusCode::NOT_FOUND => return Ok(()),
            s if s.is_success() => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(StorageError::Unauthorized)
            }
            _ => return Err(status_error(resp).await),
        }
        match self.stat(remote_path).await? {
            None => Ok(()),
            Some(_) => Err(StorageError::Remote(
                "the server accepted the delete, but the object is still there".into(),
            )),
        }
    }
}

/// Whether a redirect only adds a trailing slash to the address that was asked for.
fn redirects_to_itself(resp: &Response, asked: &Url) -> bool {
    resp.headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| asked.join(location).ok())
        .is_some_and(|target| {
            same_origin(&target, asked)
                && target.path().trim_end_matches('/') == asked.path().trim_end_matches('/')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{MockOpenList, MOCK_BASE_PATH, MOCK_PASSWORD, MOCK_SIGN, MOCK_USER};
    use crate::{fetch_e2ee_archive, ExtractLimits, FetchAccess};
    use std::sync::Mutex;
    use tempfile::tempdir;

    /// Short enough that a test about a stalled server takes a fraction of a second.
    fn quick() -> OpenListTimeouts {
        let short = Duration::from_millis(400);
        OpenListTimeouts {
            connect: Duration::from_secs(5),
            control: short,
            read_idle: short,
            upload_idle: short,
            upload_answer: short,
        }
    }

    fn backend(mock: &MockOpenList) -> OpenListWebDavBackend {
        OpenListWebDavBackend::with_timeouts(&mock.config(), quick()).unwrap()
    }

    /// Fetching from the mock, which listens on 127.0.0.1.
    fn local_fetch() -> FetchAccess {
        FetchAccess {
            policy: FetchPolicy {
                allow_local_hosts: true,
            },
            proxy_url: None,
            timeouts: quick(),
        }
    }

    /// The fields of an E2EE link.
    #[derive(Debug, Clone)]
    struct Link {
        share_id: Uuid,
        remote_path: String,
        key_b64: String,
        file_name: String,
        is_zip: bool,
        total_bytes: u64,
        fetch_url: Option<String>,
    }

    impl Link {
        fn of(ticket: &LightningTicket) -> Self {
            match ticket.clone() {
                LightningTicket::OpenListE2ee {
                    share_id,
                    remote_path,
                    key_b64,
                    file_name,
                    is_zip,
                    total_bytes,
                    fetch_url,
                } => Self {
                    share_id,
                    remote_path,
                    key_b64,
                    file_name,
                    is_zip,
                    total_bytes,
                    fetch_url,
                },
                other => panic!("unexpected ticket: {other:?}"),
            }
        }

        fn request<'a>(&'a self, dest: &'a Path, tmp: &'a Path) -> E2eeDownload<'a> {
            E2eeDownload {
                share_id: self.share_id,
                key_b64: &self.key_b64,
                file_name: &self.file_name,
                is_zip: self.is_zip,
                total_bytes: self.total_bytes,
                dest_dir: dest,
                temp_dir: tmp,
                limits: ExtractLimits::default(),
                progress: None,
            }
        }

        fn stored_at(&self) -> String {
            format!("lightning-drop/{}", self.remote_path)
        }
    }

    /// Put an encrypted object on the mock as if a sender had uploaded `plain`.
    async fn remote_object(mock: &MockOpenList, file_name: &str, plain: &[u8]) -> Link {
        let key = generate_key();
        let mut encrypted = Vec::new();
        encrypt_stream(plain, &mut encrypted, &key, 1024)
            .await
            .unwrap();
        let share_id = Uuid::new_v4();
        let link = Link {
            share_id,
            remote_path: format!("{share_id}.lenc"),
            key_b64: encode_key(&key),
            file_name: file_name.into(),
            is_zip: false,
            total_bytes: plain.len() as u64,
            fetch_url: None,
        };
        mock.put_file(&link.stored_at(), encrypted);
        link
    }

    fn names(dir: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn is_timeout(err: &StorageError) -> bool {
        match err {
            StorageError::Network(err) => err.is_timeout(),
            StorageError::Io(err) => err.kind() == io::ErrorKind::TimedOut,
            _ => false,
        }
    }

    #[tokio::test]
    async fn openlist_e2ee_archive_resume_and_cleanup() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        backend.test_connection().await.unwrap();

        let src = tempdir().unwrap();
        let folder = src.path().join("docs_pack");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("hello.txt"), b"OpenList E2EE payload!").unwrap();

        let tmp = tempdir().unwrap();
        let share_id = Uuid::new_v4();
        let archived = backend
            .archive_paths(
                share_id,
                &[folder],
                ArchiveEncryption::E2ee,
                tmp.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(archived.name, "docs_pack.zip");
        assert_eq!(archived.plain_bytes, 22);
        assert_eq!(archived.file_count, 1);
        // Neither the packed ZIP nor any encrypted copy is left on this machine.
        assert!(names(tmp.path()).is_empty(), "{:?}", names(tmp.path()));

        // The remote bytes are encrypted: the plaintext must not appear on the server.
        let link = Link::of(&archived.ticket);
        let raw_remote = mock.file(&link.stored_at()).unwrap();
        assert_eq!(raw_remote.len() as u64, archived.uploaded_bytes);
        assert!(raw_remote.starts_with(b"LENC"));
        assert!(!raw_remote
            .windows(b"OpenList E2EE".len())
            .any(|w| w == b"OpenList E2EE"));

        // A download that broke off after 32 bytes is continued, not started over.
        let out_dir = tempdir().unwrap();
        let first_try = backend
            .download_e2ee_archive(&link.remote_path, &link.request(out_dir.path(), tmp.path()))
            .await
            .unwrap();
        drop(first_try);
        let part = names(tmp.path());
        assert!(
            part.is_empty(),
            "the finished download is removed: {part:?}"
        );

        // Find out the part file's name by letting a download fail half way.
        mock.set(|m| m.stall = true);
        let _ = backend
            .download_e2ee_archive(&link.remote_path, &link.request(out_dir.path(), tmp.path()))
            .await
            .unwrap_err();
        mock.set(|m| m.stall = false);
        let part_name = format!(
            "{}.part",
            blake3_hex(
                format!(
                    "{share_id}\ndav\n{}\n{}",
                    backend.origin_id(),
                    link.remote_path
                )
                .as_bytes()
            )
        );
        std::fs::write(tmp.path().join(&part_name), &raw_remote[..32]).unwrap();
        mock.forget_requests();

        let out_dir = tempdir().unwrap();
        let received = backend
            .download_e2ee_archive(&link.remote_path, &link.request(out_dir.path(), tmp.path()))
            .await
            .unwrap();
        assert_eq!(received.paths, [out_dir.path().join("docs_pack/hello.txt")]);
        assert_eq!(
            std::fs::read(&received.paths[0]).unwrap(),
            b"OpenList E2EE payload!"
        );
        assert_eq!(received.bytes, 22);
        let ranges: Vec<_> = mock
            .requests()
            .into_iter()
            .filter(|r| r.method == "GET")
            .map(|r| r.range)
            .collect();
        assert_eq!(ranges, [Some("bytes=32-".to_string())]);
        // Nothing but the result in the destination, nothing at all in the temp folder.
        assert_eq!(names(out_dir.path()), ["docs_pack"]);
        assert!(names(tmp.path()).is_empty());

        backend.delete(&link.remote_path).await.unwrap();
        assert!(mock.file(&link.stored_at()).is_none());
    }

    #[tokio::test]
    async fn plain_direct_uses_server_sign_and_global_path() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);

        let src = tempdir().unwrap();
        let file = src.path().join("a b#中%.txt");
        std::fs::write(&file, b"direct payload").unwrap();
        let tmp = tempdir().unwrap();
        let share_id = Uuid::new_v4();
        let archived = backend
            .archive_paths(
                share_id,
                &[file],
                ArchiveEncryption::PlainDirect,
                tmp.path(),
                None,
            )
            .await
            .unwrap();

        // File name with `#` / `%` / space survives the WebDAV PUT unchanged.
        let stored_key = format!("lightning-drop/{share_id}/a b#中%.txt");
        assert_eq!(mock.file(&stored_key).unwrap(), b"direct payload");
        assert_eq!(archived.remote_path, format!("{share_id}/a b#中%.txt"));
        // fs/get is asked with the path relative to the user's base_path.
        let fs_get: Vec<_> = mock
            .requests()
            .into_iter()
            .filter(|r| r.path == "/api/fs/get")
            .map(|r| serde_json::from_str::<serde_json::Value>(&r.body).unwrap())
            .collect();
        assert_eq!(
            fs_get,
            [serde_json::json!({ "path": format!("/{stored_key}") })]
        );

        let LightningTicket::OpenListDirect { download_url, .. } = &archived.ticket else {
            panic!("unexpected ticket: {:?}", archived.ticket);
        };
        let expected = format!(
            "{}/d{MOCK_BASE_PATH}/lightning-drop/{share_id}/a%20b%23%E4%B8%AD%25.txt?sign=AbC-_x%3D%3A0",
            mock.base_url()
        );
        assert_eq!(download_url, &expected);
        assert_eq!(archived.public_url.as_deref(), Some(expected.as_str()));
        // The query decodes back to the exact server-issued sign.
        let parsed = Url::parse(download_url).unwrap();
        let sign = parsed.query_pairs().find(|(k, _)| k == "sign").unwrap().1;
        assert_eq!(sign, MOCK_SIGN);
    }

    #[tokio::test]
    async fn plain_direct_login_failure_removes_orphan_upload() {
        let mock = MockOpenList::start().await;
        mock.set(|m| m.refuse_api_login = true);
        let backend = backend(&mock);

        let src = tempdir().unwrap();
        let file = src.path().join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        let tmp = tempdir().unwrap();
        let err = backend
            .archive_paths(
                Uuid::new_v4(),
                &[file],
                ArchiveEncryption::PlainDirect,
                tmp.path(),
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("password is incorrect"), "{err}");
        // Neither the file nor the folder the share got for itself is left.
        assert!(mock.file_paths().is_empty());
        assert_eq!(mock.dir_paths(), ["lightning-drop"]);
    }

    /// An account that may use WebDAV but not the API still gets its encrypted archive; the
    /// link just carries no public address.
    #[tokio::test]
    async fn an_encrypted_archive_does_not_need_a_signed_link() {
        let mock = MockOpenList::start().await;
        mock.set(|m| m.refuse_api_login = true);
        let backend = backend(&mock);
        let src = tempdir().unwrap();
        let file = src.path().join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        let tmp = tempdir().unwrap();
        let archived = backend
            .archive_paths(
                Uuid::new_v4(),
                &[file],
                ArchiveEncryption::E2ee,
                tmp.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(archived.public_url, None);
        let link = Link::of(&archived.ticket);
        assert_eq!(link.fetch_url, None);
        assert!(mock.file(&link.stored_at()).is_some());
    }

    #[test]
    fn site_url_derivation() {
        let mut cfg = OpenListConfig {
            endpoint_url: "https://ol.example.com/dav/".into(),
            ..Default::default()
        };
        let b = OpenListWebDavBackend::new(&cfg).unwrap();
        assert_eq!(b.site.as_str(), "https://ol.example.com/");
        assert_eq!(
            b.api_url("auth/login").as_str(),
            "https://ol.example.com/api/auth/login"
        );

        // Legacy `/d` suffix in public_base_url is tolerated.
        cfg.public_base_url = Some("https://cdn.example.com/alist/d/".into());
        let b = OpenListWebDavBackend::new(&cfg).unwrap();
        assert_eq!(b.site.as_str(), "https://cdn.example.com/alist");
        assert_eq!(
            b.api_url("me").as_str(),
            "https://cdn.example.com/alist/api/me"
        );
        assert_eq!(
            b.build_remote_url("x y/z.lenc"),
            "https://ol.example.com/dav/x%20y/z.lenc"
        );
    }

    #[tokio::test]
    async fn sync_clipboard_webdav_profile_roundtrip() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        backend.test_connection().await.unwrap();
        assert!(backend.pull_sync_clipboard().await.unwrap().is_none());

        let prof = SyncClipboardProfileJson::from_text(
            "outside-lan clipboard".into(),
            lightning_crypto::blake3_hex(b"outside-lan clipboard"),
        );
        backend.push_sync_clipboard(&prof, None).await.unwrap();

        let (pulled, bin) = backend.pull_sync_clipboard().await.unwrap().unwrap();
        assert_eq!(pulled.text, "outside-lan clipboard");
        assert!(bin.is_none());
    }

    /// `nas.local:5244/dav` parses as a URL with the scheme `nas.local`. It used to be
    /// accepted and then panic on first use.
    #[test]
    fn an_address_that_is_not_http_is_invalid_config_not_a_panic() {
        let with_endpoint = |endpoint: &str| OpenListConfig {
            endpoint_url: endpoint.into(),
            ..Default::default()
        };
        for typo in [
            "localhost:5244/dav",
            "nas.local:5244/dav",
            "alist.example.com:5244/dav",
            "mailto:x@y",
            "ftp://host/dav",
            "file:///etc",
        ] {
            let err = OpenListWebDavBackend::new(&with_endpoint(typo))
                .err()
                .unwrap_or_else(|| panic!("{typo} was accepted"));
            assert!(matches!(err, StorageError::InvalidUrl(_)), "{typo}: {err}");
            // Settings can refuse the value before it is ever saved.
            let err = with_endpoint(typo).validate().unwrap_err();
            assert!(matches!(err, StorageError::InvalidUrl(_)), "{typo}: {err}");
        }
        // The same goes for the optional site address and the proxy.
        let mut cfg = with_endpoint("https://alist.example.com/dav");
        cfg.validate().unwrap();
        cfg.public_base_url = Some("alist.example.com:5244".into());
        assert!(matches!(
            OpenListWebDavBackend::new(&cfg).err(),
            Some(StorageError::InvalidUrl(_))
        ));
        assert!(matches!(cfg.validate(), Err(StorageError::InvalidUrl(_))));
        cfg.public_base_url = None;
        cfg.proxy_url = Some("not a proxy".into());
        assert!(matches!(
            OpenListWebDavBackend::new(&cfg).err(),
            Some(StorageError::InvalidUrl(_))
        ));
        assert!(matches!(cfg.validate(), Err(StorageError::InvalidUrl(_))));
        // Not configuring OpenList at all is a valid choice.
        with_endpoint("  ").validate().unwrap();
        assert!(matches!(
            OpenListWebDavBackend::new(&with_endpoint("  ")).err(),
            Some(StorageError::NotConfigured)
        ));
    }

    #[test]
    fn cleartext_http_is_only_accepted_on_the_local_network_or_when_allowed() {
        let cfg = |endpoint: &str| OpenListConfig {
            endpoint_url: endpoint.into(),
            username: "u".into(),
            password: "secret".into(),
            ..Default::default()
        };
        // On the internet the password would travel unencrypted.
        let err = OpenListWebDavBackend::new(&cfg("http://alist.example.com/dav"))
            .err()
            .expect("public http must be refused");
        assert!(matches!(err, StorageError::InvalidUrl(_)), "{err}");
        assert!(!err.to_string().contains("secret"));

        // The site address is where the password is posted for a link: same rule.
        let mut split = cfg("https://alist.example.com/dav");
        split.public_base_url = Some("http://alist.example.com".into());
        assert!(OpenListWebDavBackend::new(&split).is_err());

        // A home server is fine, and the backend says that it is unencrypted.
        for local in [
            "http://192.168.1.10:5244/dav",
            "http://nas.local:5244/dav",
            "http://nas:5244/dav",
            "http://127.0.0.1:5244/dav",
        ] {
            let backend = OpenListWebDavBackend::new(&cfg(local)).unwrap();
            assert!(backend.uses_cleartext_http(), "{local}");
        }
        let https = OpenListWebDavBackend::new(&cfg("https://alist.example.com/dav")).unwrap();
        assert!(!https.uses_cleartext_http());

        // The user can accept the risk explicitly.
        let mut allowed = cfg("http://alist.example.com/dav");
        allowed.allow_insecure_http = true;
        assert!(OpenListWebDavBackend::new(&allowed)
            .unwrap()
            .uses_cleartext_http());
    }

    #[test]
    fn the_insecure_http_switch_is_only_written_when_it_is_on() {
        let mut cfg = OpenListConfig::default();
        let off = serde_json::to_value(&cfg).unwrap();
        assert!(off.get("allow_insecure_http").is_none());
        cfg.allow_insecure_http = true;
        let on = serde_json::to_value(&cfg).unwrap();
        assert_eq!(on["allow_insecure_http"], true);
        let back: OpenListConfig = serde_json::from_value(on).unwrap();
        assert!(back.allow_insecure_http);
    }

    /// `http://user:pass@host/dav` is a common way to write a WebDAV address. The password
    /// used to be copied into every public link.
    #[tokio::test]
    async fn credentials_in_the_address_authenticate_but_never_reach_a_link() {
        let mock = MockOpenList::start().await;
        let cfg = OpenListConfig {
            endpoint_url: format!("http://{MOCK_USER}:{MOCK_PASSWORD}@{}/dav", mock.addr),
            base_dir: "lightning-drop".into(),
            ..Default::default()
        };
        let backend = OpenListWebDavBackend::with_timeouts(&cfg, quick()).unwrap();
        // The mock only accepts the right credentials: they were taken from the address.
        backend.test_connection().await.unwrap();

        let src = tempdir().unwrap();
        let file = src.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let tmp = tempdir().unwrap();
        for encryption in [ArchiveEncryption::PlainDirect, ArchiveEncryption::E2ee] {
            let archived = backend
                .archive_paths(
                    Uuid::new_v4(),
                    std::slice::from_ref(&file),
                    encryption,
                    tmp.path(),
                    None,
                )
                .await
                .unwrap();
            let public = archived.public_url.expect("a signed link");
            let url = Url::parse(&public).unwrap();
            assert_eq!(url.username(), "");
            assert_eq!(url.password(), None);
            assert!(!public.contains(MOCK_PASSWORD), "{public}");
            let ticket = serde_json::to_string(&archived.ticket).unwrap();
            assert!(!ticket.contains(&format!("{MOCK_USER}:")), "{ticket}");
        }
        assert!(!backend.build_remote_url("x").contains(MOCK_PASSWORD));
    }

    /// DELETE, MKCOL, PROPFIND and PUT used to follow a redirect with the method kept, and
    /// reported success for whatever the other server answered; the login was replayed there
    /// with the password in its body.
    #[tokio::test]
    async fn requests_with_credentials_are_never_redirected() {
        let mock = MockOpenList::start().await;
        let elsewhere = MockOpenList::start().await;
        let backend = backend(&mock);
        backend.test_connection().await.unwrap();
        let object = remote_object(&mock, "a.bin", b"data").await;
        mock.forget_requests();

        for status in [302u16, 307, 308] {
            mock.set(|m| {
                m.redirect_to = Some(elsewhere.base_url());
                m.redirect_status = Some(status);
            });
            let redirected = |err: StorageError| match err {
                StorageError::HttpStatus {
                    status: got,
                    message,
                } => {
                    assert_eq!(got, status);
                    // Names where it leads, so the user can fix the address ...
                    assert!(message.contains(&elsewhere.base_url()), "{message}");
                    // ... but not the path, which names the storage folder.
                    assert!(!message.contains("lightning-drop"), "{message}");
                }
                other => panic!("{status}: expected a redirect error, got {other}"),
            };
            redirected(backend.test_connection().await.unwrap_err());
            redirected(backend.ensure_dir("sub").await.unwrap_err());
            redirected(backend.delete(&object.remote_path).await.unwrap_err());
            redirected(backend.stat(&object.remote_path).await.unwrap_err());
            redirected(
                backend
                    .upload_bytes("x.bin", b"body".to_vec())
                    .await
                    .unwrap_err(),
            );
            redirected(backend.direct_link(&object.remote_path).await.unwrap_err());
            redirected(backend.check_share_links().await.unwrap_err());
        }
        // Nothing was sent to the other server: no request, so no password and no token.
        assert_eq!(elsewhere.requests(), []);
        // And the object the "successful" delete used to report gone is still there.
        mock.set(|m| m.redirect_to = None);
        assert!(mock.file(&object.stored_at()).is_some());
    }

    #[tokio::test]
    async fn a_server_that_stops_answering_ends_in_a_timeout() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        backend.test_connection().await.unwrap();
        let object = remote_object(&mock, "a.bin", b"data").await;
        let tmp = tempdir().unwrap();
        let out = tempdir().unwrap();
        let src = tempdir().unwrap();
        let small = src.path().join("small.txt");
        std::fs::write(&small, b"small").unwrap();

        mock.set(|m| m.stall = true);
        let started = Instant::now();
        let err = backend.test_connection().await.unwrap_err();
        assert!(is_timeout(&err), "test_connection: {err}");
        let err = backend.delete(&object.remote_path).await.unwrap_err();
        assert!(is_timeout(&err), "delete: {err}");
        let err = backend.direct_link(&object.remote_path).await.unwrap_err();
        assert!(is_timeout(&err), "direct_link: {err}");
        let err = backend
            .download_e2ee_archive(&object.remote_path, &object.request(out.path(), tmp.path()))
            .await
            .unwrap_err();
        assert!(is_timeout(&err), "download: {err}");
        // The whole upload fits into the connection's buffers, so it is "sent"; what never
        // comes is the server's answer.
        let err = backend.upload_file("up.txt", &small).await.unwrap_err();
        assert!(is_timeout(&err), "upload answer: {err}");
        assert!(err.to_string().contains("confirm"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "took {:?}",
            started.elapsed()
        );
        // The message of a timeout does not repeat the server's address.
        assert!(!err.to_string().contains("127.0.0.1"), "{err}");
    }

    #[tokio::test]
    async fn an_upload_the_server_stops_reading_is_given_up() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        backend.test_connection().await.unwrap();
        let src = tempdir().unwrap();
        // Far more than the connection buffers hold, so the upload cannot be handed over
        // in one go.
        let big = src.path().join("big.bin");
        std::fs::write(&big, vec![0x5au8; 32 * 1024 * 1024]).unwrap();

        mock.set(|m| m.stall_uploads = true);
        let started = Instant::now();
        let err = backend.upload_file("big.bin", &big).await.unwrap_err();
        assert!(is_timeout(&err), "{err}");
        assert!(err.to_string().contains("stalled"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// An upload that is slow but moving is not a stalled one: what is limited is the time
    /// without progress, never the total.
    #[tokio::test]
    async fn a_long_upload_that_keeps_moving_is_not_timed_out() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        backend.test_connection().await.unwrap();
        // One small chunk every 100 ms for three times the idle limit.
        let chunks = 12u64;
        let body = futures::stream::unfold(0u64, move |sent| async move {
            if sent == chunks {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            Some((Ok(Bytes::from_static(b"0123456789")), sent + 1))
        });
        backend
            .put_stream("slow.bin", body, chunks * 10, None)
            .await
            .unwrap();
        assert_eq!(mock.file("lightning-drop/slow.bin").unwrap().len(), 120);
    }

    #[tokio::test]
    async fn a_delete_is_only_reported_done_when_the_object_is_gone() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        backend.test_connection().await.unwrap();
        let object = remote_object(&mock, "a.bin", b"data").await;

        // The server says "deleted" and keeps the object.
        mock.set(|m| m.pretend_to_delete = true);
        let err = backend.delete(&object.remote_path).await.unwrap_err();
        assert!(matches!(err, StorageError::Remote(_)), "{err}");
        mock.set(|m| m.pretend_to_delete = false);

        // A failure is a failure ...
        mock.set(|m| m.fail_deletes = 1);
        let err = backend.delete(&object.remote_path).await.unwrap_err();
        assert!(
            matches!(err, StorageError::HttpStatus { status: 500, .. }),
            "{err}"
        );
        assert!(mock.file(&object.stored_at()).is_some());
        // ... and the next attempt succeeds.
        backend.delete(&object.remote_path).await.unwrap();
        assert!(mock.file(&object.stored_at()).is_none());
        // Already gone is success too.
        backend.delete(&object.remote_path).await.unwrap();

        // A plain archive's folder goes with everything in it.
        mock.put_file("lightning-drop/share-1/photo.jpg", b"x".to_vec());
        backend.delete("share-1").await.unwrap();
        assert!(mock.file_paths().is_empty());
        assert_eq!(mock.dir_paths(), ["lightning-drop"]);

        // The drop folder itself is never a delete target.
        for whole_folder in ["", "/", "//"] {
            assert!(backend.delete(whole_folder).await.is_err());
        }
        assert_eq!(mock.dir_paths(), ["lightning-drop"]);
    }

    #[tokio::test]
    async fn an_upload_the_server_did_not_keep_in_full_is_an_error_and_is_removed() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        mock.set(|m| m.truncate_uploads_to = Some(10));
        let src = tempdir().unwrap();
        let file = src.path().join("f.bin");
        std::fs::write(&file, vec![1u8; 4096]).unwrap();
        let tmp = tempdir().unwrap();
        for encryption in [ArchiveEncryption::E2ee, ArchiveEncryption::PlainDirect] {
            let err = backend
                .archive_paths(
                    Uuid::new_v4(),
                    std::slice::from_ref(&file),
                    encryption,
                    tmp.path(),
                    None,
                )
                .await
                .unwrap_err();
            assert!(matches!(err, StorageError::Remote(_)), "{err}");
            assert!(mock.file_paths().is_empty(), "{:?}", mock.file_paths());
            assert_eq!(mock.dir_paths(), ["lightning-drop"]);
        }
    }

    #[tokio::test]
    async fn the_connection_test_needs_a_webdav_answer() {
        let mock = MockOpenList::start().await;
        // The folder is created on the first test.
        let backend = backend(&mock);
        assert!(mock.dir_paths().is_empty());
        backend.test_connection().await.unwrap();
        assert_eq!(mock.dir_paths(), ["lightning-drop"]);

        // Wrong password.
        let mut cfg = mock.config();
        cfg.password = "wrong".into();
        let wrong = OpenListWebDavBackend::with_timeouts(&cfg, quick()).unwrap();
        assert!(matches!(
            wrong.test_connection().await,
            Err(StorageError::Unauthorized)
        ));

        // An address that is not the WebDAV root (here: the API path, which answers 404
        // to everything) is not reported as working just because MKCOL "succeeds".
        let mut cfg = mock.config();
        cfg.endpoint_url = format!("{}/api", mock.base_url());
        let not_dav = OpenListWebDavBackend::with_timeouts(&cfg, quick()).unwrap();
        assert!(not_dav.test_connection().await.is_err());
    }

    #[test]
    fn propfind_sizes_are_read_whatever_the_prefix() {
        let size = content_length_from_propfind;
        assert_eq!(
            size("<D:prop><D:getcontentlength>1234</D:getcontentlength></D:prop>"),
            Some(1234)
        );
        assert_eq!(
            size("<d:getcontentlength> 7 </d:getcontentlength>"),
            Some(7)
        );
        assert_eq!(
            size("<getcontentlength xmlns=\"DAV:\">0</getcontentlength>"),
            Some(0)
        );
        assert_eq!(
            size("<lp1:GetContentLength>9</lp1:GetContentLength>"),
            Some(9)
        );
        assert_eq!(size("<D:getcontentlength/>"), None);
        assert_eq!(
            size("<D:resourcetype><D:collection/></D:resourcetype>"),
            None
        );
        assert_eq!(size("<D:getcontentlength>abc</D:getcontentlength>"), None);
        assert_eq!(size(""), None);
    }

    /// The name in a link is whatever its author wrote. It used to be joined to the
    /// download folder as it was: `../x` and absolute paths wrote wherever they pointed.
    #[tokio::test]
    async fn a_hostile_file_name_cannot_leave_or_overwrite() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        let work = tempdir().unwrap();
        let dest = work.path().join("downloads");
        std::fs::create_dir(&dest).unwrap();
        let outside = work.path().join("outside.txt");
        let tmp = work.path().join("tmp");

        let absolute = outside.to_string_lossy().into_owned();
        let hostile_names = [
            "../outside.txt",
            "../../outside.txt",
            "..\\outside.txt",
            absolute.as_str(),
            "C:\\Windows\\System32\\outside.txt",
            "sub/dir/outside.txt",
            "..",
            ".",
            "",
            "con",
            "a:b.txt",
        ];
        for name in hostile_names {
            let link = remote_object(&mock, name, b"attacker's bytes").await;
            let received = backend
                .download_e2ee_archive(&link.remote_path, &link.request(&dest, &tmp))
                .await
                .unwrap_or_else(|err| panic!("{name:?}: {err}"));
            let [path] = received.paths.as_slice() else {
                panic!("{name:?}: one file expected");
            };
            // Directly inside the download folder, whatever the name said.
            assert_eq!(path.parent(), Some(dest.as_path()), "{name:?} -> {path:?}");
            assert_eq!(std::fs::read(path).unwrap(), b"attacker's bytes");
        }
        assert!(!outside.exists());
        // Only the downloads folder and the temp folder exist next to each other.
        assert_eq!(names(work.path()), ["downloads", "tmp"]);
        assert_eq!(names(&dest).len(), hostile_names.len());
    }

    /// The target used to be created (and so emptied) before the first byte was decrypted:
    /// a link with any key destroyed a file of the same name.
    #[tokio::test]
    async fn a_download_that_does_not_decrypt_touches_nothing() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        let work = tempdir().unwrap();
        let dest = work.path().join("downloads");
        std::fs::create_dir(&dest).unwrap();
        let tmp = work.path().join("tmp");
        std::fs::write(dest.join("report.pdf"), b"my own report").unwrap();

        let mut link = remote_object(&mock, "report.pdf", &vec![9u8; 5000]).await;
        let right_key = std::mem::replace(&mut link.key_b64, encode_key(&generate_key()));
        let err = backend
            .download_e2ee_archive(&link.remote_path, &link.request(&dest, &tmp))
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::Crypto(_)), "{err}");
        assert_eq!(
            std::fs::read(dest.join("report.pdf")).unwrap(),
            b"my own report"
        );
        // No partial plaintext, no temp file, no cached ciphertext.
        assert_eq!(names(&dest), ["report.pdf"]);
        assert!(names(&tmp).is_empty());

        // With the right key the file arrives next to the existing one, twice over.
        link.key_b64 = right_key;
        for expected in ["report (2).pdf", "report (3).pdf"] {
            let received = backend
                .download_e2ee_archive(&link.remote_path, &link.request(&dest, &tmp))
                .await
                .unwrap();
            assert_eq!(received.paths, [dest.join(expected)]);
            assert_eq!(received.bytes, 5000);
        }
        assert_eq!(
            std::fs::read(dest.join("report.pdf")).unwrap(),
            b"my own report"
        );
    }

    /// One damaged cached download used to fail every later attempt: it was only removed
    /// after a successful decryption, and "nothing more to send" counted as complete.
    #[tokio::test]
    async fn a_bad_partial_download_does_not_poison_the_next_attempt() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        let work = tempdir().unwrap();
        let dest = work.path().join("downloads");
        let tmp = work.path().join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let plain = vec![7u8; 20_000];
        let link = remote_object(&mock, "big.bin", &plain).await;
        let good = mock.file(&link.stored_at()).unwrap();
        let part = tmp.join(format!(
            "{}.part",
            blake3_hex(
                format!(
                    "{}\ndav\n{}\n{}",
                    link.share_id,
                    backend.origin_id(),
                    link.remote_path
                )
                .as_bytes()
            )
        ));
        let receive = || async {
            backend
                .download_e2ee_archive(&link.remote_path, &link.request(&dest, &tmp))
                .await
        };

        // A cached download of the right length with a flipped bit.
        let mut damaged = good.clone();
        damaged[3000] ^= 1;
        std::fs::write(&part, &damaged).unwrap();
        mock.forget_requests();
        let received = receive().await.unwrap();
        assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
        let ranges: Vec<_> = mock
            .requests()
            .into_iter()
            .filter(|r| r.method == "GET")
            .map(|r| r.range)
            .collect();
        // "Complete" according to the server, did not decrypt, fetched again in full.
        assert_eq!(
            ranges,
            [Some(format!("bytes={}-", good.len())), None],
            "{ranges:?}"
        );

        // Longer than the object, and a half that is not a prefix of it.
        for stale in [vec![1u8; good.len() + 500], vec![2u8; good.len() / 2]] {
            std::fs::write(&part, &stale).unwrap();
            let received = receive().await.unwrap();
            assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
        }

        // The object itself is damaged: the receive fails, leaves nothing behind ...
        mock.put_file(&link.stored_at(), damaged);
        let before = names(&dest);
        let err = receive().await.unwrap_err();
        assert!(matches!(err, StorageError::Crypto(_)), "{err}");
        assert_eq!(
            names(&dest),
            before,
            "no truncated plaintext in the destination"
        );
        assert!(names(&tmp).is_empty(), "{:?}", names(&tmp));
        // ... and once the object is repaired the very next attempt works.
        mock.put_file(&link.stored_at(), good);
        let received = receive().await.unwrap();
        assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
        assert!(names(&tmp).is_empty());
    }

    #[tokio::test]
    async fn a_server_that_ignores_the_range_does_not_corrupt_the_download() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        let work = tempdir().unwrap();
        let (dest, tmp) = (work.path().join("d"), work.path().join("t"));
        std::fs::create_dir_all(&tmp).unwrap();
        let plain = vec![3u8; 9000];
        let link = remote_object(&mock, "f.bin", &plain).await;
        let good = mock.file(&link.stored_at()).unwrap();
        let part = tmp.join(format!(
            "{}.part",
            blake3_hex(
                format!(
                    "{}\ndav\n{}\n{}",
                    link.share_id,
                    backend.origin_id(),
                    link.remote_path
                )
                .as_bytes()
            )
        ));
        std::fs::write(&part, &good[..4000]).unwrap();
        mock.set(|m| m.ignore_ranges = true);
        let received = backend
            .download_e2ee_archive(&link.remote_path, &link.request(&dest, &tmp))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
    }

    /// A decrypted archive that cannot be unpacked used to stay in the temp folder as
    /// plaintext, with the cached download next to it.
    #[tokio::test]
    async fn a_refused_archive_leaves_no_plaintext_behind() {
        use std::io::Write as _;
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        let work = tempdir().unwrap();
        let (dest, tmp) = (work.path().join("d"), work.path().join("t"));

        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("fine.txt", options).unwrap();
        zip.write_all(b"fine").unwrap();
        zip.start_file("../../escaped.txt", options).unwrap();
        zip.write_all(b"planted").unwrap();
        let zip_bytes = zip.finish().unwrap().into_inner();

        let mut link = remote_object(&mock, "bundle.zip", &zip_bytes).await;
        link.is_zip = true;
        let err = backend
            .download_e2ee_archive(&link.remote_path, &link.request(&dest, &tmp))
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
        assert!(names(&dest).is_empty(), "{:?}", names(&dest));
        assert!(names(&tmp).is_empty(), "{:?}", names(&tmp));
        assert_eq!(names(work.path()), ["d", "t"]);
    }

    /// The point of the signed address in the link: a receiver with no OpenList account at
    /// all downloads the ciphertext with a plain GET and decrypts it with the link's key.
    #[tokio::test]
    async fn a_receiver_without_credentials_fetches_through_the_signed_address() {
        let mock = MockOpenList::start().await;
        let sender = backend(&mock);
        let src = tempdir().unwrap();
        let file = src.path().join("holiday.jpg");
        let plain = vec![0xabu8; 200_000];
        std::fs::write(&file, &plain).unwrap();
        let tmp = tempdir().unwrap();
        let archived = sender
            .archive_paths(
                Uuid::new_v4(),
                &[file],
                ArchiveEncryption::E2ee,
                tmp.path(),
                None,
            )
            .await
            .unwrap();
        let link = Link::of(&archived.ticket);
        let fetch_url = link.fetch_url.clone().expect("the link carries an address");
        assert_eq!(archived.public_url.as_deref(), Some(fetch_url.as_str()));
        // Signed by the server, never computed here.
        assert!(fetch_url.contains("sign=AbC-_x%3D%3A0"), "{fetch_url}");
        mock.forget_requests();

        let work = tempdir().unwrap();
        let (dest, receiver_tmp) = (work.path().join("d"), work.path().join("t"));
        let progress = Arc::new(Mutex::new(Vec::new()));
        let mut request = link.request(&dest, &receiver_tmp);
        request.progress = Some({
            let progress = progress.clone();
            Arc::new(move |done, total| progress.lock().unwrap().push((done, total)))
        });
        let received = fetch_e2ee_archive(&fetch_url, &local_fetch(), &request)
            .await
            .unwrap();
        assert_eq!(received.paths, [dest.join("holiday.jpg")]);
        assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);

        // One anonymous GET to the signed path: no credentials, no API, no WebDAV.
        let requests = mock.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert_eq!(requests[0].method, "GET");
        assert!(requests[0].path.starts_with("/d/"), "{}", requests[0].path);
        assert_eq!(requests[0].authorization, None);

        let progress = progress.lock().unwrap();
        let (done, total) = *progress.last().unwrap();
        assert_eq!(done, total);
        assert_eq!(done, archived.uploaded_bytes);
        assert!(progress.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    #[tokio::test]
    async fn an_address_from_a_link_is_fetched_carefully() {
        let mock = MockOpenList::start().await;
        let sender = backend(&mock);
        let src = tempdir().unwrap();
        let file = src.path().join("a.bin");
        std::fs::write(&file, vec![5u8; 3000]).unwrap();
        let tmp = tempdir().unwrap();
        let archived = sender
            .archive_paths(
                Uuid::new_v4(),
                &[file],
                ArchiveEncryption::E2ee,
                tmp.path(),
                None,
            )
            .await
            .unwrap();
        let link = Link::of(&archived.ticket);
        let fetch_url = link.fetch_url.clone().unwrap();
        let work = tempdir().unwrap();
        let (dest, rtmp) = (work.path().join("d"), work.path().join("t"));
        let fetch = |url: String, access: FetchAccess, link: Link| {
            let (dest, rtmp) = (dest.clone(), rtmp.clone());
            async move { fetch_e2ee_archive(&url, &access, &link.request(&dest, &rtmp)).await }
        };
        // Archiving asked the API for the signed link; only what the receiver does counts.
        mock.forget_requests();

        // By default a link may not point at this machine: the mock is on 127.0.0.1.
        let strict = FetchAccess {
            timeouts: quick(),
            ..FetchAccess::default()
        };
        let err = fetch(fetch_url.clone(), strict.clone(), link.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::UnsafeUrl(_)), "{err}");
        // Nor at a name that only resolves to it.
        let by_name = fetch_url.replace("127.0.0.1", "localhost");
        let err = fetch(by_name, strict.clone(), link.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::UnsafeUrl(_)), "{err}");
        // Other schemes are not fetched at all.
        for other in ["file:///etc/passwd", "ftp://example.com/x", "not a url"] {
            let err = fetch(other.into(), local_fetch(), link.clone())
                .await
                .unwrap_err();
            assert!(matches!(err, StorageError::UnsafeUrl(_)), "{other}: {err}");
        }
        assert_eq!(mock.count("GET"), 0, "nothing was requested");

        // A signature the server no longer accepts.
        mock.set(|m| m.expire_signatures = true);
        let err = fetch(fetch_url.clone(), local_fetch(), link.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::LinkExpired), "{err}");
        mock.set(|m| m.expire_signatures = false);

        // The object is gone.
        let gone = fetch_url.replace(&link.remote_path, "nothing-here.lenc");
        let err = fetch(gone, local_fetch(), link.clone()).await.unwrap_err();
        assert!(matches!(err, StorageError::NotFound(_)), "{err}");

        // More data than the link declared: the download stops at the ceiling instead of
        // filling the disk, and keeps nothing.
        mock.set(|m| m.pad_downloads_with = 1024 * 1024);
        let err = fetch(fetch_url.clone(), local_fetch(), link.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
        // Also when only the bytes themselves say so: what arrived up to the ceiling is not
        // kept for a later attempt to resume into the same refusal.
        mock.set(|m| m.hide_download_length = true);
        let err = fetch(fetch_url.clone(), local_fetch(), link.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
        assert!(names(&rtmp).is_empty(), "{:?}", names(&rtmp));
        mock.set(|m| {
            m.pad_downloads_with = 0;
            m.hide_download_length = false;
        });
        let mut understated = link.clone();
        understated.total_bytes = 10;
        let err = fetch(fetch_url.clone(), local_fetch(), understated)
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::ArchiveRejected(_)), "{err}");
        assert!(names(&dest).is_empty());

        // An error page that never ends is not read to its end.
        mock.set(|m| m.endless_error_body = true);
        let answered = tokio::time::timeout(
            Duration::from_secs(10),
            fetch(fetch_url.clone(), local_fetch(), link.clone()),
        )
        .await
        .expect("the error page was read without end");
        assert!(
            matches!(answered, Err(StorageError::HttpStatus { status: 500, .. })),
            "{answered:?}"
        );
        mock.set(|m| m.endless_error_body = false);

        // A stalled server.
        mock.set(|m| m.stall = true);
        let err = fetch(fetch_url.clone(), local_fetch(), link.clone())
            .await
            .unwrap_err();
        assert!(is_timeout(&err), "{err}");
        // The address, signature included, is in no error message.
        assert!(!err.to_string().contains("sign"), "{err}");
        mock.set(|m| m.stall = false);

        // OpenList answers a download with a redirect to the storage behind it.
        let storage = MockOpenList::start().await;
        storage.put_file(&link.stored_at(), mock.file(&link.stored_at()).unwrap());
        mock.set(|m| {
            m.redirect_downloads_to = Some(fetch_url.replace(&mock.base_url(), &storage.base_url()))
        });
        let received = fetch(fetch_url.clone(), local_fetch(), link.clone())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&received.paths[0]).unwrap(), vec![5u8; 3000]);
        assert_eq!(storage.count("GET"), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_receives_of_one_link_at_once_do_not_share_a_partial_file() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        let work = tempdir().unwrap();
        let (dest, tmp) = (work.path().join("d"), work.path().join("t"));
        let plain: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
        let link = remote_object(&mock, "same.bin", &plain).await;

        let receives = (0..4).map(|_| {
            let (backend, link, dest, tmp) =
                (backend.clone(), link.clone(), dest.clone(), tmp.clone());
            tokio::spawn(async move {
                backend
                    .download_e2ee_archive(&link.remote_path, &link.request(&dest, &tmp))
                    .await
            })
        });
        let mut paths = Vec::new();
        for receive in receives.collect::<Vec<_>>() {
            let received = receive.await.unwrap().expect("every receive succeeds");
            assert_eq!(std::fs::read(&received.paths[0]).unwrap(), plain);
            paths.extend(received.paths);
        }
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), 4, "four separate files: {paths:?}");
        assert_eq!(names(&dest).len(), 4);
        assert!(names(&tmp).is_empty(), "{:?}", names(&tmp));
    }

    #[tokio::test]
    async fn archiving_reports_packing_and_upload_progress() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        let src = tempdir().unwrap();
        let folder = src.path().join("album");
        std::fs::create_dir(&folder).unwrap();
        // `.jpg` is stored, so the archive is about as large as the files.
        std::fs::write(folder.join("a.jpg"), vec![1u8; 700_000]).unwrap();
        std::fs::write(folder.join("b.jpg"), vec![2u8; 300_000]).unwrap();
        let tmp = tempdir().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let progress: ArchiveProgressFn = {
            let seen = seen.clone();
            Arc::new(move |phase, done, total| seen.lock().unwrap().push((phase, done, total)))
        };
        let archived = backend
            .archive_paths(
                Uuid::new_v4(),
                &[folder],
                ArchiveEncryption::E2ee,
                tmp.path(),
                Some(progress),
            )
            .await
            .unwrap();
        assert_eq!(archived.plain_bytes, 1_000_000);
        assert_eq!(archived.file_count, 2);

        let seen = seen.lock().unwrap();
        let of = |phase| -> Vec<(u64, u64)> {
            seen.iter()
                .filter(|(p, _, _)| *p == phase)
                .map(|(_, done, total)| (*done, *total))
                .collect()
        };
        let packing = of(ArchivePhase::Packing);
        assert_eq!(packing.last(), Some(&(1_000_000, 1_000_000)));
        let uploading = of(ArchivePhase::Uploading);
        assert_eq!(
            uploading.last(),
            Some(&(archived.uploaded_bytes, archived.uploaded_bytes))
        );
        assert!(
            uploading.len() > 2,
            "progress while uploading, not only at the end"
        );
        assert!(uploading.windows(2).all(|w| w[0].0 <= w[1].0));
        // Packing comes first.
        let first_upload = seen
            .iter()
            .position(|(p, _, _)| *p == ArchivePhase::Uploading)
            .unwrap();
        assert!(seen[..first_upload]
            .iter()
            .all(|(p, _, _)| *p == ArchivePhase::Packing));
    }

    /// Dropping the future (the user cancels, the app quits) must not leave the packed
    /// plaintext ZIP in the temp folder.
    #[tokio::test]
    async fn an_abandoned_archive_leaves_no_plaintext_zip() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        backend.test_connection().await.unwrap();
        let src = tempdir().unwrap();
        let folder = src.path().join("docs");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("secret.txt"), vec![b's'; 8 * 1024 * 1024]).unwrap();
        let tmp = tempdir().unwrap();

        // The upload never finishes; the caller gives up after a moment.
        mock.set(|m| m.stall_uploads = true);
        let abandoned = tokio::time::timeout(
            Duration::from_millis(150),
            backend.archive_paths(
                Uuid::new_v4(),
                std::slice::from_ref(&folder),
                ArchiveEncryption::E2ee,
                tmp.path(),
                None,
            ),
        )
        .await;
        assert!(abandoned.is_err(), "the upload was still running");
        assert!(names(tmp.path()).is_empty(), "{:?}", names(tmp.path()));

        // The same when the upload fails by itself.
        let err = backend
            .archive_paths(
                Uuid::new_v4(),
                &[folder],
                ArchiveEncryption::E2ee,
                tmp.path(),
                None,
            )
            .await
            .unwrap_err();
        assert!(is_timeout(&err), "{err}");
        assert!(names(tmp.path()).is_empty());
    }

    #[tokio::test]
    async fn nothing_to_send_and_missing_files_are_plain_errors() {
        let mock = MockOpenList::start().await;
        let backend = backend(&mock);
        let tmp = tempdir().unwrap();
        let err = backend
            .archive_paths(
                Uuid::new_v4(),
                &[],
                ArchiveEncryption::E2ee,
                tmp.path(),
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::Io(ref e) if e.kind() == io::ErrorKind::InvalidInput));
        let err = backend
            .archive_paths(
                Uuid::new_v4(),
                &[tmp.path().join("gone.txt")],
                ArchiveEncryption::E2ee,
                tmp.path(),
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::Io(ref e) if e.kind() == io::ErrorKind::NotFound));
        // Nothing was sent for either.
        assert_eq!(mock.requests(), []);
    }

    #[test]
    fn the_account_fingerprint_follows_address_folder_and_user() {
        let cfg = OpenListConfig {
            endpoint_url: "https://alist.example.com/dav".into(),
            username: "alice".into(),
            password: "one".into(),
            base_dir: "drop".into(),
            ..Default::default()
        };
        let id = |cfg: &OpenListConfig| OpenListWebDavBackend::new(cfg).unwrap().origin_id();
        let base = id(&cfg);
        assert_eq!(base.len(), 32);
        // A new password is the same account.
        let mut changed = cfg.clone();
        changed.password = "two".into();
        assert_eq!(id(&changed), base);
        // Another user, folder or server is not.
        for change in [
            |c: &mut OpenListConfig| c.username = "bob".into(),
            |c: &mut OpenListConfig| c.base_dir = "other".into(),
            |c: &mut OpenListConfig| c.endpoint_url = "https://other.example.com/dav".into(),
        ] {
            let mut other = cfg.clone();
            change(&mut other);
            assert_ne!(id(&other), base);
        }
    }

    #[test]
    fn the_wait_for_an_upload_answer_grows_with_its_size() {
        let timeouts = OpenListTimeouts::default();
        assert_eq!(timeouts.upload_answer_for(0), Duration::from_secs(120));
        // A gigabyte may take over an hour to reach a slow cloud drive.
        assert_eq!(
            timeouts.upload_answer_for(1024 * 1024 * 1024),
            Duration::from_secs(120 + 4096)
        );
    }
}
