//! The two things a storage backend can offer (see `docs/storage-backends.md` §3):
//!
//! - [`StorageBackend`]: storing and fetching objects. Every backend has it.
//! - [`LinkIssuer`]: handing out time-limited download addresses that need no login, for
//!   people who have no account on the storage. Only some backends have it: plain WebDAV
//!   has no standard way to make one, OpenList has its server-signed `/d/` links.
//!
//! What sits on top (packing, encryption, multi-part uploads, receiving) works on these
//! traits only and lives in [`crate::archive`].

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::Stream;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use url::Url;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("storage backend not configured")]
    NotConfigured,
    #[error("invalid storage url: {0}")]
    InvalidUrl(String),
    #[error("authentication failed with storage backend")]
    Unauthorized,
    #[error("remote object not found: {0}")]
    NotFound(String),
    #[error("http error ({status}): {message}")]
    HttpStatus { status: u16, message: String },
    #[error("network request failed: {0}")]
    Network(#[source] reqwest::Error),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("crypto error: {0}")]
    Crypto(#[from] lightning_crypto::CipherError),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("zip error: {0}")]
    Zip(String),
    /// A received archive that will not be unpacked: damaged, unsafe entry paths, or far
    /// larger than is plausible.
    #[error("archive rejected: {0}")]
    ArchiveRejected(String),
    /// The download address inside a share link is one this app does not fetch from.
    #[error("the link's download address was refused: {0}")]
    UnsafeUrl(String),
    /// The server no longer accepts the download address inside a share link.
    #[error("the server no longer accepts this link (it may have expired)")]
    LinkExpired,
    /// The server answered, but not with what the protocol promises.
    #[error("unexpected answer from the storage server: {0}")]
    Remote(String),
    /// A download address that needs no login was asked of a backend that cannot issue one
    /// (plain WebDAV). Such a backend only serves the user's own devices.
    #[error("this storage cannot make download links for other people")]
    LinksUnsupported,
    /// The account's credentials would cross a proxy on another machine unencrypted (an
    /// `http://` server reached through it). Nothing was sent.
    #[error("{0}")]
    CleartextThroughProxy(#[from] lightning_netenv::CleartextCredentials),
}

impl From<reqwest::Error> for StorageError {
    fn from(err: reqwest::Error) -> Self {
        // reqwest puts the request URL into its message. Here that is the user's server,
        // and for a download address from a link it includes the signature: neither
        // belongs in an error text that ends up in logs and on screen.
        Self::Network(err.without_url())
    }
}

impl StorageError {
    /// What kind of error this is, as a fixed word. For logs: unlike the message it never
    /// contains anything a server or a path said.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::InvalidUrl(_) => "invalid_url",
            Self::Unauthorized => "unauthorized",
            Self::NotFound(_) => "not_found",
            Self::HttpStatus { .. } => "http_status",
            Self::Network(err) if err.is_timeout() => "timeout",
            Self::Network(_) => "network",
            Self::Io(_) => "io",
            Self::Crypto(_) => "crypto",
            Self::Database(_) => "database",
            Self::Json(_) => "json",
            Self::Zip(_) => "zip",
            Self::ArchiveRejected(_) => "archive_rejected",
            Self::UnsafeUrl(_) => "unsafe_url",
            Self::LinkExpired => "link_expired",
            Self::Remote(_) => "remote",
            Self::LinksUnsupported => "links_unsupported",
            Self::CleartextThroughProxy(_) => "cleartext_through_proxy",
        }
    }
}

/// Called with the bytes moved so far and the bytes expected in total.
pub type ProgressFn = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// The body of an upload or a download, in pieces.
pub type ByteStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;

/// Which kind of server a backend talks to. A fixed word, never an address: safe for logs
/// and telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageKind {
    /// Any WebDAV server: storage only.
    Webdav,
    /// OpenList: WebDAV for the data, its API for server-signed links.
    Openlist,
}

impl StorageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Webdav => "webdav",
            Self::Openlist => "openlist",
        }
    }
}

/// What a backend says about an object that exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteObject {
    /// Its size, when the server reports one (folders have none).
    pub size: Option<u64>,
    /// It is a folder.
    pub is_dir: bool,
}

/// One entry of a folder listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    /// The entry's name inside the folder (one path segment, decoded).
    pub name: String,
    pub object: RemoteObject,
}

/// The answer to a download that may continue a partial one.
pub enum RangedGet {
    /// The object's bytes from `offset` on. `offset` is what was asked for, or 0 when the
    /// server could only send the whole object: the caller then starts over.
    Body {
        offset: u64,
        /// The whole object's length, when the server says it.
        total: Option<u64>,
        stream: ByteStream,
    },
    /// Nothing after the offset that was asked for: the object is exactly that long.
    Complete,
}

/// Storing and fetching objects: what every backend can do.
///
/// Paths are relative to the backend's own folder and use `/`. A backend never deletes its
/// own folder ("" or "/"), and never follows redirects with credentials.
#[async_trait]
pub trait StorageBackend: Send + Sync {
    fn kind(&self) -> StorageKind;

    /// A fingerprint of the account: address, folder and user name. Two backends with the
    /// same fingerprint see the same objects. Recorded with every share
    /// (`ShareRecord.cloud.origin`) so its copy is only deleted where it was put.
    fn origin_id(&self) -> String;

