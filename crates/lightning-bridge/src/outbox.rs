//! The phone's side of the outbox: listing what the desktop queued, and downloading it.
//!
//! Downloads behave the way mobile browsers and download managers expect of a file server:
//! `HEAD` and probes cost nothing, `Range` (with `If-Range` / `If-Match`) resumes after an
//! interruption or fetches in segments, and a download link stays good for retries. A
//! download through a link counts as done once the bytes its responses have sent cover the
//! whole file; until then nothing is recorded as delivered.
//!
//! The user can cancel a download on the desktop. The response being sent stops at its next
//! chunk and ends as an error (the browser shows a failed download), the download's session
//! is dropped at once (recorded as cancelled), the link answers 410 `cancelled_by_desktop`
//! from then on, and the item is listed with `cancelled_by_desktop: true` until the phone
//! asks for a new link, so the page can say what happened. The item itself stays queued.

use crate::auth::{Authed, Channel, Delivery, DeliveryWatcher, WholeTransfer};
use crate::delegate::TransferSession;
use crate::http::ApiError;
use crate::server::AppState;
use axum::body::{Body, Bytes};
use axum::extract::{Path as UrlPath, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use futures::Stream;
use lightning_proto::OutboxItem;
use lightning_storage::safe_path::sanitize_file_name;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::SeekFrom;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::task::AbortHandle;
use tokio_util::io::ReaderStream;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};
use uuid::Uuid;

/// Links alive at once. A page asks for one per tap on "download"; expired ones go first.
const MAX_LINKS: usize = 512;
const READ_CHUNK_BYTES: usize = 128 * 1024;

#[derive(Debug, Serialize)]
pub(crate) struct OutboxEntry {
    id: Uuid,
    name: String,
    size_bytes: u64,
    downloads: u32,
    created_at: DateTime<Utc>,
    /// The phone's last download of it was cancelled on the desktop.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    cancelled_by_desktop: bool,
}

