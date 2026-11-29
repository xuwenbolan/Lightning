//! `POST /api/v1/files`: a phone sends files to the desktop.
//!
//! A request is all or nothing. Each file is streamed into a temporary sibling in the save
//! directory; only when the whole request has arrived (and, on the signed channel, matched
//! what was signed) are the files moved to their names, each to one nothing else has. A
//! request that stops early, for whatever reason, leaves nothing behind: the temporary files
//! are removed and each file that had started is reported to the application as failed.
//! A file the user cancels on the desktop ends the request the same way, answered
//! `cancelled_by_desktop`.

use crate::auth::Authed;
use crate::delegate::TransferSession;
use crate::http::ApiError;
use crate::server::AppState;
use crate::signed::SignedSession;
use axum::body::{Body, BodyDataStream, Bytes};
use axum::extract::{FromRequest, Multipart, Request, State};
use axum::http::{header, HeaderValue};
use axum::{Extension, Json};
use futures::Stream;
use lightning_storage::safe_path::{
    is_temp_sibling, sanitize_leaf_name, temp_sibling, unique_destination,
};
use serde::Serialize;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::task::JoinHandle;
use tokio::time::Sleep;
use tokio_util::io::{ReaderStream, StreamReader};
use tokio_util::sync::CancellationToken;
use tracing::debug;

/// A temporary upload file untouched for this long belongs to no running upload: an upload
/// that stalls is cut after `transfer_idle_timeout`, and a resumable one is forgotten after
/// `resumable_upload_ttl`, both far shorter.
const STALE_PART_AGE: Duration = Duration::from_secs(3600);
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
const PIPE_BYTES: usize = 64 * 1024;
/// How often a taken name is retried with the next free one before giving up. Each retry
/// means another writer took the name in the instant between looking and claiming.
const CLAIM_ATTEMPTS: usize = 64;

#[derive(Debug, Serialize)]
pub(crate) struct UploadResponse {
    saved_files: Vec<UploadedFileInfo>,
}

#[derive(Debug, Serialize)]
struct UploadedFileInfo {
    name: String,
    bytes: u64,
}

pub(crate) async fn upload_files(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    request: Request,
) -> Result<Json<UploadResponse>, ApiError> {
    let idle = state.limits.transfer_idle_timeout;
    let save_dir = state.delegate.save_dir();
    tokio::fs::create_dir_all(&save_dir)
        .await
        .map_err(|err| storage_error(&err))?;

    let (request, sealed) = match authed.signed() {
        Some(session) => {
            let (request, sealed) = open_sealed(session, request, idle)?;
            (request, Some(sealed))
        }
        None => (request, None),
    };
    let mut multipart = Multipart::from_request(request, &())
        .await
        .map_err(|_| ApiError::BAD_REQUEST)?;

    let mut staged: Vec<StagedFile> = Vec::new();
    loop {
        let mut field = match tokio::time::timeout(idle, multipart.next_field()).await {
            Ok(Ok(Some(field))) => field,
            Ok(Ok(None)) => break,
            Ok(Err(_)) => return Err(ApiError::BAD_REQUEST),
            Err(_) => return Err(ApiError::TIMEOUT),
        };
        // A plain form field is not a file. Saving it under a made-up name would only
        // litter the folder.
        let Some(name) = field.file_name().map(upload_name) else {
            continue;
        };
        cancelled_while_waiting(&mut staged)?;
        let session = state.delegate.begin_upload(&authed.device, &name);
        let mut file = StagedFile::create(&save_dir, name, session).await?;
        let cancel = file.cancel.clone();
        loop {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(file.cancelled()),
                next = tokio::time::timeout(idle, field.chunk()) => match next {
                    Ok(Ok(Some(chunk))) => chunk,
                    Ok(Ok(None)) => break,
                    // The phone went away, or sent something that is not multipart. Either
                    // way the file is incomplete; dropping it reports it as interrupted.
                    Ok(Err(_)) => return Err(ApiError::BAD_REQUEST),
                    Err(_) => return Err(ApiError::TIMEOUT),
                },
            };
            if let Err(err) = file.write(&chunk).await {
                return Err(file.fail(err));
            }
        }
        if let Err(err) = file.finish().await {
            return Err(file.fail(err));
        }
        staged.push(file);
    }

    if let Some(sealed) = sealed {
        sealed.verify(idle).await?;
    }
    // Last look before anything gets its name: a file cancelled now is not saved.
    cancelled_while_waiting(&mut staged)?;

    let mut saved_files = Vec::with_capacity(staged.len());
    for file in staged {
        saved_files.push(file.commit(&save_dir)?);
    }
    Ok(Json(UploadResponse { saved_files }))
}

