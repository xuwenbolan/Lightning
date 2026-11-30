//! Sending a selection to storage as one archive, and receiving such an archive: packing,
//! encryption, the upload, the link and the way back. All of it works on the
//! [`StorageBackend`] and [`crate::LinkIssuer`] traits, so it is the same for every backend.

use crate::fetch::{receive_e2ee, CancelOnDrop, CiphertextSource, Opened, TempPath};
use crate::parts::{part_name, part_order, plan_parts, upload_parts, PartsSource, PARTS_AHEAD};
use crate::zip_stream::{pack_paths_to_zip_with, total_file_bytes, PackControl};
use crate::{
    confirm_stored, E2eeDownload, ProgressFn, ReceivedArchive, StorageBackend, StorageError,
    UploadTuning,
};
use async_trait::async_trait;
use lightning_crypto::{
    encode_key, encrypt_stream, encrypted_len, generate_key, ChunkEncryptor, CipherError,
    DEFAULT_CHUNK_SIZE,
};
use lightning_proto::{ArchiveEncryption, LightningTicket};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;
use tracing::{debug, warn};
use uuid::Uuid;

/// Which step of archiving a progress report is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchivePhase {
    /// Packing the selection into a ZIP (folders and multiple files only).
    Packing,
    Uploading,
}

/// Called with the phase, the bytes handled so far in it, and its total.
pub type ArchiveProgressFn = Arc<dyn Fn(ArchivePhase, u64, u64) + Send + Sync>;

/// An archive that is now on the storage.
#[derive(Debug, Clone)]
pub struct ArchivedShare {
    pub ticket: LightningTicket,
    /// The uploaded object, relative to the configured folder.
    pub remote_path: String,
    /// An address anyone can download the object from, issued by the backend's
    /// [`crate::LinkIssuer`]. Always there for a plain archive (it is the link); for an
    /// encrypted one only if the backend issued one and it is stored as one object.
    pub public_url: Option<String>,
    /// For an encrypted archive stored in parts: an address for every part, in order, if
    /// the backend issued them. `remote_path` is then the folder of the parts.
    pub part_urls: Vec<String>,
    /// The name receivers see: the file, or `<folder>.zip`.
    pub name: String,
    /// Bytes of the files that were shared, before packing and encryption.
    pub plain_bytes: u64,
    /// Bytes stored on the server.
    pub uploaded_bytes: u64,
    /// Files shared, counting those inside folders.
    pub file_count: u32,
}

impl ArchivedShare {
    /// Whether someone without an account on the storage can download it.
    pub fn has_public_link(&self) -> bool {
        self.public_url.is_some() || !self.part_urls.is_empty()
    }
}

/// What to delete on the server to remove everything a share put there: the encrypted
/// object, or the folder a plain archive got for itself.
pub fn remote_delete_target(share_id: Uuid, encryption: ArchiveEncryption) -> String {
    match encryption {
        ArchiveEncryption::E2ee => format!("{share_id}.lenc"),
        ArchiveEncryption::PlainDirect => share_id.to_string(),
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

/// Stops a spawned task when its owner is dropped.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Archive local file(s)/folder(s) to `backend`, end-to-end encrypted (E2EE) or plain for a
/// browser download (PlainDirect, which needs a backend that issues links).
///
/// A single file is uploaded as it is; anything else is packed into a ZIP in `temp_dir`
/// first. That ZIP holds plaintext and is removed however this ends, including when the
/// returned future is dropped. If the upload or what follows it fails, what reached the
/// server is deleted again.
pub async fn archive_paths(
    backend: &dyn StorageBackend,
    share_id: Uuid,
    paths: &[PathBuf],
    encryption: ArchiveEncryption,
    temp_dir: &Path,
    progress: Option<ArchiveProgressFn>,
) -> Result<ArchivedShare, StorageError> {
    archive_paths_with(
        backend,
        share_id,
        paths,
        encryption,
        temp_dir,
        progress,
        &UploadTuning::default(),
    )
    .await
}

/// [`archive_paths`], with the way large encrypted archives are cut into parts and
/// uploaded chosen by the caller.
pub async fn archive_paths_with(
    backend: &dyn StorageBackend,
    share_id: Uuid,
    paths: &[PathBuf],
    encryption: ArchiveEncryption,
    temp_dir: &Path,
    progress: Option<ArchiveProgressFn>,
    tuning: &UploadTuning,
) -> Result<ArchivedShare, StorageError> {
    let Some(first) = paths.first() else {
        return Err(StorageError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no paths provided",
        )));
    };
    if encryption == ArchiveEncryption::PlainDirect && backend.link_issuer().is_none() {
        // A plain archive is only ever reached through its link.
        return Err(StorageError::LinksUnsupported);
    }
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

    backend.ensure_dir("").await?;
    match upload_payload(backend, share_id, &payload, encryption, progress, tuning).await {
        Ok(archived) => Ok(archived),
        Err(err) => {
            // Nothing will ever point at whatever part of this the server kept.
            if let Err(cleanup) = backend
                .delete(&remote_delete_target(share_id, encryption))
                .await
            {
                warn!(
                    share_id = %share_id,
                    kind = cleanup.kind(),
                    "could not remove a failed upload from the storage"
                );
            }
            Err(err)
        }
    }
}

