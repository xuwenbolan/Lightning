//! `/api/v1/uploads`: a file sent in pieces that survives a lost connection.
//!
//! A phone's browser loses its connection more often than a desktop: the OS freezes a tab
//! whose screen went dark, Wi-Fi hands over to another access point, the desktop sleeps for
//! a moment. With one request per file all of that starts the file again from zero. Here the
//! client declares the file first and then sends its bytes in one or more `PUT`s, each saying
//! where it starts (`Upload-Offset`); after a cut it asks how far the desktop got and carries
//! on from there.
//!
//! - `POST /api/v1/uploads` `{"name","size"}` -> 201 [`UploadStatus`]
//! - `PUT /api/v1/uploads/{id}` with `Upload-Offset: n` and bytes from `n` on -> 200
//!   [`UploadStatus`]. A `PUT` takes over from one still running (a connection the client
//!   has given up on but the desktop has not noticed yet), which then ends with 409
//!   `superseded`. An offset past what arrived is 409 `offset_mismatch`; an earlier one
//!   resends what arrived after it.
//! - `GET /api/v1/uploads/{id}` -> [`UploadStatus`]; still answers after the last piece, so
//!   a client whose final response was lost learns that the file was saved.
//! - `DELETE /api/v1/uploads/{id}` -> 204: cancelled, nothing is left behind.
//!
//! The user can also cancel an upload on the desktop (the session's cancel signal), whether
//! or not a piece is arriving at that moment: the piece being written stops, the temporary
//! file is removed, and from then on every request for the upload (`PUT`, `GET`) answers 410
//! `cancelled_by_desktop` until it is forgotten with the finished ones. It cannot be
//! resumed; the phone may only start the file again as a new upload.
//!
//! The bytes go into a temporary sibling in the save directory, which gets its final name
//! (one nothing else has, as for every upload) only once all of them have arrived. An upload
//! nobody touches for `resumable_upload_ttl` is dropped with its temporary file.
//!
//! Bearer clients only (the web page, native apps over TLS): a signed request seals its body
//! as one unit, which defeats sending it in resumable pieces. Scripts on the signed channel
//! use `POST /api/v1/files`.

use crate::auth::Authed;
use crate::clipboard::read_bounded;
use crate::delegate::TransferSession;
use crate::http::ApiError;
use crate::server::AppState;
use crate::upload::{claim_unique, storage_error, upload_name, PartFile, PROGRESS_INTERVAL};
use axum::body::Body;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use futures::StreamExt;
use lightning_storage::safe_path::temp_sibling;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use uuid::Uuid;

pub(crate) const OFFSET_HEADER: HeaderName = HeaderName::from_static("upload-offset");
/// More than any honest declaration (a name and a size).
const MAX_CREATE_BYTES: usize = 4 * 1024;
/// Uploads one phone may have open at once. The page sends one file at a time.
const MAX_OPEN_PER_DEVICE: usize = 8;
const MAX_OPEN: usize = 32;
const MAX_FINISHED: usize = 64;

const SUPERSEDED: ApiError = ApiError::new(StatusCode::CONFLICT, "superseded");
const OFFSET_MISMATCH: ApiError = ApiError::new(StatusCode::CONFLICT, "offset_mismatch");
const BEARER_ONLY: ApiError = ApiError::new(StatusCode::BAD_REQUEST, "bearer_only");

#[derive(Deserialize)]
struct CreateRequest {
    name: String,
    size: u64,
}

/// Where an upload stands.
#[derive(Debug, Serialize)]
pub(crate) struct UploadStatus {
    id: Uuid,
    /// Bytes the desktop has. The next piece starts here.
    offset: u64,
    size: u64,
    /// All bytes arrived and the file has its name.
    complete: bool,
    /// The name the file was saved under, once complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    saved_name: Option<String>,
}

/// The uploads in progress (and, for a while, the ones just finished).
pub(crate) struct ResumableUploads {
    ttl: Duration,
    entries: Mutex<HashMap<Uuid, Arc<Upload>>>,
}

