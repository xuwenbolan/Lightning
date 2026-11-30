//! Large encrypted archives in parts: uploaded several at a time, received as one stream.
//!
//! WebDAV has no standard multi-part upload, so a large archive becomes a folder
//! `<share id>.lenc/` of objects `00000`, `00001`, … whose concatenation is the encrypted
//! stream (`docs/storage-backends.md` §1.3). Every part holds whole encryption chunks
//! (the first also the stream header), so each one is encrypted on its own straight from
//! the file, in parallel with the others, and again identically when its upload is retried
//! (see [`lightning_crypto::ChunkEncryptor`]). Nothing is buffered beyond a few chunks per
//! part in flight, and no encrypted copy is written to disk.
//!
//! The receiver needs no knowledge of the cut: the parts are read one after the other into
//! the same partial file, and decryption authenticates the order (every chunk's index is in
//! its nonce and authenticated data) and the end (the last chunk is marked). While one part
//! streams into that file, the next few are already downloading, each into a file of its own
//! next to it ([`PartsSource::with_read_ahead`]), so a large archive comes down over several
//! connections at once; they are appended in order as their turn comes.

use crate::fetch::{too_much_data, CiphertextSource, Opened, PieceStream, TempPath};
use crate::{confirm_stored, ProgressFn, StorageBackend, StorageError};
use async_trait::async_trait;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::FuturesOrdered;
use futures::{Stream, StreamExt};
use lightning_crypto::ChunkEncryptor;
use std::collections::VecDeque;
use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;
use tracing::{debug, warn};

/// How archives are cut into parts and uploaded. The defaults suit real servers; tests
/// make everything small.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadTuning {
    /// An encrypted archive up to this size is stored as one object, as it always was.
    pub single_object_max: u64,
    /// The smallest part.
    pub min_part: u64,
    /// The most parts one archive is cut into. Every part's signed address goes into the
    /// link, which has to stay short enough to paste.
    pub max_parts: u64,
    /// Parts uploaded at the same time.
    pub concurrency: usize,
    /// Attempts per part, the first included.
    pub attempts: u32,
    /// The wait before the first retry of a part; it doubles with every further failure.
    pub first_retry: Duration,
    pub max_retry: Duration,
}

impl Default for UploadTuning {
    fn default() -> Self {
        Self {
            single_object_max: 64 * 1024 * 1024,
            min_part: 64 * 1024 * 1024,
            max_parts: 16,
            concurrency: 4,
            attempts: 4,
            first_retry: Duration::from_secs(1),
            max_retry: Duration::from_secs(30),
        }
    }
}

impl UploadTuning {
    fn retry_delay(&self, failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(16);
        self.first_retry
            .saturating_mul(1u32 << doublings)
            .min(self.max_retry)
    }
}

/// The name of part `index` inside the archive's folder.
pub fn part_name(index: usize) -> String {
    format!("{index:05}")
}

/// Which part names a folder listing holds, in order, if they are exactly `00000` up to
/// some last index. Anything else in the folder means it is not an archive in parts.
pub(crate) fn part_order(names: &[String]) -> Option<Vec<usize>> {
    let mut indexed: Vec<(usize, usize)> = names
        .iter()
        .enumerate()
        .map(|(at, name)| {
            let index = (name.len() == 5 && name.bytes().all(|b| b.is_ascii_digit()))
                .then(|| name.parse::<usize>().ok())
                .flatten()?;
            Some((index, at))
        })
        .collect::<Option<_>>()?;
    indexed.sort_unstable();
    let contiguous = indexed
        .iter()
        .enumerate()
        .all(|(i, (index, _))| i == *index);
    (contiguous && !indexed.is_empty()).then(|| indexed.into_iter().map(|(_, at)| at).collect())
}

/// One part of an archive: a run of whole encryption chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PartPlan {
    pub(crate) index: usize,
    pub(crate) first_chunk: u64,
    pub(crate) chunks: u64,
    /// Bytes of the part on the server: its frames, and the header for the first part.
    pub(crate) len: u64,
}

