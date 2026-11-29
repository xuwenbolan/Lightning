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
    Network(#[from] reqwest::Error),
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
    async fn download_to_file(
        &self,
        remote_path: &str,
        dest_path: &Path,
        resume_from: u64,
    ) -> Result<u64, StorageError>;
    async fn delete(&self, remote_path: &str) -> Result<(), StorageError>;
}