struct Upload {
    id: Uuid,
    device_id: Uuid,
    size: u64,
    /// Bytes on disk. Read without the lock, so a status request never waits for a writer.
    received: AtomicU64,
    saved_name: OnceLock<String>,
    /// The user cancelled it on the desktop. Kept, like a finished upload, only to say so.
    cancelled: AtomicBool,
    /// The task that waits for the session's cancel signal; stopped with the upload.
    watcher: OnceLock<AbortHandle>,
    /// Bumped by every request that takes the upload over (or ends it). A writer that sees
    /// it change stops at the next piece of its body.
    turn: watch::Sender<u64>,
    state: tokio::sync::Mutex<Receiving>,
    last_used: Mutex<Instant>,
}

/// The file while bytes arrive. `None` once it was saved or failed.
struct Receiving {
    /// Declared before `part`: the handle is closed before the file is removed (Windows).
    file: Option<tokio::fs::File>,
    part: PartFile,
    session: Option<Box<dyn TransferSession>>,
    name: String,
    last_progress: Instant,
}

impl ResumableUploads {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Arc<Upload>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The upload `id`, if it belongs to `device_id`. Another phone's upload does not exist
    /// for this one.
    fn get(&self, device_id: Uuid, id: Uuid) -> Option<Arc<Upload>> {
        let upload = self.lock().get(&id).cloned()?;
        (upload.device_id == device_id).then(|| {
            upload.touch();
            upload
        })
    }

    fn has_room_for(&self, device_id: Uuid, abandoned_after: Duration) -> bool {
        let entries = self.lock();
        has_room(&entries, device_id) || abandoned(&entries, device_id, abandoned_after).is_some()
    }

    fn remove(&self, id: Uuid) -> Option<Arc<Upload>> {
        let upload = self.lock().remove(&id)?;
        // A writer still running stops; the temporary file goes with the last reference.
        upload.turn.send_modify(|turn| *turn += 1);
        Some(upload)
    }

    /// Forget uploads nobody has touched for the time to live: the phone went away for good.
    /// Their temporary files are removed and their sessions end as interrupted.
    pub(crate) fn drop_expired(&self) {
        let expired: Vec<Uuid> = self
            .lock()
            .values()
            .filter(|upload| upload.idle_for() >= self.ttl)
            .map(|upload| upload.id)
            .collect();
        for id in expired {
            self.remove(id);
        }
    }

    /// The bridge is stopping.
    pub(crate) fn clear(&self) {
        let all: Vec<Uuid> = self.lock().keys().copied().collect();
        for id in all {
            self.remove(id);
        }
    }
}

/// Wait for the user to cancel `upload` on the desktop, then end it: called right after the
/// upload is created, so a cancel is seen also while no piece is arriving.
fn watch_for_cancel(upload: &Arc<Upload>, cancel: tokio_util::sync::CancellationToken) {
    let weak: Weak<Upload> = Arc::downgrade(upload);
    let task = tokio::spawn(async move {
        cancel.cancelled().await;
        if let Some(upload) = weak.upgrade() {
            upload.cancel_by_desktop().await;
        }
    });
    let _ = upload.watcher.set(task.abort_handle());
}

impl Drop for Upload {
    fn drop(&mut self) {
        if let Some(watcher) = self.watcher.get() {
            watcher.abort();
        }
    }
}

impl Upload {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Still taking bytes: neither saved nor cancelled.
    fn is_open(&self) -> bool {
        self.saved_name.get().is_none() && !self.is_cancelled()
    }

    /// The user cancelled the upload on the desktop. A piece being written stops (it sees the
    /// new turn and answers `cancelled_by_desktop`); once it has let go, the temporary file is
    /// removed and the session dropped, which the application records as cancelled. Too late
    /// if the file was saved already: it stays saved and its session completed.
    async fn cancel_by_desktop(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.turn.send_modify(|turn| *turn += 1);
        let mut receiving = self.state.lock().await;
        if self.saved_name.get().is_some() {
            return;
        }
        receiving.file = None;
        if !receiving.part.keep {
            let _ = std::fs::remove_file(&receiving.part.path);
            receiving.part.keep = true;
        }
        drop(receiving.session.take());
        self.touch();
    }

