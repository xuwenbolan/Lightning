//! The downloads this node is serving, as the application sees them, and the convention by
//! which a receiver tells the sender whether it got what it came for.
//!
//! A sender cannot see that its data arrived: QUIC only tells it the bytes left. What it can
//! see is how the receiver ends the connection, so that is the signal. A receiver that has
//! everything closes with code 0 (which is also what dropping the connection does, and
//! therefore what 0.1.0 receivers send); one that gives up closes with
//! [`BLOBS_CLOSE_ABANDONED`]. A connection that times out or resets says nothing either way,
//! and counts as not delivered.

use iroh::endpoint::{Connection, ConnectionError};
use iroh_blobs::protocol::{ChunkRanges, ChunkRangesExt, ChunkRangesSeq};
use lightning_proto::ChannelKind;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Close code a receiver puts on its blobs connection when it stops before it has what it
/// asked for (cancelled, failed locally). Any non-zero code means the same to the sender.
pub const BLOBS_CLOSE_ABANDONED: u32 = 0x4c41;

/// Close code the sender puts on a blobs connection it cuts because the lease the transfer
/// ran on is gone (share revoked or expired, device removed). The value is iroh-blobs' own
/// "permission" code, which is what a refused request gets as well.
pub const BLOBS_CLOSE_REVOKED: u32 = 1;

/// Close code the sender puts on a blobs connection it cuts because the download stopped
/// moving: the receiver stopped reading, or never said whether it got everything.
pub const BLOBS_CLOSE_STALLED: u32 = 0x4c42;

/// Held by a download while it is not yet sure of its files. Dropped without
/// [`confirm`](Self::confirm) (an error, a cancelled future, a panic) it tells the sender the
/// download was abandoned, so the sender does not count it as delivered and lets this node
/// try again.
#[derive(Debug)]
pub struct DeliveryGuard {
    conn: Option<Connection>,
}

impl DeliveryGuard {
    pub fn new(conn: &Connection) -> Self {
        Self {
            conn: Some(conn.clone()),
        }
    }

    /// Everything arrived and is where it belongs: tell the sender so.
    pub fn confirm(mut self) {
        if let Some(conn) = self.conn.take() {
            conn.close(0u32.into(), b"done");
        }
    }
}

impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            conn.close(BLOBS_CLOSE_ABANDONED.into(), b"abandoned");
        }
    }
}

/// One remote download being served: a peer fetching one root hash over one connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeInfo {
    /// Names this download in every event about it.
    pub id: Uuid,
    pub remote_node_id: String,
    pub root_hash: String,
    /// The lease scopes (share ids) that allowed the fetch when it started.
    pub scopes: Vec<Uuid>,
    /// The path the connection runs on as of this event (LAN, direct, relay), and its
    /// round-trip time: looked at again with every `Progress`, since a connection that
    /// starts on the relay usually goes direct a moment later.
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
}

/// Why a served download ended without being delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeAbort {
    /// This node cut it: the lease it ran on was revoked.
    Revoked,
    /// This node cut it: nothing moved for minutes.
    Stalled,
    /// The receiver closed the connection before it had everything, or said it gave up.
    ClosedByPeer,
    /// The connection timed out, was reset, or this node shut down.
    ConnectionLost,
}

/// What happens to a served download, in order: `Started`, any number of `Progress`, then
/// exactly one of `Delivered` and `Aborted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeEvent {
    Started,
    /// How far into the files the transfer is. At most a few of these per second.
    Progress {
        bytes_sent: u64,
    },
    /// Everything the receiver asked for was sent and the receiver closed the connection
    /// saying it is done.
    Delivered {
        bytes_sent: u64,
    },
    Aborted {
        bytes_sent: u64,
        cause: ServeAbort,
    },
}

/// Told about the downloads this node serves. Called from one task, in order, never
/// concurrently; it may take its time without holding up the transfers.
pub trait ServeObserver: Send + Sync + std::fmt::Debug {
    fn on_serve_event(&self, serve: &ServeInfo, event: ServeEvent);
}