async fn upload_payload(
    backend: &dyn StorageBackend,
    share_id: Uuid,
    payload: &Payload,
    encryption: ArchiveEncryption,
    progress: Option<ArchiveProgressFn>,
    tuning: &UploadTuning,
) -> Result<ArchivedShare, StorageError> {
    let payload_bytes = tokio::fs::metadata(&payload.path).await?.len();
    let upload_progress: Option<ProgressFn> = progress.map(|progress| {
        Arc::new(move |done, total| progress(ArchivePhase::Uploading, done, total)) as ProgressFn
    });
    match encryption {
        ArchiveEncryption::E2ee => {
            let key = generate_key();
            let remote_path = format!("{share_id}.lenc");
            let in_parts =
                encrypted_len(payload_bytes, DEFAULT_CHUNK_SIZE) > tuning.single_object_max;
            let (uploaded_bytes, objects) = if in_parts {
                let enc = Arc::new(ChunkEncryptor::new(
                    &key,
                    DEFAULT_CHUNK_SIZE,
                    payload_bytes,
                )?);
                let plans = plan_parts(&enc, tuning);
                let stored = upload_parts(
                    backend,
                    &remote_path,
                    &payload.path,
                    enc,
                    &plans,
                    tuning,
                    upload_progress,
                )
                .await?;
                // A file that grew while it was read: what was uploaded is a stale cut.
                if tokio::fs::metadata(&payload.path).await?.len() != payload_bytes {
                    return Err(StorageError::Io(io::Error::other(
                        "the file changed while it was being uploaded",
                    )));
                }
                let objects = (0..plans.len())
                    .map(|index| format!("{remote_path}/{}", part_name(index)))
                    .collect();
                (stored, objects)
            } else {
                let stored =
                    upload_encrypted(backend, &remote_path, &payload.path, key, upload_progress)
                        .await?;
                (stored, vec![remote_path.clone()])
            };
            // The link is what lets someone without an account on this storage download
            // the (still encrypted) object. Not every backend can issue one, and not every
            // account (the API may be unreachable or refuse the login); the archive is then
            // still good for the user's own devices.
            let mut urls = issue_links(backend, share_id, &objects).await;
            let (fetch_url, fetch_parts) = if in_parts {
                (None, urls)
            } else {
                (urls.pop(), Vec::new())
            };
            let mut ticket = LightningTicket::OpenListE2ee {
                share_id,
                remote_path: remote_path.clone(),
                key_b64: encode_key(&key),
                file_name: payload.name.clone(),
                is_zip: payload.is_zip,
                total_bytes: payload_bytes,
                fetch_url: fetch_url.clone(),
                fetch_parts,
            };
            // Every part's address is in the link. Should that make it too long to be read
            // back (a very deep folder on the server), it only serves the own account.
            if ticket
                .encode_uri()
                .is_ok_and(|uri| uri.len() > lightning_proto::MAX_LINK_CHARS)
            {
                warn!(%share_id, "the part addresses do not fit into a link; leaving them out");
                if let LightningTicket::OpenListE2ee { fetch_parts, .. } = &mut ticket {
                    fetch_parts.clear();
                }
            }
            let part_urls = match &ticket {
                LightningTicket::OpenListE2ee { fetch_parts, .. } => fetch_parts.clone(),
                _ => Vec::new(),
            };
            Ok(ArchivedShare {
                ticket,
                remote_path,
                public_url: fetch_url,
                part_urls,
                name: payload.name.clone(),
                plain_bytes: payload.plain_bytes,
                uploaded_bytes,
                file_count: payload.file_count,
            })
        }
        ArchiveEncryption::PlainDirect => {
            let issuer = backend
                .link_issuer()
                .ok_or(StorageError::LinksUnsupported)?;
            let remote_path = format!("{share_id}/{}", payload.name);
            backend.ensure_dir(&share_id.to_string()).await?;
            let uploaded_bytes = backend
                .upload_file(&remote_path, &payload.path, upload_progress)
                .await?;
            // A raw storage URL needs credentials, so it is useless to the recipient:
            // without an issued link there is no share.
            let download_url = issuer.issue_get_link(&remote_path, None).await?.url;
            Ok(ArchivedShare {
                ticket: LightningTicket::OpenListDirect {
                    share_id,
                    download_url: download_url.clone(),
                    file_name: payload.name.clone(),
                    total_bytes: payload_bytes,
                },
                remote_path,
                public_url: Some(download_url),
                part_urls: Vec::new(),
                name: payload.name.clone(),
                plain_bytes: payload.plain_bytes,
                uploaded_bytes,
                file_count: payload.file_count,
            })
        }
    }
}