    fn touch(&self) {
        *self
            .last_used
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn idle_for(&self) -> Duration {
        self.last_used
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
    }

    fn status(&self) -> UploadStatus {
        let saved_name = self.saved_name.get().cloned();
        UploadStatus {
            id: self.id,
            offset: self.received.load(Ordering::SeqCst),
            size: self.size,
            complete: saved_name.is_some(),
            saved_name,
        }
    }
}

impl Receiving {
    fn file(&mut self) -> io::Result<&mut tokio::fs::File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("the upload has ended"))
    }

    fn fail(&mut self, err: io::Error) -> ApiError {
        let refusal = storage_error(&err);
        self.file = None;
        if let Some(session) = self.session.take() {
            session.fail(err);
        }
        refusal
    }
}

/// Whether another upload may be opened for `device_id`. Finished ones do not count: they
/// are kept only to answer a client that lost the last response.
fn has_room(entries: &HashMap<Uuid, Arc<Upload>>, device_id: Uuid) -> bool {
    let open = entries.values().filter(|u| u.is_open());
    let (mut mine, mut all) = (0, 0);
    for upload in open {
        all += 1;
        if upload.device_id == device_id {
            mine += 1;
        }
    }
    mine < MAX_OPEN_PER_DEVICE && all < MAX_OPEN
}

/// The upload of `device_id` that has waited longest for its next piece, if that is longer
/// than any piece can stall (`abandoned_after`): no request is writing it, and the phone that
/// opened it is most likely gone for good (a page reloaded mid-upload forgets its uploads).
/// Without this, a phone reloading the page a few times would be refused for the whole
/// time to live.
fn abandoned(
    entries: &HashMap<Uuid, Arc<Upload>>,
    device_id: Uuid,
    abandoned_after: Duration,
) -> Option<Uuid> {
    entries
        .values()
        .filter(|u| u.device_id == device_id && u.is_open())
        .map(|u| (u.idle_for(), u.id))
        .filter(|&(idle, _)| idle >= abandoned_after)
        .max_by_key(|&(idle, _)| idle)
        .map(|(_, id)| id)
}

/// Finished (and cancelled) uploads are remembered for the time to live, but no more than
/// [`MAX_FINISHED`] of them: a phone sending hundreds of photos would otherwise pile them up.
fn forget_oldest_finished(entries: &mut HashMap<Uuid, Arc<Upload>>) {
    let mut finished: Vec<(Duration, Uuid)> = entries
        .values()
        .filter(|u| !u.is_open())
        .map(|u| (u.idle_for(), u.id))
        .collect();
    if finished.len() < MAX_FINISHED {
        return;
    }
    // Longest idle first; room for the one about to be added.
    finished.sort_unstable_by_key(|&(idle, _)| std::cmp::Reverse(idle));
    let excess = finished.len() + 1 - MAX_FINISHED;
    for (_, id) in finished.into_iter().take(excess) {
        entries.remove(&id);
    }
}

fn refuse_signed(authed: &Authed) -> Result<(), ApiError> {
    match authed.signed() {
        Some(_) => Err(BEARER_ONLY),
        None => Ok(()),
    }
}