    /// Whether credentials travel unencrypted (an `http://` address).
    fn uses_cleartext_http(&self) -> bool;

    /// Whether `url` is an address on this backend's own server.
    fn serves(&self, url: &Url) -> bool;

    /// Check that the storage is usable with these settings, creating its folder if needed.
    async fn test_connection(&self) -> Result<(), StorageError>;

    /// Create `remote_dir` and every folder above it that is missing.
    async fn ensure_dir(&self, remote_dir: &str) -> Result<(), StorageError>;

    /// Whether `remote_path` exists, and what it is.
    async fn stat(&self, remote_path: &str) -> Result<Option<RemoteObject>, StorageError>;

    /// The entries directly inside `remote_dir`, in no particular order. A folder that does
    /// not exist is `NotFound`.
    async fn list(&self, remote_dir: &str) -> Result<Vec<RemoteEntry>, StorageError>;

    /// Store `body`, which is exactly `len` bytes, at `remote_path` (its folder must exist).
    /// `progress` hears how much of it has been handed to the connection.
    async fn put(
        &self,
        remote_path: &str,
        body: ByteStream,
        len: u64,
        progress: Option<ProgressFn>,
    ) -> Result<(), StorageError>;

    /// Download `remote_path` from byte `from` on (0: the whole object).
    async fn get_range(&self, remote_path: &str, from: u64) -> Result<RangedGet, StorageError>;

    /// Delete an object, or a folder with everything in it. Succeeds only when it is gone:
    /// already missing counts.
    async fn delete(&self, remote_path: &str) -> Result<(), StorageError>;

    /// Whether requests to the server go through a proxy now (for the transfer row's route).
    fn via_proxy(&self) -> bool {
        false
    }

    /// The link-issuing capability, for backends that have it.
    fn link_issuer(&self) -> Option<&dyn LinkIssuer> {
        None
    }

    /// Store a small object held in memory.
    async fn put_bytes(&self, remote_path: &str, data: Vec<u8>) -> Result<(), StorageError> {
        let len = data.len() as u64;
        let body = futures::stream::once(async move { Ok(Bytes::from(data)) });
        self.put(remote_path, Box::pin(body), len, None).await
    }

    /// Fetch a small object into memory.
    async fn get_bytes(&self, remote_path: &str) -> Result<Vec<u8>, StorageError> {
        use futures::TryStreamExt;
        match self.get_range(remote_path, 0).await? {
            RangedGet::Body { stream, .. } => {
                let mut data = Vec::new();
                let mut stream = stream;
                while let Some(chunk) = stream
                    .try_next()
                    .await
                    .map_err(crate::fetch::stream_error)?
                {
                    data.extend_from_slice(&chunk);
                }
                Ok(data)
            }
            RangedGet::Complete => Ok(Vec::new()),
        }
    }

    /// Upload a local file as it is and confirm the server kept all of it. Returns its size.
    async fn upload_file(
        &self,
        remote_path: &str,
        local_path: &Path,
        progress: Option<ProgressFn>,
    ) -> Result<u64, StorageError> {
        use tokio::io::AsyncReadExt;
        let len = tokio::fs::metadata(local_path).await?.len();
        let file = tokio::fs::File::open(local_path).await?;
        // `take`: a file that grows while it is read must not overrun the declared length.
        let body = tokio_util::io::ReaderStream::new(file.take(len));
        self.put(remote_path, Box::pin(body), len, progress).await?;
        confirm_stored(self, remote_path, len).await?;
        Ok(len)
    }
}

/// "Created" is not taken on trust: a proxy in between, or a full disk behind the server,
/// can leave less than was sent. A link is only handed out for an object the server reports
/// at its full size.
pub async fn confirm_stored<B: StorageBackend + ?Sized>(
    backend: &B,
    remote_path: &str,
    expected: u64,
) -> Result<(), StorageError> {
    match backend.stat(remote_path).await? {
        None => Err(StorageError::Remote(
            "the server accepted the upload but does not have the file".into(),
        )),
        Some(RemoteObject {
            size: Some(stored), ..
        }) if stored != expected => Err(StorageError::Remote(format!(
            "the server stored {stored} of {expected} bytes"
        ))),
        Some(_) => Ok(()),
    }
}

/// A download address that needs no login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedLink {
    /// Anyone with it can download the object. A bearer secret: never logged.
    pub url: String,
    /// When it stops working, if the backend says. `None`: it does not expire by itself
    /// (it stops working when the object is deleted).
    pub expires_at: Option<DateTime<Utc>>,
}

/// Issuing download links for objects on the storage, for receivers without an account.
///
/// Links are made by the server or with the user's own credentials, never with a secret
/// shared between users. For OpenList that means: the signature is the server's, asked for
/// through its API; it is never computed here.
#[async_trait]
pub trait LinkIssuer: Send + Sync {
    /// Whether links can be issued with these settings (the API answers and accepts the
    /// account), without making one.
    async fn check(&self) -> Result<(), StorageError>;

    /// A link for an object that is on the storage now. `ttl` is the validity asked for; the
    /// link may last shorter (see `expires_at`) or until the object is deleted.
    async fn issue_get_link(
        &self,
        remote_path: &str,
        ttl: Option<Duration>,
    ) -> Result<IssuedLink, StorageError>;

    /// The longest validity this backend can give a link. `None`: no limit of its own.
    fn max_ttl(&self) -> Option<Duration>;
}