/// Cut an archive into parts of at least `min_part` bytes and at most `max_parts` of them.
pub(crate) fn plan_parts(enc: &ChunkEncryptor, tuning: &UploadTuning) -> Vec<PartPlan> {
    let chunks = enc.chunk_count();
    let frame = enc.frame_len(0).max(1);
    let by_size = tuning.min_part.div_ceil(frame).max(1);
    let by_count = chunks.div_ceil(tuning.max_parts.max(1));
    let per_part = by_size.max(by_count);
    let mut plans = Vec::new();
    let mut first_chunk = 0;
    while first_chunk < chunks {
        let count = per_part.min(chunks - first_chunk);
        let mut len: u64 = (first_chunk..first_chunk + count)
            .map(|i| enc.frame_len(i))
            .sum();
        if first_chunk == 0 {
            len += enc.header().len() as u64;
        }
        plans.push(PartPlan {
            index: plans.len(),
            first_chunk,
            chunks: count,
            len,
        });
        first_chunk += count;
    }
    plans
}

/// The progress of all parts together. A retried part starts its count again; what is
/// reported never goes back, it just waits until the retry has caught up.
struct PartsProgress {
    per_part: Vec<AtomicU64>,
    reported: AtomicU64,
    total: u64,
    progress: Option<ProgressFn>,
}

impl PartsProgress {
    fn set(&self, index: usize, sent: u64) {
        self.per_part[index].store(sent, Ordering::Relaxed);
        let sum: u64 = self
            .per_part
            .iter()
            .map(|p| p.load(Ordering::Relaxed))
            .sum();
        let shown = self.reported.fetch_max(sum, Ordering::Relaxed).max(sum);
        if let Some(progress) = &self.progress {
            progress(shown.min(self.total), self.total);
        }
    }
}

/// Where reading the local file failed, if it did: that is not something to retry, and it
/// is the real cause of whatever the request then reported.
type LocalFailure = Arc<Mutex<Option<io::Error>>>;

fn remember(slot: &LocalFailure, err: io::Error) -> io::Error {
    let copy = io::Error::new(err.kind(), err.to_string());
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(err);
    copy
}

/// The encrypted bytes of one part, read and encrypted chunk by chunk as the connection
/// takes them.
fn part_body(
    path: PathBuf,
    enc: Arc<ChunkEncryptor>,
    plan: PartPlan,
    local: LocalFailure,
) -> crate::ByteStream {
    struct State {
        file: Option<tokio::fs::File>,
        next: u64,
        header_due: bool,
        buf: Vec<u8>,
    }
    let state = State {
        file: None,
        next: plan.first_chunk,
        header_due: plan.index == 0,
        buf: Vec::new(),
    };
    let end = plan.first_chunk + plan.chunks;
    Box::pin(futures::stream::try_unfold(state, move |mut state| {
        let (path, enc, local) = (path.clone(), enc.clone(), local.clone());
        async move {
            if state.header_due {
                state.header_due = false;
                return Ok(Some((Bytes::copy_from_slice(enc.header()), state)));
            }
            if state.next >= end {
                return Ok(None);
            }
            let (start, len) = enc.chunk_plain_range(state.next);
            if state.file.is_none() {
                let mut file = tokio::fs::File::open(&path)
                    .await
                    .map_err(|err| remember(&local, err))?;
                file.seek(SeekFrom::Start(start))
                    .await
                    .map_err(|err| remember(&local, err))?;
                state.file = Some(file);
            }
            let file = state.file.as_mut().expect("opened above");
            state.buf.resize(len, 0);
            file.read_exact(&mut state.buf).await.map_err(|err| {
                let err = if err.kind() == io::ErrorKind::UnexpectedEof {
                    io::Error::other("the file changed while it was being uploaded")
                } else {
                    err
                };
                remember(&local, err)
            })?;
            let frame = enc
                .encrypt_chunk(state.next, &state.buf)
                .map_err(|err| remember(&local, io::Error::other(err.to_string())))?;
            state.next += 1;
            Ok(Some((Bytes::from(frame), state)))
        }
    }))
}