/// How a provider connection ended, as far as delivery is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectionEnd {
    /// The receiver closed it and said it is done.
    Done,
    /// The receiver closed it and said it is not.
    Abandoned,
    /// Nobody said anything: timeout, reset, our own shutdown.
    Lost,
}

impl ConnectionEnd {
    pub(crate) fn of(reason: Option<&ConnectionError>) -> Self {
        match reason {
            Some(ConnectionError::ApplicationClosed(close)) => {
                if close.error_code.into_inner() == 0 {
                    Self::Done
                } else {
                    Self::Abandoned
                }
            }
            _ => Self::Lost,
        }
    }
}

/// The first two blobs of a collection request are the hash sequence and the collection's
/// own metadata; the files, which are what a share's size counts, start after them.
const FIRST_FILE_INDEX: u64 = 2;

/// Whether a GET asks for the content of any file, and not only for the last chunk of each
/// (which proves a file's size: a receiver checks an offer's limits that way before it
/// fetches). Such a size check moves past every file without sending it, so the meter must
/// not see it.
pub(crate) fn asks_for_file_bytes(ranges: &ChunkRangesSeq) -> bool {
    let size_only = |r: &ChunkRanges| r.is_empty() || *r == ChunkRanges::last_chunk();
    let mut last = None;
    for (index, r) in (0u64..).zip(ranges.iter()) {
        if index >= FIRST_FILE_INDEX && !size_only(r) {
            return true;
        }
        last = Some(r);
    }
    // Past the entries it lists, an open-ended sequence repeats its last one for every file.
    ranges.is_infinite() && last.is_some_and(|r| !size_only(r))
}

/// At most this often is progress reported: about five events a second.
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// How far a served download has got, counted in bytes of the share's files.
///
/// The provider reports positions inside the blob it is sending, not amounts, and a receiver
/// may ask for any part of a file, on several streams at once (a parallel download asks for
/// one chunk range of one large file per stream). So the meter follows each request on its
/// own and counts what each one moved since its first position in a file. A file a request
/// moved past to the next one counts in full: a request goes through its files in order, so
/// whatever of that file it did not send, the receiver did not ask for because it has it.
///
/// A receiver first checks the share's size: that request brings the last block of every
/// file (all of a small one) and is not counted while it might still be the end of it
/// ([`asks_for_file_bytes`]). Once a request for file content follows, what it brought is
/// counted too, through [`probed`](Self::probed) and [`accept_probe`](Self::accept_probe).
///
/// What a resumed download had before it started is not counted, so the sender's figure can
/// fall short of the receiver's by what an earlier try brought; it never runs ahead of what
/// was sent, and it never goes back.
#[derive(Debug, Default)]
pub(crate) struct Meter {
    /// By request: the file it is sending and how far it got in it.
    cursors: HashMap<u64, Cursor>,
    /// By index in the request (files from [`FIRST_FILE_INDEX`]): what was sent of each.
    files: HashMap<u64, FileTally>,
    /// Files of the size check, with the bytes it sent of each, until a fetch follows it.
    probe: HashMap<u64, (u64, u64)>,
    last_report: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
struct Cursor {
    index: u64,
    /// Where in the file this request was at its last report; `None` before its first.
    position: Option<u64>,
    /// Where the request's range in this file ends, when known.
    end: Option<u64>,
}

#[derive(Debug, Default, Clone, Copy)]
struct FileTally {
    size: u64,
    moved: u64,
    /// What the size check sent of it.
    probed: u64,
    through: bool,
}

impl FileTally {
    fn counted(&self) -> u64 {
        if self.through {
            self.size
        } else {
            (self.moved + self.probed).min(self.size)
        }
    }
}

/// The unit the provider sends a file in: a report's chunk began at most this far back.
const BLOCK_BYTES: u64 = 16 * 1024;

/// The bytes a GET asks for in one blob: from the start of its first range to the end of its
/// last (`None`: to the end of the blob).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub start: u64,
    pub end: Option<u64>,
}