impl OutboxEntry {
    fn new(item: OutboxItem, cancelled_by_desktop: bool) -> Self {
        // Deliberately drops `path`: the phone never learns where the file lives on the desktop.
        Self {
            id: item.id,
            name: item.name,
            size_bytes: item.size_bytes,
            downloads: item.downloads,
            created_at: item.created_at,
            cancelled_by_desktop,
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct OutboxLinkResponse {
    url: String,
}

pub(crate) async fn list_outbox(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
) -> Json<Vec<OutboxEntry>> {
    let items = state.delegate.list_outbox(&authed.device).await;
    let links = &state.download_links;
    Json(
        items
            .into_iter()
            .map(|item| {
                let cancelled = links.was_cancelled(item.id);
                OutboxEntry::new(item, cancelled)
            })
            .collect(),
    )
}

pub(crate) async fn dismiss_item(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    UrlPath(id): UrlPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    if state.delegate.dismiss_outbox_item(&authed.device, id).await {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NOT_FOUND)
    }
}

/// A browser's own downloader cannot send an `Authorization` header, so the page trades its
/// token for a link that is good for this one file.
pub(crate) async fn issue_link(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    UrlPath(id): UrlPath<Uuid>,
) -> Result<Json<OutboxLinkResponse>, ApiError> {
    if !state.bearer_allowed() {
        // The link would travel in the clear, and so would the file it unlocks.
        return Err(ApiError::TLS_REQUIRED);
    }
    let item = state
        .delegate
        .get_outbox_item(&authed.device, id)
        .await
        .ok_or(ApiError::NOT_FOUND)?;
    // Say so now: a link to a file that is gone would look like a download that started.
    if !tokio::fs::metadata(&item.path)
        .await
        .is_ok_and(|meta| meta.is_file())
    {
        return Err(ApiError::SOURCE_GONE);
    }
    let token = state.download_links.issue(authed.device.id, id);
    Ok(Json(OutboxLinkResponse {
        url: format!("/api/v1/outbox/{id}/download?t={token}"),
    }))
}

/// Streams a queued file, whole or a range of it. Reached with a download link (`?t=`, for
/// browser downloads) or with the usual credentials (for scripted clients).
pub(crate) async fn download_item(
    State(state): State<AppState>,
    Extension(authed): Extension<Authed>,
    method: Method,
    headers: HeaderMap,
    UrlPath(id): UrlPath<Uuid>,
) -> Result<Response, ApiError> {
    let link = match &authed.channel {
        // A link opens exactly the file it was issued for.
        Channel::Link(link) if link.item_id != id => return Err(ApiError::UNAUTHORIZED),
        // Its download was cancelled on the desktop: the browser's retries must not restart it.
        Channel::Link(link) if link.is_cancelled() => return Err(ApiError::CANCELLED_BY_DESKTOP),
        Channel::Link(link) => Some(link.clone()),
        _ => None,
    };
    // Asked again on every request: an item removed on the desktop is gone for its links too.
    let item = state
        .delegate
        .get_outbox_item(&authed.device, id)
        .await
        .ok_or(ApiError::NOT_FOUND)?;
    let mut file = tokio::fs::File::open(&item.path)
        .await
        .map_err(|_| ApiError::SOURCE_GONE)?;
    let meta = file.metadata().await.map_err(|_| ApiError::SOURCE_GONE)?;
    if !meta.is_file() {
        return Err(ApiError::SOURCE_GONE);
    }
    let len = meta.len();
    let fingerprint = fingerprint(&mut file, &meta)
        .await
        .map_err(|_| ApiError::SOURCE_GONE)?;
    let validators = Validators::of(len, meta.modified().ok(), &fingerprint);

    if let Some(if_match) = header_str(&headers, header::IF_MATCH) {
        if !validators.matches_etag_list(if_match) {
            return Err(ApiError::PRECONDITION_FAILED);
        }
    }
    let range = match header_str(&headers, header::RANGE) {
        // A range held against a different version of the file is ignored and the whole
        // file sent, so the client starts over instead of gluing two versions together.
        Some(range)
            if header_str(&headers, header::IF_RANGE)
                .is_none_or(|if_range| validators.matches_if_range(if_range)) =>
        {
            parse_range(range, len)
        }
        _ => RangeRequest::Whole,
    };

    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, content_type_for(&item.name))
        .header(header::CONTENT_DISPOSITION, content_disposition(&item.name))
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, &validators.etag)
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(last_modified) = &validators.last_modified {
        response = response.header(header::LAST_MODIFIED, last_modified);
    }
    let (start, end) = match range {
        RangeRequest::Whole => (0, len),
        RangeRequest::Part { start, end } => {
            response = response.status(StatusCode::PARTIAL_CONTENT).header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{}/{len}", end - 1),
            );
            (start, end)
        }
        RangeRequest::Unsatisfiable => {
            return response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(Body::empty())
                .map_err(|_| ApiError::INTERNAL);
        }
    };
    response = response.header(header::CONTENT_LENGTH, end - start);

    if method == Method::HEAD {
        // A probe: nothing is sent, nothing is counted, and a link is not used up.
        return response.body(Body::empty()).map_err(|_| ApiError::INTERNAL);
    }

    // Always: taking the fingerprint moved the position.
    file.seek(SeekFrom::Start(start))
        .await
        .map_err(|_| ApiError::SOURCE_GONE)?;

    let begin = || state.delegate.begin_outbox_download(&authed.device, &item);
    let (delivery, cancel) = match link {
        Some(link) => {
            let link = link.started(begin);
            let cancel = link.cancel_signal();
            let delivery = Delivery::new(LinkDelivery {
                link,
                start,
                end,
                sent: 0,
                total_bytes: len,
                finished: false,
            });
            (Some(delivery), cancel)
        }
        // Without a link nothing ties one request to the next, so only a response that
        // carries the whole file stands for a download. Ending with the last byte is not
        // enough: that is also what a probe of the file's tail does.
        None if start == 0 && end == len => {
            let session = begin();
            let cancel = Some(session.cancel_signal());
            let delivery = Delivery::new(WholeTransfer {
                session,
                total_bytes: len,
            });
            (Some(delivery), cancel)
        }
        None => (None, None),
    };
    let body = Body::from_stream(ExactLength {
        inner: ReaderStream::with_capacity(file.take(end - start), READ_CHUNK_BYTES),
        remaining: end - start,
        cancelled: cancel.map(|token| Box::pin(token.cancelled_owned())),
        stopped: false,
    });
    let mut response = response.body(body).map_err(|_| ApiError::INTERNAL)?;
    if let Some(delivery) = delivery {
        response.extensions_mut().insert(delivery);
    }
    Ok(response)
}

/// A file's bytes as a stream that fails if the file ends before `remaining` bytes were
/// read. A file that shrank while it was being sent must end the response as an error,
/// never as a download that looks complete. So does a download cancelled on the desktop.
struct ExactLength {
    inner: ReaderStream<tokio::io::Take<tokio::fs::File>>,
    remaining: u64,
    /// Fires when the user cancels the download this response is part of.
    cancelled: Option<Pin<Box<WaitForCancellationFutureOwned>>>,
    stopped: bool,
}