/// Whether trying the same part again may work: the network or the server had a problem,
/// as opposed to the credentials, the request or this machine.
fn worth_retrying(err: &StorageError) -> bool {
    match err {
        StorageError::Network(_) | StorageError::Remote(_) => true,
        StorageError::HttpStatus { status, .. } => {
            *status >= 500 && *status != 507 || matches!(*status, 408 | 425 | 429)
        }
        StorageError::Io(err) => err.kind() == io::ErrorKind::TimedOut,
        _ => false,
    }
}

/// Upload one part, retrying with backoff while that may help.
async fn upload_part(
    backend: &dyn StorageBackend,
    folder: &str,
    local_path: &Path,
    enc: &Arc<ChunkEncryptor>,
    plan: PartPlan,
    tuning: &UploadTuning,
    progress: &Arc<PartsProgress>,
) -> Result<(), StorageError> {
    let remote = format!("{folder}/{}", part_name(plan.index));
    let mut failures = 0;
    loop {
        let local: LocalFailure = Arc::default();
        let body = part_body(local_path.to_path_buf(), enc.clone(), plan, local.clone());
        let report: ProgressFn = {
            let progress = progress.clone();
            Arc::new(move |sent, _| progress.set(plan.index, sent))
        };
        let mut result = backend.put(&remote, body, plan.len, Some(report)).await;
        if result.is_ok() {
            result = confirm_stored(backend, &remote, plan.len).await;
        }
        if let Some(err) = local.lock().unwrap_or_else(PoisonError::into_inner).take() {
            return Err(StorageError::Io(err));
        }
        match result {
            Ok(()) => {
                progress.set(plan.index, plan.len);
                return Ok(());
            }
            Err(err) if worth_retrying(&err) && failures + 1 < tuning.attempts => {
                failures += 1;
                progress.set(plan.index, 0);
                let wait = tuning.retry_delay(failures);
                warn!(
                    part = plan.index,
                    kind = err.kind(),
                    wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
                    "a part of the upload failed; trying it again"
                );
                tokio::time::sleep(wait).await;
            }
            Err(err) => return Err(err),
        }
    }
}

/// Encrypt `local_path` (`plain_len` bytes) and upload it as the parts of `plans` into the
/// folder `folder`, `tuning.concurrency` at a time. Returns the bytes stored. The first
/// part that fails for good stops the others; dropping the future stops all of them. The
/// caller removes the folder in both cases.
pub(crate) async fn upload_parts(
    backend: &dyn StorageBackend,
    folder: &str,
    local_path: &Path,
    enc: Arc<ChunkEncryptor>,
    plans: &[PartPlan],
    tuning: &UploadTuning,
    progress: Option<ProgressFn>,
) -> Result<u64, StorageError> {
    let total: u64 = plans.iter().map(|p| p.len).sum();
    let progress = Arc::new(PartsProgress {
        per_part: plans.iter().map(|_| AtomicU64::new(0)).collect(),
        reported: AtomicU64::new(0),
        total,
        progress,
    });
    backend.ensure_dir(folder).await?;
    debug!(
        bytes = total,
        parts = plans.len(),
        "uploading an encrypted archive in parts"
    );
    let mut uploads = futures::stream::iter(plans.iter().copied())
        .map(|plan| upload_part(backend, folder, local_path, &enc, plan, tuning, &progress))
        .buffer_unordered(tuning.concurrency.max(1));
    while let Some(done) = uploads.next().await {
        done?;
    }
    Ok(total)
}