/// A file of this request that has fully arrived and waits for the rest of it was cancelled
/// on the desktop: the request is over. That file ends as cancelled; the others, which
/// cannot be saved without the whole request, as interrupted.
fn cancelled_while_waiting(staged: &mut Vec<StagedFile>) -> Result<(), ApiError> {
    match staged.iter().position(|file| file.cancel.is_cancelled()) {
        Some(at) => Err(staged.swap_remove(at).cancelled()),
        None => Ok(()),
    }
}

/// The name a file sent as `raw` is saved under. Never one that looks like an unfinished
/// upload, which the sweep at the next start would delete (`sanitize_leaf_name` sees to
/// that, for every receive path).
pub(crate) fn upload_name(raw: &str) -> String {
    sanitize_leaf_name(raw)
}

pub(crate) fn storage_error(err: &io::Error) -> ApiError {
    match err.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => ApiError::NO_SPACE,
        _ => ApiError::INTERNAL,
    }
}

/// One file of an upload while it is being received: a temporary file that is removed
/// unless the upload is committed, and the application's view of the transfer.
struct StagedFile {
    name: String,
    bytes: u64,
    /// Open while the file is being received, closed once it is complete: a request may
    /// carry hundreds of photos, and they wait for the end of the request together, which
    /// must not cost a file descriptor each. Declared before `part`: the handle is closed
    /// before the file is removed, which Windows requires.
    file: Option<tokio::fs::File>,
    part: PartFile,
    session: Box<dyn TransferSession>,
    /// The session's cancel signal: the user stopped this file on the desktop.
    cancel: CancellationToken,
    last_progress: Instant,
}

impl StagedFile {
    async fn create(
        save_dir: &Path,
        name: String,
        session: Box<dyn TransferSession>,
    ) -> Result<Self, ApiError> {
        let path = temp_sibling(&save_dir.join(&name));
        // `create_new`: never write through something that is already there.
        let opened = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await;
        match opened {
            Ok(file) => Ok(Self {
                name,
                bytes: 0,
                file: Some(file),
                part: PartFile { path, keep: false },
                cancel: session.cancel_signal(),
                session,
                last_progress: Instant::now(),
            }),
            Err(err) => {
                let refusal = storage_error(&err);
                session.fail(err);
                Err(refusal)
            }
        }
    }

    fn open_file(&mut self) -> io::Result<&mut tokio::fs::File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("the file was already finished"))
    }

    async fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.open_file()?.write_all(chunk).await?;
        self.bytes += chunk.len() as u64;
        if self.last_progress.elapsed() >= PROGRESS_INTERVAL {
            self.last_progress = Instant::now();
            self.session.progress(self.bytes);
        }
        Ok(())
    }

    /// Put everything on disk, not just in the page cache (the name the file is about to
    /// get must never show one that a power cut would leave empty), and close it.
    async fn finish(&mut self) -> io::Result<()> {
        let file = self.open_file()?;
        file.flush().await?;
        file.sync_all().await?;
        self.file = None;
        Ok(())
    }

    fn fail(self, err: io::Error) -> ApiError {
        let refusal = storage_error(&err);
        self.session.fail(err);
        refusal
    }

    /// The user cancelled this file on the desktop: what arrived is removed first, then the
    /// session is dropped, which the application records as cancelled.
    fn cancelled(self) -> ApiError {
        let Self {
            file,
            part,
            session,
            ..
        } = self;
        drop(file);
        drop(part);
        drop(session);
        ApiError::CANCELLED_BY_DESKTOP
    }

    fn commit(mut self, save_dir: &Path) -> Result<UploadedFileInfo, ApiError> {
        // From a phone, so from elsewhere: the system's download mark, before the file has
        // its name (SP-10).
        lightning_storage::mark_received(&self.part.path);
        match claim_unique(save_dir, &self.name, &self.part.path) {
            Ok(saved) => {
                self.part.keep = true;
                let name = saved
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(self.name);
                self.session.complete(self.bytes, Some(saved));
                Ok(UploadedFileInfo {
                    name,
                    bytes: self.bytes,
                })
            }
            Err(err) => Err(self.fail(err)),
        }
    }
}