impl Stream for ExactLength {
    type Item = std::io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.stopped {
            return Poll::Ready(None);
        }
        if let Some(cancelled) = self.cancelled.as_mut() {
            if cancelled.as_mut().poll(cx).is_ready() {
                // Nothing more of this body: the error is its end.
                self.stopped = true;
                return Poll::Ready(Some(Err(std::io::ErrorKind::Interrupted.into())));
            }
        }
        let item = std::task::ready!(Pin::new(&mut self.inner).poll_next(cx));
        Poll::Ready(match item {
            Some(Ok(chunk)) => {
                self.remaining = self.remaining.saturating_sub(chunk.len() as u64);
                Some(Ok(chunk))
            }
            None if self.remaining > 0 => {
                self.remaining = 0;
                Some(Err(std::io::ErrorKind::UnexpectedEof.into()))
            }
            other => other,
        })
    }
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// Bytes read from each end of a file for its fingerprint.
const FINGERPRINT_SAMPLE_BYTES: u64 = 64 * 1024;

/// What tells one version of a file from another beyond its size and modification time,
/// which alone do not: NTFS stamps the time from a clock that moves in ticks of about
/// 15.6 ms (exFAT 10 ms, FAT 2 s, HFS+ 1 s), so a same-size rewrite within one tick keeps
/// it, and copy tools carry a file's time over to its replacement. So it covers
/// - the file's identity: device and inode on Unix, volume and file index (and creation
///   time) on Windows. They change when the file is replaced (written elsewhere and renamed
///   over it, deleted and copied again); a creation time alone would not, as Windows hands
///   a deleted file's creation time on to a new one of that name for 15 s ("tunnelling");
/// - on Unix the status-change time, which every write moves and nothing can set back;
/// - its first and last 64 KiB, which catches a rewrite within one clock tick that changed
///   how the file starts or ends (headers, appended data, re-encoded media) without reading
///   the whole file on every request.
async fn fingerprint(
    file: &mut tokio::fs::File,
    meta: &std::fs::Metadata,
) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(32 + 2 * FINGERPRINT_SAMPLE_BYTES as usize);
    for part in file_identity(file, meta) {
        out.extend_from_slice(&part.to_le_bytes());
    }
    let len = meta.len();
    let head = len.min(FINGERPRINT_SAMPLE_BYTES);
    file.seek(SeekFrom::Start(0)).await?;
    read_exactly(file, head, &mut out).await?;
    let tail_start = len.saturating_sub(FINGERPRINT_SAMPLE_BYTES).max(head);
    if tail_start < len {
        file.seek(SeekFrom::Start(tail_start)).await?;
        read_exactly(file, len - tail_start, &mut out).await?;
    }
    Ok(out)
}