/// An archive's ciphertext read from its parts, one after the other. Each part's length is
/// only needed to continue a partial download, and only asked for then (unless known).
pub(crate) struct PartsSource<'a> {
    parts: Vec<(Box<dyn CiphertextSource + 'a>, Option<u64>)>,
    lengths: Mutex<Vec<Option<u64>>>,
    read_ahead: Option<ReadAhead>,
}

/// Parts after the one streaming that are downloaded at the same time.
pub(crate) const PARTS_AHEAD: usize = 3;

/// Where and how far later parts are downloaded ahead.
struct ReadAhead {
    dir: PathBuf,
    parts: usize,
    /// The most bytes all parts downloaded ahead may add up to (the archive's ceiling): a
    /// server that sends endless parts fills no disk.
    ceiling: u64,
    fetched: Arc<AtomicU64>,
    /// Bytes in the files of parts downloaded ahead that the stream has not handed out yet
    /// (progress: `CiphertextSource::buffered_ahead`). Starts at 0 with every stream.
    pending: Arc<AtomicU64>,
}

impl<'a> PartsSource<'a> {
    pub(crate) fn new(parts: Vec<(Box<dyn CiphertextSource + 'a>, Option<u64>)>) -> Self {
        let lengths = parts.iter().map(|(_, len)| *len).collect();
        Self {
            parts,
            lengths: Mutex::new(lengths),
            read_ahead: None,
        }
    }

    /// While a part streams, download up to `parts` later ones at once, each into a file
    /// in `dir` (removed once appended, or when the receive is dropped), together at most
    /// `ceiling` bytes.
    pub(crate) fn with_read_ahead(mut self, dir: &Path, parts: usize, ceiling: u64) -> Self {
        self.read_ahead = (parts > 0).then(|| ReadAhead {
            dir: dir.to_path_buf(),
            parts,
            ceiling,
            fetched: Arc::default(),
            pending: Arc::default(),
        });
        self
    }

    /// Part `index` from its start, downloaded completely into a file of its own, as a
    /// stream over that file.
    fn fetch_ahead(&self, index: usize) -> BoxFuture<'_, io::Result<PieceStream<'_>>> {
        Box::pin(async move {
            let ahead = self.read_ahead.as_ref().expect("read ahead is on");
            let mut body = match self.parts[index].0.open(0).await {
                Ok(Opened::Body {
                    offset: 0, stream, ..
                }) => stream,
                Ok(_) => return Err(part_did_not_start_at_zero()),
                Err(err) => return Err(io::Error::other(err)),
            };
            let temp = TempPath::new(
                ahead
                    .dir
                    .join(format!("{}.ahead", uuid::Uuid::new_v4().simple())),
            );
            let mut file = tokio::fs::File::create(temp.path()).await?;
            while let Some(chunk) = body.next().await {
                let bytes = chunk?;
                let len = bytes.len() as u64;
                if ahead.fetched.fetch_add(len, Ordering::Relaxed) + len > ahead.ceiling {
                    return Err(io::Error::other(too_much_data()));
                }
                file.write_all(&bytes).await?;
                ahead.pending.fetch_add(len, Ordering::Relaxed);
            }
            file.flush().await?;
            drop(file);
            let reader = tokio::fs::File::open(temp.path()).await?;
            let stream: PieceStream<'_> = Box::pin(AheadFile {
                reader: ReaderStream::new(reader),
                pending: ahead.pending.clone(),
                _temp: temp,
            });
            Ok(stream)
        })
    }

    async fn part_len(&self, index: usize) -> Result<Option<u64>, StorageError> {
        let known = self.lengths.lock().unwrap_or_else(PoisonError::into_inner)[index];
        if known.is_some() {
            return Ok(known);
        }
        let len = self.parts[index].0.len().await?;
        self.lengths.lock().unwrap_or_else(PoisonError::into_inner)[index] = len;
        Ok(len)
    }

    fn known_total(&self) -> Option<u64> {
        self.lengths
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .copied()
            .sum()
    }

    /// `first` (the start of part `index`'s bytes, already open), then every later part.
    fn chain<'s>(&'s self, first: PieceStream<'s>, index: usize) -> PieceStream<'s> {
        if let Some(ahead) = &self.read_ahead {
            // A new stream: whatever an earlier one had downloaded ahead went with it.
            ahead.pending.store(0, Ordering::Relaxed);
            return Box::pin(Ahead {
                current: Some(first),
                downloading: FuturesOrdered::new(),
                done: VecDeque::new(),
                next: index + 1,
                end: self.parts.len(),
                window: ahead.parts,
                fetch: Box::new(move |next| self.fetch_ahead(next)),
                failed: false,
            });
        }
        let rest = futures::stream::iter(index + 1..self.parts.len())
            .then(move |next| async move {
                match self.parts[next].0.open(0).await {
                    Ok(Opened::Body {
                        offset: 0, stream, ..
                    }) => stream,
                    Ok(_) => Box::pin(futures::stream::once(async {
                        Err(part_did_not_start_at_zero())
                    })),
                    // Kept whole, so the receive reports what really went wrong.
                    Err(err) => {
                        Box::pin(futures::stream::once(
                            async move { Err(io::Error::other(err)) },
                        ))
                    }
                }
            })
            .flatten();
        Box::pin(first.chain(rest))
    }
}