pub(crate) async fn create(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    body: Body,
) -> Result<Response, ApiError> {
    refuse_signed(&authed)?;
    let body = tokio::time::timeout(
        state.limits.body_read_timeout,
        read_bounded(body, MAX_CREATE_BYTES),
    )
    .await
    .map_err(|_| ApiError::TIMEOUT)??;
    let request: CreateRequest =
        serde_json::from_slice(&body).map_err(|_| ApiError::BAD_REQUEST)?;
    let name = upload_name(&request.name);

    let uploads = &state.resumable_uploads;
    let abandoned_after = state.limits.transfer_idle_timeout;
    if !uploads.has_room_for(authed.device.id, abandoned_after) {
        return Err(ApiError::BUSY);
    }

    let save_dir = state.delegate.save_dir();
    tokio::fs::create_dir_all(&save_dir)
        .await
        .map_err(|err| storage_error(&err))?;
    let path = temp_sibling(&save_dir.join(&name));
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await
        .map_err(|err| storage_error(&err))?;
    let part = PartFile { path, keep: false };

    let mut entries = uploads.lock();
    // Checked again under the lock: another request may have opened one meanwhile.
    let mut evicted = None;
    if !has_room(&entries, authed.device.id) {
        if let Some(old) = abandoned(&entries, authed.device.id, abandoned_after) {
            evicted = entries.remove(&old);
        }
    }
    if let Some(old) = &evicted {
        old.turn.send_modify(|turn| *turn += 1);
    }
    if !has_room(&entries, authed.device.id) {
        drop(entries);
        return Err(ApiError::BUSY);
    }
    forget_oldest_finished(&mut entries);
    // Begun only once the upload exists, so a refusal never shows up in the desktop's
    // activity, and before anyone can send a piece, so its end is always reported.
    let session = state.delegate.begin_upload(&authed.device, &name);
    let cancel = session.cancel_signal();
    let id = Uuid::new_v4();
    let upload = Arc::new(Upload {
        id,
        device_id: authed.device.id,
        size: request.size,
        received: AtomicU64::new(0),
        saved_name: OnceLock::new(),
        cancelled: AtomicBool::new(false),
        watcher: OnceLock::new(),
        turn: watch::Sender::new(0),
        state: tokio::sync::Mutex::new(Receiving {
            file: Some(file),
            part,
            session: Some(session),
            name,
            last_progress: Instant::now(),
        }),
        last_used: Mutex::new(Instant::now()),
    });
    entries.insert(id, upload.clone());
    drop(entries);
    watch_for_cancel(&upload, cancel);
    // Its temporary file is removed and its session ends here, outside the lock.
    drop(evicted);
    Ok((StatusCode::CREATED, Json(upload.status())).into_response())
}

pub(crate) async fn status(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    UrlPath(id): UrlPath<Uuid>,
) -> Result<Json<UploadStatus>, ApiError> {
    refuse_signed(&authed)?;
    let upload = state
        .resumable_uploads
        .get(authed.device.id, id)
        .ok_or(ApiError::NOT_FOUND)?;
    if upload.is_cancelled() {
        return Err(ApiError::CANCELLED_BY_DESKTOP);
    }
    Ok(Json(upload.status()))
}

