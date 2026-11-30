//! Fetching a large file over several streams at once, and from more than one sender.
//!
//! One iroh-blobs GET is one QUIC stream, and a share used to be fetched with one GET: its
//! files one after the other, each limited by what one stream can carry (its flow-control
//! window over the round trip) and by one sender's upload. For a file of at least
//! [`ParallelFetch::min_blob_bytes`], the part that is still missing is cut into pieces, each
//! fetched by its own GET (its own stream) for that one file's chunk range, a few at a time
//! on every connection that has the content. The smaller files go together in one more GET.
//!
//! Every GET is for the share's root, on a data connection opened after the sender granted
//! a lease for it: the sender's gate checks each one exactly as it checks the single GET of
//! a small share. Nothing here reaches data any other way.
//!
//! The store verifies every chunk against the file's BLAKE3 tree as it arrives, whichever
//! stream brings it, and keeps what arrived when a try breaks off. A piece asks only for what
//! the store does not have yet, so a resumed download fetches only the holes the broken one
//! left. Concurrent writes of disjoint ranges of one blob are serialised by the store (every
//! batch is applied under the entry's state lock); `transfer_tests.rs` checks the result.
//!
//! What it does not do: streams of one connection share its congestion controller, so on a
//! lossy path several streams to one sender are not several times faster. They lift the
//! per-stream window limit; a second sender adds a second path and a second upload.

use crate::error::{NetError, NetStage};
use crate::serve::BLOBS_CLOSE_ABANDONED;
use futures::stream::FuturesUnordered;
use futures::{Future, StreamExt};
use iroh::endpoint::Connection;
use iroh_blobs::{
    api::remote::{GetProgressItem, Remote},
    api::Store,
    protocol::{ChunkRanges, ChunkRangesExt, GetRequest},
    Hash,
};
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tracing::debug;

/// How a large file is fetched. Part of [`DownloadOptions`](crate::DownloadOptions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParallelFetch {
    /// GETs running at once on each data connection. 1 fetches every file on one stream,
    /// as before this existed.
    pub streams: usize,
    /// A file this large or larger is cut into pieces; smaller ones share one stream.
    pub min_blob_bytes: u64,
    /// A piece is never smaller than this, so that its request (a round trip before its
    /// first byte) stays small next to its transfer.
    pub min_piece_bytes: u64,
}

/// [`ParallelFetch::min_piece_bytes`] by default: at 64 MB/s and 250 ms, one round trip is
/// an eighth of such a piece.
pub const MIN_PIECE_BYTES: u64 = 8 * 1024 * 1024;

/// Chunks of one bao block, the unit the provider sends and the store verifies: pieces are
/// cut on block boundaries, so that no block is fetched by two of them.
const BLOCK_CHUNKS: u64 = 16;
const CHUNK_BYTES: u64 = 1024;

impl ParallelFetch {
    /// Everything on one stream.
    pub const OFF: Self = Self {
        streams: 1,
        min_blob_bytes: u64::MAX,
        min_piece_bytes: MIN_PIECE_BYTES,
    };
}

impl Default for ParallelFetch {
    /// Four streams, for files of 32 MiB and more.
    fn default() -> Self {
        Self {
            streams: 4,
            min_blob_bytes: 32 * 1024 * 1024,
            min_piece_bytes: MIN_PIECE_BYTES,
        }
    }
}

impl ParallelFetch {
    pub(crate) fn applies_to(&self, size: u64) -> bool {
        self.streams > 1 && size >= self.min_blob_bytes.max(1)
    }
}

/// One file of the share as the fetch sees it: where it sits in the share's GET requests and
/// what is still missing of it.
#[derive(Debug, Clone)]
pub(crate) struct FileState {
    /// Index in the GET request: 0 is the list of contents, 1 the names, files from 2.
    pub offset: u64,
    pub hash: Hash,
    pub size: u64,
    pub missing: ChunkRanges,
}

/// A GET to run: for the share's root, asking only for chunks of some of its files.
#[derive(Debug, Clone)]
pub(crate) struct Job {
    /// `(offset, hash, chunks)` per file it asks for, by increasing offset.
    parts: Vec<(u64, Hash, ChunkRanges)>,
}