/// Download addresses for `objects`, in order: all of them or none. A backend without the
/// capability, or one that refuses any of them, gives none.
async fn issue_links(
    backend: &dyn StorageBackend,
    share_id: Uuid,
    objects: &[String],
) -> Vec<String> {
    let Some(issuer) = backend.link_issuer() else {
        return Vec::new();
    };
    let mut urls = Vec::with_capacity(objects.len());
    for object in objects {
        match issuer.issue_get_link(object, None).await {
            Ok(link) => urls.push(link.url),
            Err(err) => {
                warn!(
                    share_id = %share_id,
                    kind = err.kind(),
                    "the storage did not issue a download address; the link will only work \
                     with this storage account"
                );
                return Vec::new();
            }
        }
    }
    urls
}

/// Encrypt `local_path` while uploading it. The ciphertext goes straight into the request,
/// so no encrypted copy is ever written to disk; its length is known up front from the
/// plain length.
async fn upload_encrypted(
    backend: &dyn StorageBackend,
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
    debug!(bytes = cipher_len, "uploading an encrypted archive");

    let sent = backend
        .put(
            remote_path,
            Box::pin(ReaderStream::new(pipe_out)),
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
    confirm_stored(backend, remote_path, cipher_len).await?;
    Ok(cipher_len)
}

/// The ciphertext of an object on the user's own storage.
struct BackendSource<'a> {
    backend: &'a dyn StorageBackend,
    remote_path: String,
}

#[async_trait]
impl CiphertextSource for BackendSource<'_> {
    async fn open(&self, from: u64) -> Result<Opened<'_>, StorageError> {
        Ok(self
            .backend
            .get_range(&self.remote_path, from)
            .await?
            .into())
    }

    async fn len(&self) -> Result<Option<u64>, StorageError> {
        Ok(self
            .backend
            .stat(&self.remote_path)
            .await?
            .and_then(|object| object.size))
    }
}

/// Download and decrypt an encrypted share from the user's own storage into
/// `req.dest_dir`, continuing a partial download left by an earlier attempt.
pub async fn download_e2ee_archive(
    backend: &dyn StorageBackend,
    remote_path: &str,
    req: &E2eeDownload<'_>,
) -> Result<ReceivedArchive, StorageError> {
    let cache_key = format!("dav\n{}\n{remote_path}", backend.origin_id());
    // A large archive is a folder of parts.
    let is_folder = backend
        .stat(remote_path)
        .await?
        .is_some_and(|object| object.is_dir);
    if !is_folder {
        let source = BackendSource {
            backend,
            remote_path: remote_path.to_owned(),
        };
        return receive_e2ee(&source, &cache_key, req).await;
    }
    let entries = backend.list(remote_path).await?;
    let names: Vec<String> = entries.iter().map(|entry| entry.name.clone()).collect();
    let order = part_order(&names).ok_or_else(|| {
        StorageError::Remote("the archive's folder does not hold a complete set of parts".into())
    })?;
    let parts = order
        .iter()
        .map(|&at| {
            let entry = &entries[at];
            let source: Box<dyn CiphertextSource + '_> = Box::new(BackendSource {
                backend,
                remote_path: format!("{remote_path}/{}", entry.name),
            });
            (source, entry.object.size)
        })
        .collect();
    let source = PartsSource::new(parts).with_read_ahead(
        req.temp_dir,
        PARTS_AHEAD,
        crate::fetch::ciphertext_ceiling(req.total_bytes),
    );
    receive_e2ee(&source, &cache_key, req).await
}