/// Where a GET's range begins and ends in each blob it asks for, by index in the request.
///
/// Kept as the request's own run-length form and looked up when a blob starts: the other
/// side chooses how far its request reaches before it repeats, and a request of a few bytes
/// can skip millions of blobs. Spelling that out per blob would cost time and memory the
/// other side decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequestStarts(ChunkRangesSeq);

impl RequestStarts {
    pub(crate) fn of(ranges: &ChunkRangesSeq) -> Self {
        Self(ranges.clone())
    }

    pub(crate) fn at(&self, index: u64) -> Option<Span> {
        // A binary search over the request's runs.
        let bounds = self.0[index].boundaries();
        let byte = |chunk: u64| chunk.saturating_mul(1024);
        bounds.first().map(|start| Span {
            start: byte(start.0),
            // An even count of boundaries ends in a closed range.
            end: bounds
                .len()
                .is_multiple_of(2)
                .then(|| byte(bounds[bounds.len() - 1].0)),
        })
    }
}

impl Meter {
    /// The size check began sending a file: what it sends of it is its last block.
    pub(crate) fn probed(&mut self, index: u64, size: u64) {
        if index >= FIRST_FILE_INDEX && size > 0 {
            let last_block = size - (size - 1) / BLOCK_BYTES * BLOCK_BYTES;
            self.probe.insert(index, (size, last_block));
        }
    }

    /// A request for file content arrived: the size check before it was part of the
    /// download after all.
    pub(crate) fn accept_probe(&mut self) {
        for (index, (size, sent)) in self.probe.drain() {
            let file = self.files.entry(index).or_default();
            file.size = size;
            file.probed = sent;
        }
    }

    /// `start` is where the request's range in this file begins, when known: the provider's
    /// progress reports are notifications that may be dropped, the first one included.
    pub(crate) fn blob_started(&mut self, request: u64, index: u64, size: u64, span: Option<Span>) {
        self.accept_probe();
        self.move_on(request);
        if index < FIRST_FILE_INDEX {
            return;
        }
        self.files.entry(index).or_default().size = size;
        self.cursors.insert(
            request,
            Cursor {
                index,
                position: span.map(|s| s.start.min(size)),
                end: span.map(|s| s.end.unwrap_or(size).min(size)),
            },
        );
    }

    pub(crate) fn position(&mut self, request: u64, end_offset: u64) {
        let Some(cursor) = self.cursors.get_mut(&request) else {
            return;
        };
        let file = self.files.entry(cursor.index).or_default();
        let end = end_offset.min(file.size);
        // The first report of a request in a file ends its first chunk, which starts on a
        // block boundary: where the range it asked for begins.
        let from = cursor
            .position
            .unwrap_or_else(|| end.saturating_sub(1) / BLOCK_BYTES * BLOCK_BYTES);
        file.moved += end.saturating_sub(from);
        cursor.position = Some(from.max(end));
    }

    /// A request ended. One that sent everything also sent the rest of its range, whose
    /// last reports may have been dropped.
    pub(crate) fn request_ended(&mut self, request: u64, sent_all: bool) {
        let Some(cursor) = self.cursors.remove(&request) else {
            return;
        };
        if let (true, Some(end), Some(position)) = (sent_all, cursor.end, cursor.position) {
            if let Some(file) = self.files.get_mut(&cursor.index) {
                file.moved += end.saturating_sub(position);
            }
        }
    }

    /// The request goes on to its next file: the one it was in is through.
    fn move_on(&mut self, request: u64) {
        if let Some(cursor) = self.cursors.remove(&request) {
            if let Some(file) = self.files.get_mut(&cursor.index) {
                file.through = true;
            }
        }
    }

    pub(crate) fn bytes_sent(&self) -> u64 {
        self.files.values().map(FileTally::counted).sum()
    }