impl Job {
    fn request(&self, root: Hash, missing: &[ChunkRanges]) -> Option<GetRequest> {
        let mut builder = GetRequest::builder();
        let mut any = false;
        for ((offset, _, _), ranges) in self.parts.iter().zip(missing) {
            if !ranges.is_empty() {
                builder = builder.offset(*offset, ranges.clone());
                any = true;
            }
        }
        any.then(|| builder.build(root))
    }

    /// What the store still lacks of what this job asks for.
    async fn still_missing(&self, store: &Store) -> Result<Vec<ChunkRanges>, NetError> {
        let mut missing = Vec::with_capacity(self.parts.len());
        for (_, hash, ranges) in &self.parts {
            let have = store
                .blobs()
                .observe(*hash)
                .await
                .map_err(|err| NetError::Store(std::io::Error::other(err.to_string())))?;
            missing.push(ranges.difference(&have.ranges));
        }
        Ok(missing)
    }
}

/// The chunks of a blob of `size` bytes.
pub(crate) fn all_chunks(size: u64) -> ChunkRanges {
    ChunkRanges::chunks(0..size.div_ceil(CHUNK_BYTES).max(1))
}

/// The jobs for `files`: every large file's missing part cut into pieces of about
/// `missing / (2 * workers)` (at least [`ParallelFetch::min_piece_bytes`], on block
/// boundaries), so that a
/// worker that finishes early finds more to do; the small files together in one job, first.
/// `None` when no file is large: the share is fetched as one GET, as it always was.
pub(crate) fn plan(
    files: &[FileState],
    settings: &ParallelFetch,
    workers: usize,
) -> Option<Vec<Job>> {
    if !files
        .iter()
        .any(|f| settings.applies_to(f.size) && !f.missing.is_empty())
    {
        return None;
    }
    let mut small = Job { parts: Vec::new() };
    let mut pieces = Vec::new();
    for file in files.iter().filter(|f| !f.missing.is_empty()) {
        if !settings.applies_to(file.size) {
            small
                .parts
                .push((file.offset, file.hash, file.missing.clone()));
            continue;
        }
        let spans = spans(&file.missing, file.size);
        let missing_chunks: u64 = spans.iter().map(|(a, b)| b - a).sum();
        let wanted = (workers.max(1) as u64).saturating_mul(2);
        let piece = round_up(
            missing_chunks
                .div_ceil(wanted)
                .max(settings.min_piece_bytes / CHUNK_BYTES)
                .max(1),
            BLOCK_CHUNKS,
        );
        for (start, end) in spans {
            let mut at = start;
            while at < end {
                let cut = round_up(at + piece, BLOCK_CHUNKS).min(end);
                pieces.push(Job {
                    parts: vec![(file.offset, file.hash, ChunkRanges::chunks(at..cut))],
                });
                at = cut;
            }
        }
    }
    let mut jobs = Vec::with_capacity(pieces.len() + 1);
    if !small.parts.is_empty() {
        jobs.push(small);
    }
    jobs.extend(pieces);
    Some(jobs)
}

fn round_up(value: u64, to: u64) -> u64 {
    value.div_ceil(to).saturating_mul(to)
}

/// The missing chunks of a blob as `[start, end)` pairs, an open end closed at the blob's
/// last chunk.
fn spans(ranges: &ChunkRanges, size: u64) -> Vec<(u64, u64)> {
    let last = size.div_ceil(CHUNK_BYTES).max(1);
    let bounds: Vec<u64> = ranges.boundaries().iter().map(|c| c.0).collect();
    bounds
        .chunks(2)
        .filter_map(|pair| {
            let start = pair[0].min(last);
            let end = pair.get(1).copied().unwrap_or(last).min(last);
            (start < end).then_some((start, end))
        })
        .collect()
}