#[async_trait]
impl CiphertextSource for PartsSource<'_> {
    async fn open(&self, from: u64) -> Result<Opened<'_>, StorageError> {
        if from > 0 {
            let mut base = 0u64;
            for index in 0..self.parts.len() {
                let Some(len) = self.part_len(index).await? else {
                    break;
                };
                if from < base + len {
                    if let Opened::Body { offset, stream, .. } =
                        self.parts[index].0.open(from - base).await?
                    {
                        if offset == from - base {
                            return Ok(Opened::Body {
                                offset: from,
                                total: self.known_total(),
                                stream: self.chain(stream, index),
                            });
                        }
                    }
                    // Not continued where asked: start over.
                    break;
                }
                base += len;
                if index + 1 == self.parts.len() && from == base {
                    return Ok(Opened::Complete);
                }
            }
        }
        let Some((first, _)) = self.parts.first() else {
            return Err(StorageError::NotFound("the encrypted archive".into()));
        };
        let stream = match first.open(0).await? {
            Opened::Body { stream, .. } => stream,
            Opened::Complete => Box::pin(futures::stream::empty()),
        };
        Ok(Opened::Body {
            offset: 0,
            total: self.known_total(),
            stream: self.chain(stream, 0),
        })
    }

    async fn len(&self) -> Result<Option<u64>, StorageError> {
        let mut total = 0;
        for index in 0..self.parts.len() {
            match self.part_len(index).await? {
                Some(len) => total += len,
                None => return Ok(None),
            }
        }
        Ok(Some(total))
    }

    fn buffered_ahead(&self) -> u64 {
        self.read_ahead
            .as_ref()
            .map_or(0, |ahead| ahead.pending.load(Ordering::Relaxed))
    }
}

fn part_did_not_start_at_zero() -> io::Error {
    io::Error::other("a part of the archive did not start at its beginning")
}

/// A part downloaded ahead, read back from its file. The reader is declared first, so it
/// is closed before the file is removed (Windows does not remove an open file).
struct AheadFile {
    reader: ReaderStream<tokio::fs::File>,
    pending: Arc<AtomicU64>,
    _temp: TempPath,
}

impl Stream for AheadFile {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let polled = self.reader.poll_next_unpin(cx);
        if let Poll::Ready(Some(Ok(bytes))) = &polled {
            // Handed out: from now on it is counted where it is written.
            let len = bytes.len() as u64;
            let _ = self
                .pending
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    Some(n.saturating_sub(len))
                });
        }
        polled
    }
}