/// Appends `n` bytes from the file's position, or fails if it ends before that.
async fn read_exactly(
    file: &mut tokio::fs::File,
    n: u64,
    out: &mut Vec<u8>,
) -> std::io::Result<()> {
    let read = file.take(n).read_to_end(out).await?;
    if (read as u64) < n {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

#[cfg(unix)]
fn file_identity(_file: &tokio::fs::File, meta: &std::fs::Metadata) -> [i64; 4] {
    use std::os::unix::fs::MetadataExt;
    #[allow(clippy::cast_possible_wrap)]
    [
        meta.dev() as i64,
        meta.ino() as i64,
        meta.ctime(),
        meta.ctime_nsec(),
    ]
}

#[cfg(windows)]
fn file_identity(file: &tokio::fs::File, meta: &std::fs::Metadata) -> [i64; 4] {
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is valid, and the handle is the open
    // file's, alive for the call.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0;
    let (volume, index) = if ok {
        (
            i64::from(info.dwVolumeSerialNumber),
            (i64::from(info.nFileIndexHigh) << 32) | i64::from(info.nFileIndexLow),
        )
    } else {
        (0, 0)
    };
    #[allow(clippy::cast_possible_wrap)]
    [volume, index, meta.creation_time() as i64, 0]
}

#[cfg(not(any(unix, windows)))]
fn file_identity(_file: &tokio::fs::File, _meta: &std::fs::Metadata) -> [i64; 4] {
    [0; 4]
}

/// What identifies one version of a file to a client that resumes: a strong ETag from its
/// size, modification time and [`fingerprint`], and the modification time as an HTTP date.
/// (A date in `If-Range` is only as fine as HTTP dates, one second; browsers resume with
/// the ETag.)
struct Validators {
    etag: String,
    last_modified: Option<String>,
    modified_secs: Option<i64>,
}

impl Validators {
    fn of(len: u64, modified: Option<SystemTime>, fingerprint: &[u8]) -> Self {
        let since_epoch = modified.and_then(|m| m.duration_since(SystemTime::UNIX_EPOCH).ok());
        let mut hasher = blake3::Hasher::new();
        match since_epoch {
            Some(d) => {
                hasher.update(&[1]);
                hasher.update(&d.as_secs().to_le_bytes());
                hasher.update(&d.subsec_nanos().to_le_bytes());
            }
            None => {
                hasher.update(&[0]);
            }
        }
        hasher.update(fingerprint);
        let version = hasher.finalize();
        let etag = format!("\"{len:x}-{}\"", hex::encode(&version.as_bytes()[..12]));
        let modified_secs = since_epoch.and_then(|d| i64::try_from(d.as_secs()).ok());
        let last_modified = modified_secs
            .and_then(|secs| DateTime::<Utc>::from_timestamp(secs, 0))
            .map(|at| at.format("%a, %d %b %Y %H:%M:%S GMT").to_string());
        Self {
            etag,
            last_modified,
            modified_secs,
        }
    }

    /// `If-Match`: `*` or a list of entity tags, compared strongly.
    fn matches_etag_list(&self, list: &str) -> bool {
        list.split(',')
            .map(str::trim)
            .any(|tag| tag == "*" || tag == self.etag)
    }

    /// `If-Range`: one entity tag, or the date the client was given as `Last-Modified`.
    fn matches_if_range(&self, value: &str) -> bool {
        let value = value.trim();
        if value.starts_with('"') || value.starts_with("W/") {
            return value == self.etag;
        }
        match (DateTime::parse_from_rfc2822(value), self.modified_secs) {
            (Ok(date), Some(modified)) => date.timestamp() == modified,
            _ => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RangeRequest {
    /// No usable `Range`: send the whole file.
    Whole,
    /// Bytes `start..end` (end exclusive).
    Part {
        start: u64,
        end: u64,
    },
    Unsatisfiable,
}

/// One byte range of a file of `len` bytes. Several ranges at once are not supported and,
/// as HTTP allows, answered with the whole file; so is anything that is not a byte range.
fn parse_range(value: &str, len: u64) -> RangeRequest {
    let Some(spec) = value.trim().strip_prefix("bytes=") else {
        return RangeRequest::Whole;
    };
    if spec.contains(',') {
        return RangeRequest::Whole;
    }
    let Some((first, last)) = spec.trim().split_once('-') else {
        return RangeRequest::Whole;
    };
    let (first, last) = (first.trim(), last.trim());
    let number = |text: &str| text.parse::<u64>().ok();
    match (first.is_empty(), last.is_empty()) {
        // "-n": the last n bytes.
        (true, false) => match number(last) {
            Some(0) => RangeRequest::Unsatisfiable,
            Some(suffix) if len > 0 => RangeRequest::Part {
                start: len.saturating_sub(suffix),
                end: len,
            },
            Some(_) => RangeRequest::Unsatisfiable,
            None => RangeRequest::Whole,
        },
        // "a-" and "a-b".
        (false, _) => {
            let Some(start) = number(first) else {
                return RangeRequest::Whole;
            };
            let last_byte = if last.is_empty() {
                Some(u64::MAX)
            } else {
                number(last)
            };
            match last_byte {
                None => RangeRequest::Whole,
                Some(last_byte) if last_byte < start => RangeRequest::Whole,
                Some(_) if start >= len => RangeRequest::Unsatisfiable,
                Some(last_byte) => RangeRequest::Part {
                    start,
                    end: last_byte.saturating_add(1).min(len),
                },
            }
        }
        (true, true) => RangeRequest::Whole,
    }
}

/// `attachment` with an ASCII fallback name plus the RFC 5987 UTF-8 name, so Chinese file
/// names survive the download.
fn content_disposition(name: &str) -> String {
    let safe = sanitize_file_name(name);
    let ascii: String = safe
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' && c != ';' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for b in safe.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

/// The media type by extension, for the kinds of file people send to a phone. Android files a
/// download by this: with the right type a photo lands in the gallery, not just in a folder.
fn content_type_for(name: &str) -> HeaderValue {
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    HeaderValue::from_static(match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        "epub" => "application/epub+zip",
        "txt" | "log" | "md" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "json" => "application/json",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        // Everything else, HTML and SVG included, is only ever saved, never rendered.
        _ => "application/octet-stream",
    })
}

/// Download links: `token -> (device, item)`.
///
/// A link is not single-use. Browsers hand a download to a separate downloader that may
/// probe the URL first, fetch in segments, and retry or resume after an interruption; each
/// of those is another request for the same URL. A link stays valid for `ttl` after its last
/// use (a response still streaming counts as use) and is checked against the device and the
/// item on every request, so unpairing the phone or removing the item ends it at once.
pub(crate) struct DownloadLinks {
    links: Mutex<HashMap<String, Arc<DownloadLink>>>,
    ttl: Duration,
    cancelled_items: CancelledItems,
}

/// The items whose last download was cancelled on the desktop, until a new link is issued.
type CancelledItems = Arc<Mutex<HashSet<Uuid>>>;

pub(crate) struct DownloadLink {
    pub(crate) device_id: Uuid,
    pub(crate) item_id: Uuid,
    ttl: Duration,
    state: Mutex<LinkState>,
    cancelled_items: CancelledItems,
}

struct LinkState {
    expires: Instant,
    /// The download this link stands for, from its first request until the last byte is
    /// sent. Dropped unfinished when the link expires: that is the interrupted download.
    session: Option<Box<dyn TransferSession>>,
    /// The byte ranges this link's responses have sent so far, sorted and merged.
    sent: Vec<(u64, u64)>,
    completed: bool,
    /// The session's cancel signal, while there is a session.
    cancel: Option<CancellationToken>,
    /// The task waiting for that signal.
    watcher: Option<AbortHandle>,
    /// The download was cancelled on the desktop: this link is done.
    cancelled: bool,
}

impl LinkState {
    /// Note that bytes `start..end` went out. Returns whether every byte of a file of `len`
    /// bytes now has.
    fn cover(&mut self, start: u64, end: u64, len: u64) -> bool {
        if start < end {
            self.sent.push((start, end));
            self.sent.sort_unstable();
            let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.sent.len());
            for &(from, to) in &self.sent {
                match merged.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => merged.push((from, to)),
                }
            }
            self.sent = merged;
        }
        len == 0
            || self
                .sent
                .first()
                .is_some_and(|&(from, to)| from == 0 && to >= len)
    }
}

impl DownloadLinks {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            links: Mutex::default(),
            ttl,
            cancelled_items: Arc::default(),
        }
    }

    /// Whether the last download of `item_id` was cancelled on the desktop (and the phone
    /// has not asked for a new link since).
    pub(crate) fn was_cancelled(&self, item_id: Uuid) -> bool {
        self.cancelled_items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&item_id)
    }

    pub(crate) fn issue(&self, device_id: Uuid, item_id: Uuid) -> String {
        self.cancelled_items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&item_id);
        let token = lightning_crypto::generate_pairing_token();
        let link = Arc::new(DownloadLink {
            device_id,
            item_id,
            ttl: self.ttl,
            state: Mutex::new(LinkState {
                expires: Instant::now() + self.ttl,
                session: None,
                sent: Vec::new(),
                completed: false,
                cancel: None,
                watcher: None,
                cancelled: false,
            }),
            cancelled_items: self.cancelled_items.clone(),
        });
        let evicted = {
            let mut links = self.lock();
            let mut evicted = take_expired(&mut links, Instant::now());
            if links.len() >= MAX_LINKS {
                // Still full of live links: the one that expires soonest makes room.
                let soonest = links
                    .iter()
                    .min_by_key(|(_, link)| link.expires())
                    .map(|(token, _)| token.clone());
                if let Some(link) = soonest.and_then(|token| links.remove(&token)) {
                    evicted.push(link);
                }
            }
            links.insert(token.clone(), link);
            evicted
        };
        // Outside the lock: dropping a link may close a download, which the application
        // records.
        drop(evicted);
        token
    }

    /// The link for `token` if it is still valid; using it keeps it alive.
    pub(crate) fn get(&self, token: &str) -> Option<Arc<DownloadLink>> {
        let link = self.lock().get(token).cloned()?;
        link.touch_if_fresh().then_some(link)
    }

    pub(crate) fn drop_expired(&self) {
        let expired = take_expired(&mut self.lock(), Instant::now());
        drop(expired);
    }

    pub(crate) fn clear(&self) {
        let all: Vec<_> = self.lock().drain().collect();
        drop(all);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<DownloadLink>>> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn take_expired(
    links: &mut HashMap<String, Arc<DownloadLink>>,
    now: Instant,
) -> Vec<Arc<DownloadLink>> {
    let expired: Vec<String> = links
        .iter()
        .filter(|(_, link)| link.expires() <= now)
        .map(|(token, _)| token.clone())
        .collect();
    expired
        .into_iter()
        .filter_map(|token| links.remove(&token))
        .collect()
}

impl Drop for DownloadLink {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(watcher) = state.watcher.take() {
            watcher.abort();
        }
    }
}