/// What the parallel fetch shares between its workers.
pub(crate) struct Shared<'a> {
    pub root: Hash,
    pub remote: Remote,
    pub store: Store,
    pub stall: Duration,
    /// Payload bytes that arrived, over all streams and connections.
    pub arrived: AtomicU64,
    pub on_progress: &'a (dyn Fn(u64) + Sync),
    queue: Mutex<VecDeque<Job>>,
    /// Set once the primary failed: the other workers stop at their next piece.
    failed: AtomicBool,
}

impl<'a> Shared<'a> {
    pub fn new(
        root: Hash,
        store: &Store,
        stall: Duration,
        jobs: Vec<Job>,
        on_progress: &'a (dyn Fn(u64) + Sync),
    ) -> Self {
        Self {
            root,
            remote: store.remote().clone(),
            store: store.clone(),
            stall,
            arrived: AtomicU64::new(0),
            on_progress,
            queue: Mutex::new(jobs.into()),
            failed: AtomicBool::new(false),
        }
    }

    fn take(&self) -> Option<Job> {
        if self.failed.load(Ordering::Relaxed) {
            return None;
        }
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    fn put_back(&self, job: Job) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_front(job);
    }

    pub fn is_drained(&self) -> bool {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }
}

/// How a worker ended.
pub(crate) enum WorkerEnd {
    /// No more jobs.
    Idle,
    /// Its connection is a mirror and failed; its job went back to the queue.
    Retired,
}

pub(crate) type Worker<'s> = Pin<Box<dyn Future<Output = Result<WorkerEnd, NetError>> + Send + 's>>;

/// A worker on `conn`: takes jobs until there are none, each a GET of its own.
pub(crate) fn worker<'s>(shared: &'s Shared<'_>, conn: Connection, primary: bool) -> Worker<'s> {
    Box::pin(async move {
        while let Some(job) = shared.take() {
            let missing = match job.still_missing(&shared.store).await {
                Ok(missing) => missing,
                Err(err) => {
                    shared.failed.store(true, Ordering::Relaxed);
                    return Err(err);
                }
            };
            let Some(request) = job.request(shared.root, &missing) else {
                continue;
            };
            if let Err(err) = run_get(shared, &conn, request).await {
                if primary || !is_network(&err) {
                    shared.failed.store(true, Ordering::Relaxed);
                    return Err(err);
                }
                debug!(%err, "a mirror broke off; its piece goes back to the others");
                shared.put_back(job);
                return Ok(WorkerEnd::Retired);
            }
        }
        Ok(WorkerEnd::Idle)
    })
}

/// A failure of the connection or the other side, which another connection may not have.
fn is_network(err: &NetError) -> bool {
    matches!(
        err,
        NetError::Connect(_) | NetError::Timeout(_) | NetError::Transfer(_)
    )
}

/// Run one GET to its end, counting what arrives into `shared.arrived`.
async fn run_get(
    shared: &Shared<'_>,
    conn: &Connection,
    request: GetRequest,
) -> Result<(), NetError> {
    let progress = shared.remote.execute_get(conn.clone(), request);
    let mut items = std::pin::pin!(progress.stream());
    let mut so_far = 0u64;
    loop {
        let Ok(item) = tokio::time::timeout(shared.stall, items.next()).await else {
            conn.close(BLOBS_CLOSE_ABANDONED.into(), b"stalled");
            return Err(NetError::Timeout(NetStage::Transfer));
        };
        match item {
            Some(GetProgressItem::Progress(bytes)) => {
                let delta = bytes.saturating_sub(so_far);
                so_far = so_far.max(bytes);
                let total = shared.arrived.fetch_add(delta, Ordering::Relaxed) + delta;
                (shared.on_progress)(total);
            }
            Some(GetProgressItem::Done(stats)) => {
                let delta = stats.payload_bytes_read.saturating_sub(so_far);
                shared.arrived.fetch_add(delta, Ordering::Relaxed);
                return Ok(());
            }
            Some(GetProgressItem::Error(err)) => return Err(crate::download::fetch_error(err)),
            None => return Err(NetError::Transfer("ended without a result".into())),
        }
    }
}