    /// Whether a progress report is due at `now`; if so, it counts as made.
    pub(crate) fn report_due(&mut self, now: Instant) -> bool {
        let due = self
            .last_report
            .is_none_or(|last| now.saturating_duration_since(last) >= PROGRESS_INTERVAL);
        if due {
            self.last_report = Some(now);
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_meter_counts_files_only_and_what_was_sent() {
        let mut meter = Meter::default();
        // The hash sequence and the collection metadata do not count.
        meter.blob_started(1, 0, 96, None);
        meter.position(1, 96);
        meter.blob_started(1, 1, 40, None);
        meter.position(1, 40);
        assert_eq!(meter.bytes_sent(), 0);

        meter.blob_started(1, 2, 1000, None);
        meter.position(1, 400);
        assert_eq!(meter.bytes_sent(), 400);
        // The next file starting means the previous one is through.
        meter.blob_started(1, 3, 500, None);
        assert_eq!(meter.bytes_sent(), 1000);
        meter.position(1, 500);
        meter.request_ended(1, true);
        assert_eq!(meter.bytes_sent(), 1500);

        // A resumed request starts in the middle of a file: what it sends is what counts.
        let mut resumed = Meter::default();
        resumed.blob_started(1, 2, 100_000, None);
        resumed.position(1, 2 * BLOCK_BYTES + 1000);
        assert_eq!(resumed.bytes_sent(), 1000);
        resumed.position(1, 90_000);
        assert_eq!(resumed.bytes_sent(), 90_000 - 2 * BLOCK_BYTES);
        // Cut short there, the file is not counted as through.
        resumed.request_ended(1, false);
        assert_eq!(resumed.bytes_sent(), 90_000 - 2 * BLOCK_BYTES);
    }

    #[test]
    fn a_dropped_first_report_loses_nothing_when_the_start_is_known() {
        let size = 8 * BLOCK_BYTES;
        let ranges = ChunkRangesSeq::from_ranges([
            ChunkRanges::empty(),
            ChunkRanges::empty(),
            ChunkRanges::chunks(32..64),
        ]);
        let starts = RequestStarts::of(&ranges);
        assert_eq!(
            starts.at(2),
            Some(Span {
                start: 2 * BLOCK_BYTES,
                end: Some(4 * BLOCK_BYTES)
            })
        );
        assert_eq!(starts.at(0), None);
        let mut meter = Meter::default();
        meter.blob_started(1, 2, size, starts.at(2));
        // The reports for the first two blocks of the range never arrived.
        meter.position(1, 3 * BLOCK_BYTES);
        assert_eq!(meter.bytes_sent(), BLOCK_BYTES);
        // Nor did the last one: the request completing says it was sent.
        meter.request_ended(1, true);
        assert_eq!(meter.bytes_sent(), 2 * BLOCK_BYTES);

        // A whole collection: every file from its start, however many there are.
        let all = RequestStarts::of(&ChunkRangesSeq::all());
        let whole = Some(Span {
            start: 0,
            end: None,
        });
        assert_eq!(all.at(2), whole);
        assert_eq!(all.at(1_000), whole);
        // A request reaching far before it repeats is not walked to its end.
        let far = ChunkRangesSeq::from_ranges_infinite(
            std::iter::repeat_n(ChunkRanges::empty(), 3).chain([ChunkRanges::all()]),
        );
        assert_eq!(RequestStarts::of(&far).at(5), whole);
    }

    #[test]
    fn a_request_that_skips_far_costs_nothing_to_look_into() {
        // On the wire a request is runs of (blobs to skip, ranges): a few bytes can skip
        // 2^40 blobs. Nothing per skipped blob may be spent on it.
        let near = ChunkRangesSeq::from_ranges_infinite([
            ChunkRanges::empty(),
            ChunkRanges::empty(),
            ChunkRanges::all(),
        ]);
        let mut wire = serde_json::to_value(&near).unwrap();
        assert_eq!(wire[0][0], 2, "{wire}");
        wire[0][0] = serde_json::json!(1u64 << 40);
        let far: ChunkRangesSeq = serde_json::from_value(wire).unwrap();
        let started = Instant::now();
        let starts = RequestStarts::of(&far);
        assert!(started.elapsed() < Duration::from_millis(100));
        assert_eq!(starts.at(1 << 39), None);
        assert_eq!(
            starts.at((1 << 40) + 5),
            Some(Span {
                start: 0,
                end: None
            })
        );
    }

    #[test]
    fn what_the_size_check_sent_counts_once_a_fetch_follows() {
        let mut meter = Meter::default();
        // A small file whole, and the last block of a large one.
        meter.probed(2, 100);
        meter.probed(3, 4 * BLOCK_BYTES + 10);
        assert_eq!(meter.bytes_sent(), 0, "maybe the receiver stops here");
        meter.blob_started(
            7,
            3,
            4 * BLOCK_BYTES + 10,
            Some(Span {
                start: 0,
                end: Some(4 * BLOCK_BYTES),
            }),
        );
        assert_eq!(meter.bytes_sent(), 110);
        for block in 1..=4 {
            meter.position(7, block * BLOCK_BYTES);
        }
        meter.request_ended(7, true);
        assert_eq!(meter.bytes_sent(), 4 * BLOCK_BYTES + 110);
    }

    #[test]
    fn parallel_ranges_of_one_file_add_up_and_never_count_twice() {
        let size = 8 * BLOCK_BYTES;
        let mut meter = Meter::default();
        // Four requests, each for a quarter of one file, reporting in any order.
        for request in 0..4u64 {
            meter.blob_started(request, 2, size, None);
        }
        let mut seen = 0;
        for step in 1..=2u64 {
            for request in [3u64, 1, 0, 2] {
                let start = request * 2 * BLOCK_BYTES;
                meter.position(request, start + step * BLOCK_BYTES);
                let now = meter.bytes_sent();
                assert!(now >= seen, "went back from {seen} to {now}");
                seen = now;
            }
        }
        assert_eq!(meter.bytes_sent(), size);
        for request in 0..4 {
            meter.request_ended(request, true);
        }
        // Ranges ending do not make the file count twice.
        assert_eq!(meter.bytes_sent(), size);
    }

    #[test]
    fn a_size_check_is_told_apart_from_a_fetch() {
        let all = ChunkRanges::all;
        let last = ChunkRanges::last_chunk;
        // The check before an offer is fetched (this crate's), and lane T's first request:
        // lists and names in full, then only the last chunk of every file.
        assert!(!asks_for_file_bytes(&ChunkRangesSeq::from_ranges_infinite(
            [all(), last()]
        )));
        assert!(!asks_for_file_bytes(&ChunkRangesSeq::from_ranges_infinite(
            [all(), all(), last()]
        )));
        // Only the lists.
        assert!(!asks_for_file_bytes(&ChunkRangesSeq::from_ranges([
            all(),
            all()
        ])));
        // A whole collection, and a resumed one that asks for the rest of one file.
        assert!(asks_for_file_bytes(&ChunkRangesSeq::all()));
        assert!(asks_for_file_bytes(&ChunkRangesSeq::from_ranges([
            ChunkRanges::empty(),
            ChunkRanges::empty(),
            ChunkRanges::empty(),
            ChunkRanges::chunks(5..),
        ])));
        assert!(asks_for_file_bytes(&ChunkRangesSeq::from_ranges_infinite(
            [all(), all(), last(), all()]
        )));
    }

    #[test]
    fn progress_is_reported_at_most_five_times_a_second() {
        let mut meter = Meter::default();
        let start = Instant::now();
        let reports = (0..1000)
            .filter(|ms| meter.report_due(start + Duration::from_millis(*ms)))
            .count();
        assert_eq!(reports, 5);
    }

    #[test]
    fn only_a_close_by_the_receiver_with_code_zero_means_done() {
        assert_eq!(ConnectionEnd::of(None), ConnectionEnd::Lost);
        assert_eq!(
            ConnectionEnd::of(Some(&ConnectionError::TimedOut)),
            ConnectionEnd::Lost
        );
        assert_eq!(
            ConnectionEnd::of(Some(&ConnectionError::LocallyClosed)),
            ConnectionEnd::Lost
        );
        assert_eq!(
            ConnectionEnd::of(Some(&ConnectionError::Reset)),
            ConnectionEnd::Lost
        );
    }
}