impl DownloadLink {
    fn state(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn expires(&self) -> Instant {
        self.state().expires
    }

    fn touch_if_fresh(&self) -> bool {
        let mut state = self.state();
        let now = Instant::now();
        if state.expires <= now {
            return false;
        }
        state.expires = now + self.ttl;
        true
    }

    fn touch(&self) {
        self.state().expires = Instant::now() + self.ttl;
    }

    /// A request with a body arrived through this link: open the download if this is the
    /// first one. Later requests (resumes, further segments) join the same download, and a
    /// link whose download has completed (or was cancelled) does not start another.
    fn started(self: Arc<Self>, begin: impl FnOnce() -> Box<dyn TransferSession>) -> Arc<Self> {
        {
            let mut state = self.state();
            if state.session.is_none() && !state.completed && !state.cancelled {
                let session = begin();
                let cancel = session.cancel_signal();
                // Also between requests (a browser resumes when it likes), a cancel ends the
                // download at once.
                let weak: Weak<Self> = Arc::downgrade(&self);
                let signal = cancel.clone();
                let watcher = tokio::spawn(async move {
                    signal.cancelled().await;
                    if let Some(link) = weak.upgrade() {
                        link.cancel_by_desktop();
                    }
                });
                state.session = Some(session);
                state.cancel = Some(cancel);
                state.watcher = Some(watcher.abort_handle());
            }
        }
        self
    }

    /// The cancel signal of the download this link stands for, if one is open.
    fn cancel_signal(&self) -> Option<CancellationToken> {
        self.state().cancel.clone()
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.state().cancelled
    }

    /// The user cancelled the download on the desktop. A response still streaming stops by
    /// itself (it watches the same signal); here the session is dropped, which the
    /// application records as cancelled, and the link is closed for good.
    fn cancel_by_desktop(&self) {
        let session = {
            let mut state = self.state();
            if state.completed {
                return;
            }
            state.cancelled = true;
            state.watcher = None;
            state.sent = Vec::new();
            state.session.take()
        };
        {
            let mut items = self
                .cancelled_items
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if items.len() >= MAX_LINKS {
                items.clear();
            }
            items.insert(self.item_id);
        }
        drop(session);
    }

    /// Bytes `start..end` of the file (of `len` bytes) were sent through this link. The
    /// download completes, once, when every byte has been: in one response, or across a
    /// resume or the segments of a segmented downloader. A probe for the last byte alone is
    /// not a download.
    fn delivered(&self, start: u64, end: u64, len: u64) {
        let session = {
            let mut state = self.state();
            if state.completed || state.cancelled || !state.cover(start, end, len) {
                return;
            }
            state.completed = true;
            state.sent = Vec::new();
            if let Some(watcher) = state.watcher.take() {
                watcher.abort();
            }
            state.session.take()
        };
        if let Some(session) = session {
            session.complete(len, None);
        }
    }
}

/// Follows one response of a download that came through a link: bytes `start..end` of the
/// file, of which `sent` have gone out so far.
struct LinkDelivery {
    link: Arc<DownloadLink>,
    start: u64,
    end: u64,
    sent: u64,
    total_bytes: u64,
    finished: bool,
}

impl DeliveryWatcher for LinkDelivery {
    fn sent(&mut self, bytes: usize) {
        self.sent += bytes as u64;
        // A large file outlives any fixed lifetime: the link lives while it is being read.
        self.link.touch();
    }