/// Workers that run until every job is done, the primary fails, or the future is dropped
/// (which cancels them all with it: nothing here is spawned).
pub(crate) type Workers<'s> = FuturesUnordered<Worker<'s>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn file(offset: u64, size: u64, missing: ChunkRanges) -> FileState {
        FileState {
            offset,
            hash: Hash::new([offset as u8]),
            size,
            missing,
        }
    }

    fn chunks_of(jobs: &[Job]) -> Vec<Vec<(u64, u64, u64)>> {
        jobs.iter()
            .map(|job| {
                job.parts
                    .iter()
                    .flat_map(|(offset, _, ranges)| {
                        spans(ranges, u64::MAX)
                            .into_iter()
                            .map(move |(a, b)| (*offset, a, b))
                    })
                    .collect()
            })
            .collect()
    }

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn only_shares_with_a_large_missing_file_are_split() {
        let settings = ParallelFetch::default();
        let small = file(2, MIB, all_chunks(MIB));
        assert!(plan(std::slice::from_ref(&small), &settings, 4).is_none());
        // A large file that is already here does not count.
        let here = file(3, 100 * MIB, ChunkRanges::empty());
        assert!(plan(&[small.clone(), here], &settings, 4).is_none());
        // Nor does anything when parallel fetching is off.
        let big = file(3, 100 * MIB, all_chunks(100 * MIB));
        assert!(plan(&[small, big], &ParallelFetch::OFF, 4).is_none());
    }

    #[test]
    fn a_large_file_is_cut_on_block_boundaries_and_nothing_is_lost() {
        let size = 100 * MIB + 5;
        let files = [
            file(2, 10, all_chunks(10)),
            file(3, size, all_chunks(size)),
            file(4, 20, all_chunks(20)),
        ];
        let jobs = plan(&files, &ParallelFetch::default(), 4).unwrap();
        let shown = chunks_of(&jobs);
        // The small files first, together.
        assert_eq!(shown[0], vec![(2, 0, 1), (4, 0, 1)]);
        // The large one in pieces that cover it exactly once, in order.
        let pieces: Vec<_> = shown[1..].iter().map(|p| p[0]).collect();
        assert_eq!(pieces.len(), 8, "{pieces:?}");
        let last = size.div_ceil(1024);
        assert_eq!(pieces.first().unwrap().1, 0);
        assert_eq!(pieces.last().unwrap().2, last);
        for pair in pieces.windows(2) {
            assert_eq!(pair[0].2, pair[1].1, "{pieces:?}");
            assert_eq!(pair[0].2 % BLOCK_CHUNKS, 0);
        }
        assert!(pieces.iter().all(|(offset, _, _)| *offset == 3));
    }

    #[test]
    fn a_resumed_file_asks_only_for_its_holes() {
        let size = 64 * MIB;
        let last = size / 1024;
        // What two broken streams left: the start of the file and a middle part are here.
        let have: ChunkRanges =
            ChunkRanges::chunks(0..1000).union(&ChunkRanges::chunks(30_000..40_000));
        let missing = all_chunks(size).difference(&have);
        let jobs = plan(&[file(2, size, missing)], &ParallelFetch::default(), 4).unwrap();
        let covered: Vec<(u64, u64)> = chunks_of(&jobs)
            .into_iter()
            .flatten()
            .map(|(_, a, b)| (a, b))
            .collect();
        let total: u64 = covered.iter().map(|(a, b)| b - a).sum();
        assert_eq!(total, last - 1000 - 10_000);
        assert!(
            covered.iter().all(|&(a, b)| b <= 30_000 || a >= 40_000),
            "{covered:?}"
        );
        // Never below the floor: a few pieces, not a hundred tiny ones.
        assert!(jobs.len() <= 8, "{}", jobs.len());
    }

    #[test]
    fn open_ranges_end_at_the_last_chunk() {
        assert_eq!(spans(&ChunkRanges::chunks(5..), 10 * 1024), vec![(5, 10)]);
        assert_eq!(spans(&ChunkRanges::all(), 1), vec![(0, 1)]);
        assert!(spans(&ChunkRanges::chunks(20..), 10 * 1024).is_empty());
        assert_eq!(all_chunks(0), ChunkRanges::chunks(0..1));
    }
}