/// Removes the temporary file when dropped, unless the upload was committed. `Drop` covers
/// what no error path can: the request future being dropped because the connection died.
pub(crate) struct PartFile {
    pub(crate) path: PathBuf,
    pub(crate) keep: bool,
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Give the finished temporary file `part` a name in `dir` that nothing else has, and
/// return it. Never replaces a file, not even one that appears between looking for a free
/// name and taking it: two phones uploading `image.jpg` at once both keep their file.
pub(crate) fn claim_unique(dir: &Path, file_name: &str, part: &Path) -> io::Result<PathBuf> {
    for _ in 0..CLAIM_ATTEMPTS {
        let destination = unique_destination(dir, file_name);
        // A hard link is created only if the name is free, atomically, and then the complete
        // file is simply there: no moment at which the name shows anything less.
        match std::fs::hard_link(part, &destination) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(destination);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => {}
        }
        // No hard links on this file system (FAT, some network shares). Reserve the name
        // with an empty file, which also fails if it is taken, and rename over that.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
        {
            Ok(_) => {
                return match std::fs::rename(part, &destination) {
                    Ok(()) => Ok(destination),
                    Err(err) => {
                        let _ = std::fs::remove_file(&destination);
                        Err(err)
                    }
                };
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Remove temporary upload files that no running upload can own (see [`STALE_PART_AGE`]):
/// what a crash or a power cut in the middle of an upload left in the save directory.
pub(crate) fn sweep_stale_parts(save_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(save_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_temp_sibling(&path) {
            continue;
        }
        let stale = entry.metadata().is_ok_and(|meta| {
            meta.is_file()
                && meta
                    .modified()
                    .ok()
                    .and_then(|modified| now.duration_since(modified).ok())
                    .is_some_and(|age| age >= STALE_PART_AGE)
        });
        if stale && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        debug!(removed, "removed unfinished uploads left by an earlier run");
    }
}

/// The plain side of a sealed upload: the opened bytes as the request body, and the verdict
/// on the sealed ones.
struct SealedUpload {
    plain: SharedPipe,
    verdict: JoinHandle<bool>,
}

/// Turn a signed upload into the request the multipart parser expects: the body opened on
/// the fly, the inner content type in place of the sealed one.
fn open_sealed(
    session: &SignedSession,
    request: Request,
    idle: Duration,
) -> Result<(Request, SealedUpload), ApiError> {
    if !session.body_is_sealed {
        return Err(ApiError::BODY_NOT_SEALED);
    }
    let inner_type = session
        .inner_type
        .as_deref()
        .and_then(|t| HeaderValue::from_str(t).ok())
        .ok_or(ApiError::BAD_REQUEST)?;
    let (mut parts, body) = request.into_parts();
    parts.headers.insert(header::CONTENT_TYPE, inner_type);
    parts.headers.remove(header::CONTENT_LENGTH);

    let key = *session.keys.request_body_key();
    let declared_hash = session.declared_body_hash.clone();
    let (mut plain_tx, plain_rx) = tokio::io::duplex(PIPE_BYTES);
    let verdict = tokio::spawn(async move {
        let mut sealed = StreamReader::new(HashedBody {
            inner: body.into_data_stream(),
            hasher: blake3::Hasher::new(),
            idle,
            waiting_since: None,
        });
        if lightning_crypto::decrypt_stream(&mut sealed, &mut plain_tx, &key)
            .await
            .is_err()
        {
            return false;
        }
        // The sealed stream ended with its final chunk. Anything after it was not sealed
        // by the phone.
        let mut extra = [0u8; 1];
        if !matches!(sealed.read(&mut extra).await, Ok(0)) {
            return false;
        }
        if plain_tx.shutdown().await.is_err() {
            return false;
        }
        let actual_hash = sealed.into_inner().hasher.finalize();
        actual_hash.to_hex().as_str() == declared_hash
    });

    let plain = SharedPipe(Arc::new(Mutex::new(plain_rx)));
    let body = Body::from_stream(ReaderStream::with_capacity(plain.clone(), PIPE_BYTES));
    Ok((
        Request::from_parts(parts, body),
        SealedUpload { plain, verdict },
    ))
}

impl SealedUpload {
    /// Whether the body that arrived is the one the phone signed. Called once the multipart
    /// parser is done, and before any file is given its name.
    async fn verify(mut self, idle: Duration) -> Result<(), ApiError> {
        // The parser stops at the closing boundary. Read on to the end of the body so the
        // task opening it can finish and compare the hash.
        let mut rest = [0u8; 8 * 1024];
        loop {
            match tokio::time::timeout(idle, self.plain.read(&mut rest)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(_)) => {}
                Ok(Err(_)) => return Err(ApiError::BODY_MISMATCH),
                Err(_) => return Err(ApiError::TIMEOUT),
            }
        }
        match (&mut self.verdict).await {
            Ok(true) => Ok(()),
            _ => Err(ApiError::BODY_MISMATCH),
        }
    }
}

impl Drop for SealedUpload {
    fn drop(&mut self) {
        // The handler gave up: stop reading the request body.
        self.verdict.abort();
    }
}

/// The read half of the pipe carrying the opened body, shared between the multipart parser
/// (which owns its body) and [`SealedUpload::verify`], which reads what the parser left.
#[derive(Clone)]
struct SharedPipe(Arc<Mutex<DuplexStream>>);

impl AsyncRead for SharedPipe {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut pipe = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Pin::new(&mut *pipe).poll_read(cx, buf)
    }
}

/// A request body that hashes what passes through it and gives up on a peer that has
/// stopped sending.
struct HashedBody {
    inner: BodyDataStream,
    hasher: blake3::Hasher,
    idle: Duration,
    waiting_since: Option<Pin<Box<Sleep>>>,
}

impl Stream for HashedBody {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_next(cx) {
            Poll::Ready(item) => {
                this.waiting_since = None;
                Poll::Ready(item.map(|chunk| {
                    let chunk = chunk.map_err(io::Error::other)?;
                    this.hasher.update(&chunk);
                    Ok(chunk)
                }))
            }
            Poll::Pending => {
                let idle = this.idle;
                let timer = this
                    .waiting_since
                    .get_or_insert_with(|| Box::pin(tokio::time::sleep(idle)));
                match timer.as_mut().poll(cx) {
                    Poll::Ready(()) => {
                        this.waiting_since = None;
                        Poll::Ready(Some(Err(io::ErrorKind::TimedOut.into())))
                    }
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn part_with(dir: &Path, contents: &str) -> PathBuf {
        let part = temp_sibling(&dir.join("x"));
        std::fs::write(&part, contents).unwrap();
        part
    }

    #[test]
    fn claiming_a_name_never_replaces_what_is_there() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "the user's own file").unwrap();

        let saved = claim_unique(dir.path(), "a.txt", &part_with(dir.path(), "first")).unwrap();
        assert_eq!(saved, dir.path().join("a (2).txt"));
        let saved = claim_unique(dir.path(), "a.txt", &part_with(dir.path(), "second")).unwrap();
        assert_eq!(saved, dir.path().join("a (3).txt"));

        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "the user's own file"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a (2).txt")).unwrap(),
            "first"
        );
        // Only the three files: the temporary ones are gone.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_under_the_wanted_name_is_not_written_through() {
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let target = outside.path().join("target.txt");
        std::os::unix::fs::symlink(&target, dir.path().join("link.txt")).unwrap();

        let saved = claim_unique(dir.path(), "link.txt", &part_with(dir.path(), "data")).unwrap();
        assert_eq!(saved, dir.path().join("link (2).txt"));
        assert!(
            !target.exists(),
            "nothing was written where the link points"
        );
    }

    /// Many writers race for one name at once; every one must end up with its own file.
    #[test]
    fn concurrent_claims_of_one_name_all_survive() {
        let dir = tempdir().unwrap();
        let writers: Vec<_> = (0..16)
            .map(|i| {
                let dir = dir.path().to_path_buf();
                std::thread::spawn(move || {
                    let part = part_with(&dir, &format!("payload {i}"));
                    claim_unique(&dir, "image.jpg", &part).unwrap()
                })
            })
            .collect();
        let mut saved: Vec<PathBuf> = writers.into_iter().map(|w| w.join().unwrap()).collect();
        saved.sort();
        saved.dedup();
        assert_eq!(saved.len(), 16, "every writer got a different name");

        let mut contents: Vec<String> = saved
            .iter()
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        contents.sort();
        let mut expected: Vec<String> = (0..16).map(|i| format!("payload {i}")).collect();
        expected.sort();
        assert_eq!(contents, expected, "no payload was lost or mixed");
    }

    #[test]
    fn an_upload_is_never_named_like_an_unfinished_one() {
        let name = upload_name(".lightning-0123456789abcdef.part");
        assert!(!is_temp_sibling(Path::new(&name)), "{name}");
        assert_eq!(upload_name("../holiday.part"), "holiday.part");
    }

    #[test]
    fn the_sweep_removes_only_old_unfinished_uploads() {
        let dir = tempdir().unwrap();
        let old_part = part_with(dir.path(), "left by a crash");
        let fresh_part = part_with(dir.path(), "being written right now");
        let user_file = dir.path().join("holiday.part");
        std::fs::write(&user_file, "the user's").unwrap();

        let long_ago = SystemTime::now() - STALE_PART_AGE - Duration::from_secs(60);
        for path in [&old_part, &user_file] {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
        }

        sweep_stale_parts(dir.path());
        assert!(!old_part.exists());
        assert!(fresh_part.exists(), "a running upload is left alone");
        assert!(user_file.exists(), "not one of ours");
        // A folder that does not exist yet is fine too.
        sweep_stale_parts(&dir.path().join("missing"));
    }
}