    fn finished(mut self: Box<Self>) {
        self.finished = true;
        self.link.delivered(self.start, self.end, self.total_bytes);
    }
}

impl Drop for LinkDelivery {
    fn drop(&mut self) {
        // Cut short. What did go out still counts: the resume fetches only the rest.
        if !self.finished {
            let end = self.start.saturating_add(self.sent).min(self.end);
            self.link.delivered(self.start, end, self.total_bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(start: u64, end: u64) -> RangeRequest {
        RangeRequest::Part { start, end }
    }

    #[test]
    fn byte_ranges() {
        assert_eq!(parse_range("bytes=0-499", 1000), part(0, 500));
        assert_eq!(parse_range("bytes=500-", 1000), part(500, 1000));
        assert_eq!(parse_range("bytes=-200", 1000), part(800, 1000));
        assert_eq!(parse_range("bytes=-5000", 1000), part(0, 1000));
        assert_eq!(parse_range("bytes=999-999", 1000), part(999, 1000));
        assert_eq!(parse_range("bytes=900-5000", 1000), part(900, 1000));
        assert_eq!(parse_range(" bytes= 10 - 19 ", 1000), part(10, 20));

        assert_eq!(
            parse_range("bytes=1000-", 1000),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(
            parse_range("bytes=2000-3000", 1000),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(parse_range("bytes=-0", 1000), RangeRequest::Unsatisfiable);
        assert_eq!(parse_range("bytes=0-", 0), RangeRequest::Unsatisfiable);
        assert_eq!(parse_range("bytes=-10", 0), RangeRequest::Unsatisfiable);

        // Not understood, or more than one range: the whole file, as HTTP permits.
        for odd in [
            "items=0-5",
            "bytes=0-5,10-15",
            "bytes=5-2",
            "bytes=a-b",
            "bytes=-",
            "bytes=",
            "bytes=18446744073709551616-",
        ] {
            assert_eq!(parse_range(odd, 1000), RangeRequest::Whole, "{odd}");
        }
        // The largest value there is must not overflow.
        assert_eq!(
            parse_range("bytes=0-18446744073709551615", 1000),
            part(0, 1000)
        );
    }

    #[test]
    fn validators_identify_one_version_of_a_file() {
        let modified = SystemTime::UNIX_EPOCH + Duration::new(784_111_777, 5);
        let v = Validators::of(1000, Some(modified), b"f");
        assert_eq!(
            v.last_modified.as_deref(),
            Some("Sun, 06 Nov 1994 08:49:37 GMT")
        );
        assert!(v.etag.starts_with('"') && v.etag.ends_with('"'));

        assert!(v.matches_if_range(&v.etag));
        assert!(v.matches_if_range("Sun, 06 Nov 1994 08:49:37 GMT"));
        assert!(!v.matches_if_range("Sun, 06 Nov 1994 08:49:38 GMT"));
        assert!(!v.matches_if_range("\"something-else\""));
        assert!(!v.matches_if_range(&format!("W/{}", v.etag)));
        assert!(!v.matches_if_range("garbage"));

        assert!(v.matches_etag_list("*"));
        assert!(v.matches_etag_list(&format!("\"x\", {}", v.etag)));
        assert!(!v.matches_etag_list("\"x\", \"y\""));

        // Same size, written a moment later: a different version. A microsecond, because
        // Windows keeps times in 100 ns steps; a nanosecond would be rounded away.
        let later = Validators::of(1000, Some(modified + Duration::from_micros(1)), b"f");
        assert_ne!(v.etag, later.etag);
        assert_ne!(v.etag, Validators::of(1001, Some(modified), b"f").etag);
        // Same size and time, other content or another file: a different version too.
        assert_ne!(v.etag, Validators::of(1000, Some(modified), b"g").etag);
        assert_eq!(v.etag, Validators::of(1000, Some(modified), b"f").etag);
    }

    async fn etag_of(path: &std::path::Path) -> String {
        let mut file = tokio::fs::File::open(path).await.unwrap();
        let meta = file.metadata().await.unwrap();
        let fingerprint = fingerprint(&mut file, &meta).await.unwrap();
        Validators::of(meta.len(), meta.modified().ok(), &fingerprint).etag
    }

    /// Rewrites `path` with `content` and gives it back the modification time `at`: what a
    /// same-size rewrite within one tick of a coarse file system clock looks like.
    fn rewrite_keeping_time(path: &std::path::Path, content: &[u8], at: SystemTime) {
        std::fs::write(path, content).unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[tokio::test]
    async fn a_rewrite_that_keeps_the_size_and_the_time_is_another_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let size = 3 * FINGERPRINT_SAMPLE_BYTES as usize;
        let mut content = vec![7u8; size];
        rewrite_keeping_time(&path, &content, at);
        let first = etag_of(&path).await;
        assert_eq!(first, etag_of(&path).await, "nothing changed");

        // Changed in place at its start, then at its end.
        content[0] = 8;
        rewrite_keeping_time(&path, &content, at);
        let second = etag_of(&path).await;
        assert_ne!(first, second);
        content[size - 1] = 8;
        rewrite_keeping_time(&path, &content, at);
        let third = etag_of(&path).await;
        assert_ne!(second, third);

        // Replaced by another file that differs only in the middle, with the same size and
        // time (a copy that keeps times, or a save through a temporary file): the fingerprint
        // samples are equal, but it is another file, so another version.
        content[size / 2] = 8;
        let other = dir.path().join("photo.tmp");
        rewrite_keeping_time(&other, &content, at);
        std::fs::remove_file(&path).unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert_ne!(third, etag_of(&path).await);

        // Small files too, where the two ends overlap.
        let small = dir.path().join("note.txt");
        rewrite_keeping_time(&small, b"hello", at);
        let before = etag_of(&small).await;
        rewrite_keeping_time(&small, b"jello", at);
        assert_ne!(before, etag_of(&small).await);
        rewrite_keeping_time(&small, b"", at);
        assert!(etag_of(&small).await.starts_with("\"0-"));
    }

    #[test]
    fn content_disposition_keeps_utf8_names_and_cannot_be_broken_out_of() {
        assert_eq!(
            content_disposition("照片 1.txt"),
            "attachment; filename=\"___1.txt\"; filename*=UTF-8''%E7%85%A7%E7%89%87%201.txt"
        );
        let hostile = content_disposition("a\"; filename=\"evil.exe\r\nX: y");
        assert!(!hostile.contains('\r') && !hostile.contains('\n'));
        assert_eq!(hostile.matches('"').count(), 2);
    }

    #[test]
    fn media_types_follow_the_extension_and_never_render_markup() {
        assert_eq!(content_type_for("IMG_0001.JPG"), "image/jpeg");
        assert_eq!(content_type_for("clip.mp4"), "video/mp4");
        assert_eq!(content_type_for("album.zip"), "application/zip");
        for inert in [
            "page.html",
            "drawing.svg",
            "script.js",
            "noextension",
            "a.b.xyz",
        ] {
            assert_eq!(
                content_type_for(inert),
                "application/octet-stream",
                "{inert}"
            );
        }
    }

    struct Probe(Arc<Mutex<Vec<&'static str>>>);

    impl TransferSession for Probe {
        fn complete(self: Box<Self>, _bytes: u64, _saved_path: Option<std::path::PathBuf>) {
            self.0.lock().unwrap().push("completed");
        }
        fn fail(self: Box<Self>, _error: std::io::Error) {
            self.0.lock().unwrap().push("failed");
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.lock().unwrap().push("dropped");
        }
    }

    #[tokio::test]
    async fn a_link_is_reusable_until_it_expires_and_holds_one_download() {
        let links = DownloadLinks::new(Duration::from_secs(600));
        let (device, item) = (Uuid::new_v4(), Uuid::new_v4());
        let token = links.issue(device, item);
        let log = Arc::new(Mutex::new(Vec::new()));
        let begin = || Box::new(Probe(log.clone())) as Box<dyn TransferSession>;

        // Any number of requests, and they all join one download.
        let link = links.get(&token).unwrap();
        assert_eq!((link.device_id, link.item_id), (device, item));
        let first = links.get(&token).unwrap().started(begin);
        let second = links
            .get(&token)
            .unwrap()
            .started(|| unreachable!("already begun"));
        assert!(Arc::ptr_eq(&first, &second));
        assert!(log.lock().unwrap().is_empty());

        first.delivered(0, 10, 10);
        assert_eq!(*log.lock().unwrap(), ["completed", "dropped"]);
        // Completed once: a re-download through the same link is served but not counted.
        let _ = links
            .get(&token)
            .unwrap()
            .started(|| unreachable!("already completed"));
        first.delivered(0, 10, 10);
        assert_eq!(log.lock().unwrap().len(), 2);

        assert!(links.get("some other token").is_none());
    }

    #[tokio::test]
    async fn a_link_completes_when_what_it_sent_covers_the_whole_file() {
        let link = || {
            let links = DownloadLinks::new(Duration::from_secs(600));
            let token = links.issue(Uuid::new_v4(), Uuid::new_v4());
            let log = Arc::new(Mutex::new(Vec::new()));
            let probe = log.clone();
            let link = links
                .get(&token)
                .unwrap()
                .started(move || Box::new(Probe(probe)));
            (links, link, log)
        };
        let completed = |log: &Arc<Mutex<Vec<&'static str>>>| {
            log.lock()
                .unwrap()
                .iter()
                .filter(|e| **e == "completed")
                .count()
        };

        // A probe for the last byte, or the first, is not a download.
        let (_links, l, log) = link();
        l.delivered(999, 1000, 1000);
        l.delivered(0, 1, 1000);
        assert_eq!(completed(&log), 0);
        // A download cut at 400 and resumed from there is.
        l.delivered(0, 400, 1000);
        assert_eq!(completed(&log), 0);
        l.delivered(400, 1000, 1000);
        assert_eq!(completed(&log), 1);

        // Segments, the last one first, with a gap until the end and overlaps.
        let (_links, l, log) = link();
        l.delivered(750, 1000, 1000);
        l.delivered(0, 300, 1000);
        l.delivered(250, 500, 1000);
        assert_eq!(completed(&log), 0);
        l.delivered(500, 750, 1000);
        assert_eq!(completed(&log), 1);
        l.delivered(0, 1000, 1000);
        assert_eq!(completed(&log), 1, "once");

        // An empty file is complete with its (empty) response.
        let (_links, l, log) = link();
        l.delivered(0, 0, 0);
        assert_eq!(completed(&log), 1);
    }

    #[tokio::test]
    async fn an_expired_link_is_refused_and_its_unfinished_download_is_closed() {
        let links = DownloadLinks::new(Duration::ZERO);
        let token = links.issue(Uuid::new_v4(), Uuid::new_v4());
        assert!(links.get(&token).is_none(), "expired links are not served");

        let links = DownloadLinks::new(Duration::from_secs(600));
        let token = links.issue(Uuid::new_v4(), Uuid::new_v4());
        let log = Arc::new(Mutex::new(Vec::new()));
        let link = links
            .get(&token)
            .unwrap()
            .started(|| Box::new(Probe(log.clone())));
        // The phone got half the file and never came back.
        link.state().expires = Instant::now();
        drop(link);
        links.drop_expired();
        assert_eq!(*log.lock().unwrap(), ["dropped"]);
        assert!(links.get(&token).is_none());
    }

    #[test]
    fn the_link_table_is_bounded() {
        let links = DownloadLinks::new(Duration::from_secs(600));
        let first = links.issue(Uuid::new_v4(), Uuid::new_v4());
        // Unambiguously the one that expires soonest, whatever the clock's resolution.
        links.get(&first).unwrap().state().expires = Instant::now() + Duration::from_secs(1);
        for _ in 0..MAX_LINKS {
            links.issue(Uuid::new_v4(), Uuid::new_v4());
        }
        assert_eq!(links.lock().len(), MAX_LINKS);
        assert!(links.get(&first).is_none(), "the oldest made room");
    }
}
