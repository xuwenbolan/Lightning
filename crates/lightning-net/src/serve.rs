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
/// that resumes asks only for what it is missing. So progress is where the transfer stands:
/// every file it has moved past counts in full, the current one up to the last position
/// sent. For a resumed download that is the truth too, since what was skipped is what the
/// receiver already has.
#[derive(Debug, Default)]
pub(crate) struct Meter {
    /// Size of the file blobs the transfer has moved past.
    passed: u64,
    index: u64,
    size: u64,
    position: u64,
    last_report: Option<Instant>,
}

impl Meter {
    pub(crate) fn blob_started(&mut self, index: u64, size: u64) {
        self.pass_current();
        self.index = index;
        self.size = size;
    }

    pub(crate) fn position(&mut self, end_offset: u64) {
        self.position = end_offset.min(self.size);
    }

    /// A request ended. One that sent everything has also finished its last blob.
    pub(crate) fn request_ended(&mut self, sent_all: bool) {
        if sent_all {
            self.pass_current();
        }
    }

    fn pass_current(&mut self) {
        if self.index >= FIRST_FILE_INDEX {
            self.passed += self.size;
        }
        self.index = 0;
        self.size = 0;
        self.position = 0;
    }

    pub(crate) fn bytes_sent(&self) -> u64 {
        if self.index >= FIRST_FILE_INDEX {
            self.passed + self.position
        } else {
            self.passed
        }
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
    fn the_meter_counts_files_only_and_where_the_transfer_stands() {
        let mut meter = Meter::default();
        // The hash sequence and the collection metadata do not count.
        meter.blob_started(0, 96);
        meter.position(96);
        meter.blob_started(1, 40);
        meter.position(40);
        assert_eq!(meter.bytes_sent(), 0);

        meter.blob_started(2, 1000);
        meter.position(400);
        assert_eq!(meter.bytes_sent(), 400);
        // The next file starting means the previous one is through.
        meter.blob_started(3, 500);
        assert_eq!(meter.bytes_sent(), 1000);
        meter.position(500);
        meter.request_ended(true);
        assert_eq!(meter.bytes_sent(), 1500);

        // A resumed request starts in the middle of a file: the position is what counts.
        let mut resumed = Meter::default();
        resumed.blob_started(2, 1000);
        resumed.position(900);
        assert_eq!(resumed.bytes_sent(), 900);
        // Cut short there, the file is not counted as through.
        resumed.request_ended(false);
        assert_eq!(resumed.bytes_sent(), 900);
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
