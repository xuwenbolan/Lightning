use async_trait::async_trait;
use std::path::Path;
use thiserror::Error;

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
        }
    }
}

#[derive(Debug, Clone)]
pub struct UploadReceipt {
    pub remote_path: String,
    pub public_url: Option<String>,
    pub bytes_uploaded: u64,
}

#[async_trait]
pub trait StorageBackend: Send + Sync {
    async fn test_connection(&self) -> Result<(), StorageError>;
    async fn ensure_dir(&self, remote_dir: &str) -> Result<(), StorageError>;
    async fn upload_bytes(
        &self,
        remote_path: &str,
        data: Vec<u8>,
    ) -> Result<UploadReceipt, StorageError>;
    async fn upload_file(
        &self,
        remote_path: &str,
        local_path: &Path,
    ) -> Result<UploadReceipt, StorageError>;
    async fn download_bytes(&self, remote_path: &str) -> Result<Vec<u8>, StorageError>;
    async fn delete(&self, remote_path: &str) -> Result<(), StorageError>;
}