pub(crate) async fn cancel(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    UrlPath(id): UrlPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    refuse_signed(&authed)?;
    let uploads = &state.resumable_uploads;
    uploads
        .get(authed.device.id, id)
        .ok_or(ApiError::NOT_FOUND)?;
    uploads.remove(id);
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn put_piece(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    UrlPath(id): UrlPath<Uuid>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let upload = match refuse_signed(&authed).and_then(|()| {
        state
            .resumable_uploads
            .get(authed.device.id, id)
            .ok_or(ApiError::NOT_FOUND)
    }) {
        Ok(upload) => upload,
        Err(error) => return error.into_response(),
    };
    match receive(&state, &upload, &headers, body).await {
        Ok(()) => Json(upload.status()).into_response(),
        Err(error) => {
            if error.status.is_server_error() {
                // The file cannot be written: the upload is over.
                state.resumable_uploads.remove(id);
            }
            let mut response = error.into_response();
            // Where to go on from, so a client need not ask.
            response.headers_mut().insert(
                OFFSET_HEADER,
                HeaderValue::from(upload.received.load(Ordering::SeqCst)),
            );
            response
        }
    }
}

async fn receive(
    state: &AppState,
    upload: &Upload,
    headers: &HeaderMap,
    body: Body,
) -> Result<(), ApiError> {
    let offset = headers
        .get(&OFFSET_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .ok_or(ApiError::BAD_REQUEST)?;

    // Take the upload over. A writer still holding it (its client gave up on a connection
    // that has not failed on this side yet) sees the new turn and lets go.
    let mut turns = upload.turn.subscribe();
    let mine = {
        let mut mine = 0;
        upload.turn.send_modify(|turn| {
            *turn += 1;
            mine = *turn;
        });
        mine
    };
    turns.mark_unchanged();
    let mut receiving = upload.state.lock().await;
    if upload.is_cancelled() {
        return Err(ApiError::CANCELLED_BY_DESKTOP);
    }
    if *turns.borrow_and_update() != mine {
        return Err(SUPERSEDED);
    }

    if upload.saved_name.get().is_some() {
        // A repeat of the last piece, whose answer was lost.
        return if offset == upload.size {
            Ok(())
        } else {
            Err(OFFSET_MISMATCH)
        };
    }
    let received = upload.received.load(Ordering::SeqCst);
    if offset > received {
        return Err(OFFSET_MISMATCH);
    }
    // An earlier offset: the client resends what it is not sure arrived. A piece that was
    // cut may also have left a partial write behind; either way the file goes back to the
    // offset and continues from there.
    let file = receiving.file().map_err(|_| ApiError::NOT_FOUND)?;
    let rewound = async {
        file.flush().await?;
        file.set_len(offset).await?;
        file.seek(SeekFrom::Start(offset)).await.map(drop)
    }
    .await;
    if let Err(err) = rewound {
        return Err(receiving.fail(err));
    }
    upload.received.store(offset, Ordering::SeqCst);

    let idle = state.limits.transfer_idle_timeout;
    let mut stream = body.into_data_stream();
    let mut written = offset;
    let outcome = loop {
        let chunk = tokio::select! {
            biased;
            _ = turns.changed() => break Err(if upload.is_cancelled() {
                ApiError::CANCELLED_BY_DESKTOP
            } else {
                SUPERSEDED
            }),
            next = tokio::time::timeout(idle, stream.next()) => match next {
                Ok(Some(Ok(chunk))) => chunk,
                Ok(None) => break Ok(()),
                // The client went away or stalled. What arrived is kept for the resume.
                Ok(Some(Err(_))) => break Err(ApiError::BAD_REQUEST),
                Err(_) => break Err(ApiError::TIMEOUT),
            },
        };
        if written + chunk.len() as u64 > upload.size {
            break Err(ApiError::TOO_LARGE);
        }
        let file = receiving.file().map_err(|_| ApiError::NOT_FOUND)?;
        if let Err(err) = file.write_all(&chunk).await {
            return Err(receiving.fail(err));
        }
        written += chunk.len() as u64;
        upload.received.store(written, Ordering::SeqCst);
        upload.touch();
        if receiving.last_progress.elapsed() >= PROGRESS_INTERVAL {
            receiving.last_progress = Instant::now();
            if let Some(session) = receiving.session.as_mut() {
                session.progress(written);
            }
        }
    };
    // What arrived is on its way to disk before the next piece is allowed in.
    let flushed = match receiving.file() {
        Ok(file) => file.flush().await,
        Err(err) => Err(err),
    };
    if let Err(err) = flushed {
        return Err(receiving.fail(err));
    }
    outcome?;

    if written == upload.size {
        // Cancelled while this piece was arriving: the file must not get its name.
        if upload.is_cancelled() {
            return Err(ApiError::CANCELLED_BY_DESKTOP);
        }
        let save_dir = state.delegate.save_dir();
        let saved = finish(&mut receiving, &save_dir, upload.size).await?;
        let _ = upload.saved_name.set(saved);
    }
    Ok(())
}

/// All bytes are here: put them on disk for good and give the file its name.
async fn finish(receiving: &mut Receiving, save_dir: &Path, size: u64) -> Result<String, ApiError> {
    let synced = match receiving.file() {
        Ok(file) => file.sync_all().await,
        Err(err) => Err(err),
    };
    if let Err(err) = synced {
        return Err(receiving.fail(err));
    }
    receiving.file = None;
    // From a phone, so from elsewhere: the system's download mark, before the file has its
    // name (SP-10), as for `POST /api/v1/files`. The phone page sends every file this way.
    lightning_storage::mark_received(&receiving.part.path);
    match claim_unique(save_dir, &receiving.name, &receiving.part.path) {
        Ok(saved) => {
            receiving.part.keep = true;
            let name = saved
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| receiving.name.clone());
            if let Some(session) = receiving.session.take() {
                session.complete(size, Some(saved));
            }
            Ok(name)
        }
        Err(err) => Err(receiving.fail(err)),
    }
}