/// The parts in order: `current` streams while up to `window` later ones download.
/// Dropping it stops every download and removes their files.
struct Ahead<'a> {
    current: Option<PieceStream<'a>>,
    downloading: FuturesOrdered<BoxFuture<'a, io::Result<PieceStream<'a>>>>,
    /// Downloaded, in order, not yet streamed.
    done: VecDeque<io::Result<PieceStream<'a>>>,
    next: usize,
    end: usize,
    window: usize,
    fetch: Box<dyn Fn(usize) -> BoxFuture<'a, io::Result<PieceStream<'a>>> + Send + 'a>,
    failed: bool,
}

impl Stream for Ahead<'_> {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if this.failed {
            return Poll::Ready(None);
        }
        loop {
            while this.downloading.len() + this.done.len() < this.window && this.next < this.end {
                let download = (this.fetch)(this.next);
                this.downloading.push_back(download);
                this.next += 1;
            }
            // Every download moves on whenever the receive is polled, not only its own turn.
            while let Poll::Ready(Some(finished)) = this.downloading.poll_next_unpin(cx) {
                this.done.push_back(finished);
            }
            if let Some(current) = this.current.as_mut() {
                match current.poll_next_unpin(cx) {
                    Poll::Ready(Some(item)) => return Poll::Ready(Some(item)),
                    Poll::Ready(None) => this.current = None,
                    Poll::Pending => return Poll::Pending,
                }
            }
            match this.done.pop_front() {
                Some(Ok(part)) => this.current = Some(part),
                Some(Err(err)) => {
                    this.failed = true;
                    return Poll::Ready(Some(Err(err)));
                }
                None if this.downloading.is_empty() && this.next >= this.end => {
                    return Poll::Ready(None)
                }
                None => return Poll::Pending,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_hold_whole_chunks_and_respect_the_limits() {
        let key = [7u8; 32];
        let tuning = UploadTuning {
            min_part: 10_000,
            max_parts: 4,
            ..UploadTuning::default()
        };
        let enc = ChunkEncryptor::new(&key, 1024, 100_000).unwrap();
        let plans = plan_parts(&enc, &tuning);
        assert!(plans.len() <= 4, "{plans:?}");
        assert_eq!(
            plans.iter().map(|p| p.chunks).sum::<u64>(),
            enc.chunk_count()
        );
        assert_eq!(
            plans.iter().map(|p| p.len).sum::<u64>(),
            lightning_crypto::encrypted_len(100_000, 1024)
        );
        for pair in plans.windows(2) {
            assert_eq!(pair[0].first_chunk + pair[0].chunks, pair[1].first_chunk);
        }
        // Small inputs: parts of at least the minimum size.
        let enc = ChunkEncryptor::new(&key, 1024, 30_000).unwrap();
        let plans = plan_parts(&enc, &tuning);
        assert_eq!(plans.len(), 3, "{plans:?}");
        assert!(plans[..2].iter().all(|p| p.len >= 10_000));
        // One chunk is one part.
        let enc = ChunkEncryptor::new(&key, 1024, 0).unwrap();
        assert_eq!(plan_parts(&enc, &tuning).len(), 1);
    }

    #[test]
    fn only_a_complete_run_of_part_names_is_an_archive() {
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            part_order(&names(&["00002", "00000", "00001"])),
            Some(vec![1, 2, 0])
        );
        assert_eq!(part_order(&names(&["00000", "00002"])), None);
        assert_eq!(part_order(&names(&["00000", "notes.txt"])), None);
        assert_eq!(part_order(&names(&["0", "1"])), None);
        assert_eq!(part_order(&names(&[])), None);
    }

    #[test]
    fn retries_back_off_up_to_a_ceiling() {
        let tuning = UploadTuning::default();
        assert_eq!(tuning.retry_delay(1), Duration::from_secs(1));
        assert_eq!(tuning.retry_delay(3), Duration::from_secs(4));
        assert_eq!(tuning.retry_delay(40), Duration::from_secs(30));
    }
}
