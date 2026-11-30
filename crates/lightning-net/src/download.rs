//! Downloading a share: authorise, fetch into the blob store, and write the files out
//! without ever touching anything that was already in the destination folder.
//!
//! The files are first written to a private staging folder inside the destination (same
//! volume, so moving them is a rename), under names made safe for this machine, and only
//! then moved to their final names, which are always new ones: a name that is taken gets
//! `(2)`. A download that fails leaves nothing behind but, at worst, the staging folder of a
//! crash, which a later download into the same folder removes once it is a day old.
//!
//! Progress and resuming. A download first asks for the share's list of contents, its names
//! and the last chunk of every file. That costs one small request and gives the verified
//! size of every file, so progress has a true total from the start, and what an earlier
//! attempt already fetched is counted as done. A connection that breaks is retried with
//! backoff ([`RetryPolicy`]); the store keeps what arrived (the download pins it for as long
//! as it runs), and the next attempt asks only for what is missing. Every attempt asks the
//! sender for the share again, so a share that was revoked meanwhile is not fetched further.
//!
//! Cancelling. Dropping the future of a download cancels it: the connection is closed, the
//! pin is released (so the store forgets the partial data at its next collection) and the
//! staging folder is removed, also when a file was being written into it at that moment.
//!
//! Disk cost. The fetch goes into the blob store in the app's data directory, and the
//! export copies it to the destination. On file systems that can clone files (APFS, Btrfs,
//! XFS, ReFS) the copy shares the data and costs nothing; on the others (NTFS, ext4), and
//! whenever the destination is on another volume, the data is written twice and exists
//! twice until the store lets go of its copy: it is released the moment the download
//! returns, and deleted at the store's next garbage collection (`BLOB_GC_INTERVAL`).
//!
//! The export is a copy (`ExportMode::Copy`) and not a move out of the store
//! (`TryReference`), although that would save the second write: a moved file stays listed
//! in the store as the content of its hash until the collector runs, and the store is
//! shared. Another share of the same content would be left serving a file that now belongs
//! to the user, and a second download of the same content would be "completed" from
//! whatever the user has made of that file in the meantime.

use crate::content_check::ContentLimits;
use crate::error::{NetError, NetStage};
use crate::manifest::{ShareManifest, MANIFEST_NAME, MAX_MANIFEST_BYTES};
use crate::node::{classify_connection, P2pNode};
use crate::parallel::{self, FileState, ParallelFetch, Shared, Workers};
use crate::progress::{ProgressSink, ProgressStage};
use crate::serve::DeliveryGuard;
use futures::stream::FuturesUnordered;
use futures::{Stream, StreamExt};
use iroh::endpoint::Connection;
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayUrl};
use iroh_blobs::{
    api::{
        blobs::{Bitfield, BlobStatus},
        proto::ExportProgressItem,
        remote::{GetProgress, GetProgressItem},
        Store, TempTag,
    },
    format::collection::Collection,
    get::GetError,
    hashseq::HashSeq,
    protocol::{ChunkRanges, ChunkRangesExt, ChunkRangesSeq, GetRequest},
    ticket::BlobTicket,
    Hash, HashAndFormat,
};
use lightning_proto::{ChannelKind, ControlMessage, LightningTicket, PeerInfo, CONTROL_ALPN};
use lightning_storage::safe_path::{
    relative_components, sanitize_relative_path, sweep_stale_temps, temp_sibling, NamePicker,
};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, Instant};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tracing::debug;
use uuid::Uuid;

/// How long a download waits at each point where it depends on the other side.
#[derive(Debug, Clone, Copy)]
pub struct DownloadTimeouts {
    /// Reaching the sender: each of the two connections a download opens.
    pub connect: Duration,
    /// The sender's answer to the authorisation request, once connected. It may be checking
    /// a password, which is slow by design.
    pub reply: Duration,
    /// How long the data may stand still. Every piece that arrives starts the wait again,
    /// so this is no limit on the length of a download, only on its silence.
    pub stall: Duration,
}

impl Default for DownloadTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(20),
            reply: Duration::from_secs(30),
            stall: Duration::from_secs(45),
        }
    }
}

/// How often a download that broke off for a reason that may pass (the connection dropped,
/// the sender went quiet or could not be reached) is tried again, and how long it waits
/// before each new try. A refusal, a damaged share or a full disk is never retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Tries in all, the first one included. 1 means no retry.
    pub attempts: u32,
    /// The wait before the second try; it doubles for every further one.
    pub first_delay: Duration,
    pub max_delay: Duration,
}

impl RetryPolicy {
    pub const NONE: Self = Self {
        attempts: 1,
        first_delay: Duration::ZERO,
        max_delay: Duration::ZERO,
    };

    /// The wait after `failed` tries have failed.
    pub(crate) fn delay(&self, failed: u32) -> Duration {
        let factor = 1u32 << failed.saturating_sub(1).min(16);
        self.first_delay.saturating_mul(factor).min(self.max_delay)
    }
}

impl Default for RetryPolicy {
    /// Four tries over about fifteen seconds: long enough for Wi-Fi to come back or a laptop
    /// lid to be opened again, short enough that a sender that is really gone is reported.
    fn default() -> Self {
        Self {
            attempts: 4,
            first_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(8),
        }
    }
}

/// Everything about how one download runs.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub timeouts: DownloadTimeouts,
    pub retry: RetryPolicy,
    pub progress: ProgressSink,
    /// Who this side tells the sender it is; `None` tells it nothing.
    pub requester: Option<PeerInfo>,
    /// What this side takes: checked on the sizes the sender's provider proves, before any
    /// file content is fetched.
    pub limits: ContentLimits,
    /// How large files are fetched: over several streams, and from the source's mirrors.
    pub parallel: ParallelFetch,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            timeouts: DownloadTimeouts::default(),
            retry: RetryPolicy::default(),
            progress: ProgressSink::none(),
            requester: None,
            limits: ContentLimits::default(),
            parallel: ParallelFetch::default(),
        }
    }
}

/// An authorisation answer is a few fields; anything much larger is not one.
const MAX_AUTH_REPLY_BYTES: usize = 64 * 1024;

/// Bounds on the two parts of a collection that are read into memory to unpack it. A million
/// files is far beyond any real share; a sender that claims more is not sending a share.
const MAX_COLLECTION_ENTRIES: u64 = 1_000_000;
const MAX_COLLECTION_NAMES_BYTES: u64 = 256 * 1024 * 1024;

/// How old a staging folder has to be before a later download removes it as the leftover of
/// a crash. Staging folders live for the length of an export, minutes at most.
const STALE_STAGING_AGE: Duration = Duration::from_secs(24 * 3600);

/// How often a final name is tried again when something else takes it first.
const PLACE_ATTEMPTS: usize = 64;

/// How often the path of a running transfer is looked at. Often enough to notice a relay
/// connection turning direct, rarely enough to cost nothing.
const CHANNEL_SAMPLE_EVERY: Duration = Duration::from_millis(250);

/// Where a P2P share can be fetched from: the sender, and the root of the share's content.
#[derive(Debug, Clone)]
pub struct ShareSource {
    addr: EndpointAddr,
    root: Hash,
    /// Other senders of the same content, each under a share of its own.
    mirrors: Vec<Mirror>,
}

/// Another sender of a share's content: the node and the share it has it under. A mirror
/// authorises its own share like any sender, and grants its own lease.
#[derive(Clone)]
struct Mirror {
    addr: EndpointAddr,
    share_id: Uuid,
    /// The password of the mirror's own share. Never the link's: that one is for the link's
    /// sender, and a mirror is some other node.
    password: Option<String>,
}

impl std::fmt::Debug for Mirror {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mirror")
            .field("addr", &self.addr)
            .field("share_id", &self.share_id)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl ShareSource {
    /// From the iroh blob ticket inside a v2 link.
    pub fn from_blob_ticket(blob_ticket: &str) -> Result<Self, NetError> {
        let ticket: BlobTicket = blob_ticket
            .parse()
            .map_err(|e| NetError::InvalidTicket(format!("{e}")))?;
        if !ticket.format().is_hash_seq() {
            return Err(NetError::InvalidTicket(
                "the ticket does not point to a share".into(),
            ));
        }
        Ok(Self {
            addr: ticket.addr().clone(),
            root: ticket.hash(),
            mirrors: Vec::new(),
        })
    }

    /// The share id and source of a P2P link, v2 or compact.
    pub fn from_ticket(ticket: &LightningTicket) -> Result<(Uuid, Self), NetError> {
        match ticket {
            LightningTicket::P2p {
                share_id,
                blob_ticket,
                ..
            } => Ok((*share_id, Self::from_blob_ticket(blob_ticket)?)),
            LightningTicket::P2pCompact(compact) => {
                let id = PublicKey::from_bytes(&compact.node_id)
                    .map_err(|_| NetError::InvalidTicket("not a valid node id".into()))?;
                let mut addr = EndpointAddr::new(id);
                // Only a hint: without it (or with one that no longer works) the sender is
                // found by its id.
                if let Some(relay) = compact
                    .relay_url
                    .as_deref()
                    .and_then(|url| url.parse::<RelayUrl>().ok())
                {
                    addr = addr.with_relay_url(relay);
                }
                Ok((
                    compact.share_id,
                    Self {
                        addr,
                        root: Hash::from_bytes(compact.root_hash),
                        mirrors: Vec::new(),
                    },
                ))
            }
            _ => Err(NetError::InvalidTicket("not a P2P share".into())),
        }
    }

    /// The node id of the sender.
    pub fn node_id(&self) -> String {
        self.addr.id.to_string()
    }

    /// Also fetch from the sender of `link`, a P2P link to the same content (another device
    /// that shares the same files), authorising with `password` (the password of that link's
    /// share, if it has one; the download's own password is never sent to a mirror). Only
    /// large files are fetched from more than one sender (see [`ParallelFetch`]); a mirror
    /// that refuses, cannot be reached or breaks off is left out and costs nothing but the
    /// try. The link's sender remains the one that counts: it is asked first, and the
    /// download fails when it fails.
    pub fn with_mirror(
        mut self,
        link: &LightningTicket,
        password: Option<String>,
    ) -> Result<Self, NetError> {
        let (share_id, other) = Self::from_ticket(link)?;
        if other.root != self.root {
            return Err(NetError::InvalidTicket(
                "the mirror's link is for different content".into(),
            ));
        }
        let known = std::iter::once(&self.addr)
            .chain(self.mirrors.iter().map(|m| &m.addr))
            .any(|addr| addr.id == other.addr.id);
        if !known {
            self.mirrors.push(Mirror {
                addr: other.addr,
                share_id,
                password,
            });
        }
        Ok(self)
    }

    /// How many other senders this source has besides the link's.
    pub fn mirror_count(&self) -> usize {
        self.mirrors.len()
    }
}

/// The node a P2P link would make us download from, whichever version of link it is.
pub fn ticket_sender_node_id(ticket: &LightningTicket) -> Option<String> {
    ShareSource::from_ticket(ticket)
        .ok()
        .map(|(_, source)| source.node_id())
}

#[derive(Debug, Clone)]
pub struct DownloadedContent {
    /// Where every received file is now, in the order of the share, followed by the folders
    /// that arrived empty. These are the real paths: a name that was taken, or that this
    /// machine cannot store, came out different from the one the sender used.
    pub exported_paths: Vec<PathBuf>,
    pub total_bytes: u64,
    /// The path the data took, sampled at the end of the transfer.
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
    /// How many tries it took.
    pub attempts: u32,
    /// Bytes that came over the network for this download, every try included. Less than
    /// `total_bytes` when the store already had part of the content; about `total_bytes`
    /// when a broken try was resumed instead of started over.
    pub fetched_bytes: u64,
    /// Who the sender says it is (its `AuthorizeResponse`). Display text, unsanitised.
    pub sender: Option<PeerInfo>,
}

/// One file of a fetched share.
#[derive(Debug, Clone)]
pub struct FetchedEntry {
    /// The name as the sender gave it, `/`-separated. Checked to stay inside the share (no
    /// `..`, not absolute), not otherwise changed.
    pub name: String,
    /// `name` made storable on this machine. Two entries can still come out the same here
    /// (`Readme` and `README` on a file system that ignores case): a caller that writes
    /// them to disk itself has to tell them apart.
    pub path: PathBuf,
    pub size: u64,
    pub executable: bool,
    hash: Hash,
}

/// A share that is authorised and complete in the local blob store but not written anywhere
/// yet. The content stays in the store for as long as this value lives. Write each entry
/// wherever it belongs with [`write_entry_to`](Self::write_entry_to) (an Android
/// `MediaStore` descriptor, a socket, memory), or let [`P2pNode::download_share_from`] put
/// it all into a folder.
pub struct FetchedShare {
    pub entries: Vec<FetchedEntry>,
    /// Folders of the share with nothing in them, `/`-separated, in the order the sender
    /// listed them.
    pub empty_dirs: Vec<String>,
    /// Sum of the sizes of `entries`.
    pub total_bytes: u64,
    pub fetched_bytes: u64,
    pub attempts: u32,
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
    /// Who the sender says it is (its `AuthorizeResponse`). Display text, unsanitised.
    pub sender: Option<PeerInfo>,
    store: Store,
    _pin: TempTag,
    /// The data connections of the try that brought everything (the sender's, then any
    /// mirrors'), kept open until the content is where it belongs: a sender takes a clean
    /// close as "delivered", and any way out before
    /// [`confirm_delivery`](Self::confirm_delivery) says "abandoned".
    delivery: Vec<DeliveryGuard>,
}

impl std::fmt::Debug for FetchedShare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FetchedShare")
            .field("entries", &self.entries.len())
            .field("total_bytes", &self.total_bytes)
            .finish_non_exhaustive()
    }
}

impl FetchedShare {
    /// Everything arrived and is where it belongs: tell the sender so. Callers that write
    /// the entries themselves call this once they are done; dropping the value without it
    /// tells the sender the download was abandoned.
    pub fn confirm_delivery(&mut self) {
        for delivery in self.delivery.drain(..) {
            delivery.confirm();
        }
    }

    /// Stream the content of `entries[index]` into `writer`, then flush it. Returns the
    /// bytes written.
    pub async fn write_entry_to<W>(&self, index: usize, mut writer: W) -> Result<u64, NetError>
    where
        W: AsyncWrite + Unpin,
    {
        let entry = self
            .entries
            .get(index)
            .ok_or_else(|| NetError::InvalidPath("no such entry".into()))?;
        let mut reader = self.store.blobs().reader(entry.hash);
        let written = tokio::io::copy(&mut reader, &mut writer)
            .await
            .map_err(NetError::Export)?;
        writer.flush().await.map_err(NetError::Export)?;
        Ok(written)
    }
}

/// The parts of a share that the first request of every try brings: what is in it.
struct Listing {
    /// Name, content and verified size of each entry, the manifest entry included.
    entries: Vec<(String, Hash, u64)>,
    /// Index into `entries` of what looks like the manifest (last entry, its name, small).
    manifest: Option<usize>,
}

impl Listing {
    /// The share's one top-level item, or how many there are.
    fn display_name(&self) -> Option<String> {
        let mut tops: Vec<&str> = self
            .files()
            .filter_map(|(name, _, _)| name.split('/').next())
            .collect();
        tops.sort_unstable();
        tops.dedup();
        match tops.as_slice() {
            [] => None,
            [only] => Some((*only).to_owned()),
            many => Some(format!("{} items", many.len())),
        }
    }

    fn files(&self) -> impl Iterator<Item = &(String, Hash, u64)> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(index, _)| Some(*index) != self.manifest)
            .map(|(_, entry)| entry)
    }
}

impl P2pNode {
    /// Authorize with the peer over `lightning/ctrl/1` (which issues a short-lived data-layer
    /// lease on the sender) and download + verify + export the collection via `iroh-blobs`.
    /// One try, no progress report; see [`download_share_from`](Self::download_share_from).
    /// `requester` is who this side tells the sender it is; `None` tells it nothing.
    pub async fn download_share(
        &self,
        share_id: Uuid,
        blob_ticket_str: &str,
        password: Option<String>,
        requester: Option<PeerInfo>,
        dest_dir: &Path,
    ) -> Result<DownloadedContent, NetError> {
        self.download_share_limited(
            share_id,
            blob_ticket_str,
            password,
            requester,
            dest_dir,
            &ContentLimits::default(),
        )
        .await
    }

    /// [`download_share`](Self::download_share), fetching only content within `limits`.
    pub async fn download_share_limited(
        &self,
        share_id: Uuid,
        blob_ticket_str: &str,
        password: Option<String>,
        requester: Option<PeerInfo>,
        dest_dir: &Path,
        limits: &ContentLimits,
    ) -> Result<DownloadedContent, NetError> {
        let source = ShareSource::from_blob_ticket(blob_ticket_str)?;
        let options = DownloadOptions {
            retry: RetryPolicy::NONE,
            requester,
            limits: limits.clone(),
            ..DownloadOptions::default()
        };
        self.download_share_from(share_id, &source, password, dest_dir, &options)
            .await
    }

    /// [`download_share`](Self::download_share) with chosen timeouts.
    pub async fn download_share_with(
        &self,
        share_id: Uuid,
        blob_ticket_str: &str,
        password: Option<String>,
        dest_dir: &Path,
        timeouts: &DownloadTimeouts,
    ) -> Result<DownloadedContent, NetError> {
        let source = ShareSource::from_blob_ticket(blob_ticket_str)?;
        let options = DownloadOptions {
            timeouts: *timeouts,
            retry: RetryPolicy::NONE,
            ..DownloadOptions::default()
        };
        self.download_share_from(share_id, &source, password, dest_dir, &options)
            .await
    }

    /// Ask the sender of a P2P link what is behind it (`DescribeShare`): nothing is counted,
    /// leased or checked on its side. The answer is the sender's word, for display only.
    pub async fn describe_share(
        &self,
        share_id: Uuid,
        source: &ShareSource,
    ) -> Result<ControlMessage, NetError> {
        self.send_control(
            source.addr.clone(),
            &ControlMessage::DescribeShare { share_id },
        )
        .await
    }

    /// Fetch share `share_id` from `source` and save it into `dest_dir`, reporting progress
    /// and retrying as `options` say.
    pub async fn download_share_from(
        &self,
        share_id: Uuid,
        source: &ShareSource,
        password: Option<String>,
        dest_dir: &Path,
        options: &DownloadOptions,
    ) -> Result<DownloadedContent, NetError> {
        let mut fetched = self
            .fetch_share(share_id, source, password, options)
            .await?;
        options.progress.update(|p| p.stage = ProgressStage::Saving);
        let exported_paths = self
            .export_share_reporting(&fetched, dest_dir, &options.progress)
            .await?;
        fetched.confirm_delivery();
        Ok(DownloadedContent {
            exported_paths,
            total_bytes: fetched.total_bytes,
            channel: fetched.channel,
            rtt_ms: fetched.rtt_ms,
            attempts: fetched.attempts,
            fetched_bytes: fetched.fetched_bytes,
            sender: fetched.sender.clone(),
        })
    }

    /// Authorise and fetch share `share_id` into the local blob store, without writing it
    /// anywhere: see [`FetchedShare`].
    pub async fn fetch_share(
        &self,
        share_id: Uuid,
        source: &ShareSource,
        password: Option<String>,
        options: &DownloadOptions,
    ) -> Result<FetchedShare, NetError> {
        // Nothing else holds what is about to arrive, and the store deletes what nothing
        // holds. This pin lasts until the caller is done with the content, across every try;
        // it is in memory only, so a crash cannot leave it behind.
        let content = HashAndFormat::hash_seq(source.root);
        let pin = self
            .store
            .tags()
            .temp_tag(content)
            .await
            .map_err(|err| NetError::Store(std::io::Error::other(err.to_string())))?;

        let progress = &options.progress;
        let mut fetched_bytes = 0;
        let mut attempt = 0;
        let (listing, channel, rtt_ms, sender, delivery) = loop {
            attempt += 1;
            progress.update(|p| {
                p.stage = ProgressStage::Connecting;
                p.attempt = attempt;
            });
            match self
                .fetch_attempt(
                    share_id,
                    source,
                    password.clone(),
                    options,
                    &mut fetched_bytes,
                )
                .await
            {
                Ok(done) => break done,
                Err(err) if attempt < options.retry.attempts && is_transient(&err) => {
                    debug!(attempt, %err, "a download broke off; trying again");
                    tokio::time::sleep(options.retry.delay(attempt)).await;
                }
                Err(err) => return Err(err),
            }
        };

        let manifest = match listing.manifest {
            Some(index) => {
                let bytes = self
                    .store
                    .blobs()
                    .get_bytes(listing.entries[index].1)
                    .await
                    .map_err(|_| NetError::InvalidContent("unreadable manifest".into()))?;
                // Anything else under that name is a file like any other.
                ShareManifest::decode(&bytes)
            }
            None => None,
        };
        let files: Vec<&(String, Hash, u64)> = if manifest.is_some() {
            listing.files().collect()
        } else {
            listing.entries.iter().collect()
        };
        let (empty_dirs, executable) = manifest
            .map(|m| (m.empty_dirs, m.executable))
            .unwrap_or_default();
        let executable: HashSet<String> = executable.into_iter().collect();
        let mut entries = Vec::with_capacity(files.len());
        for (name, hash, size) in files {
            let path = sanitize_relative_path(name).map_err(|err| {
                NetError::InvalidPath(format!("rejected unsafe relative path: {err}"))
            })?;
            entries.push(FetchedEntry {
                name: name.clone(),
                path,
                size: *size,
                executable: executable.contains(name),
                hash: *hash,
            });
        }
        for dir in &empty_dirs {
            relative_components(dir).map_err(|err| {
                NetError::InvalidPath(format!("rejected unsafe relative path: {err}"))
            })?;
        }
        let total_bytes = entries.iter().map(|e| e.size).sum();
        progress.update(|p| {
            p.bytes_done = total_bytes;
            p.total_bytes = total_bytes;
        });
        Ok(FetchedShare {
            entries,
            empty_dirs,
            total_bytes,
            fetched_bytes,
            attempts: attempt,
            channel,
            rtt_ms,
            sender,
            store: self.store.clone(),
            _pin: pin,
            delivery,
        })
    }

    /// One try: authorise, learn what the share holds, fetch what is missing.
    async fn fetch_attempt(
        &self,
        share_id: Uuid,
        source: &ShareSource,
        password: Option<String>,
        options: &DownloadOptions,
        fetched_bytes: &mut u64,
    ) -> Result<
        (
            Listing,
            ChannelKind,
            Option<u32>,
            Option<PeerInfo>,
            Vec<DeliveryGuard>,
        ),
        NetError,
    > {
        let timeouts = &options.timeouts;
        let (conn, sender) = self
            .open_data_connection(&source.addr, share_id, password, options)
            .await?;
        // The sender takes this connection closing cleanly as "delivered". It stays open
        // until the files are exported, and any way out before that says "abandoned".
        let delivery = DeliveryGuard::new(&conn);
        let mut flow = Flow {
            conn: &conn,
            stall: timeouts.stall,
            progress: &options.progress,
            sampled_at: None,
        };
        flow.sample(true);

        // Step 3: the list of contents, the names, and the last chunk of every file, which
        // proves its size. What the store has from an earlier try is not asked for again.
        let root = source.root;
        let remote = self.store.remote();
        let probe = GetRequest::new(
            root,
            ChunkRangesSeq::from_ranges_infinite([
                ChunkRanges::all(),
                ChunkRanges::all(),
                ChunkRanges::last_chunk(),
            ]),
        );
        let local = remote
            .local_for_request(probe)
            .await
            .map_err(|err| NetError::Store(std::io::Error::other(err.to_string())))?;
        if !local.is_complete() {
            flow.run(
                remote.execute_get(conn.clone(), local.missing()),
                fetched_bytes,
                |_| (),
            )
            .await?;
        }
        let listing = self.load_listing(root).await?;
        // Judged on the sizes the provider just proved, before any file content is asked for.
        let sizes: Vec<u64> = listing.files().map(|(_, _, size)| *size).collect();
        options
            .limits
            .check(&sizes)
            .map_err(|rejected| NetError::Other(rejected.into()))?;

        // Step 4: everything else, counted as file bytes on top of what is already here.
        let total: u64 = listing.files().map(|(_, _, size)| size).sum();
        let large = listing
            .entries
            .iter()
            .any(|(_, _, size)| options.parallel.applies_to(*size));
        let mut here = 0;
        let mut files = Vec::new();
        for (index, (_, hash, size)) in listing.entries.iter().enumerate() {
            let have = self.local_ranges(*hash).await?;
            if Some(index) != listing.manifest {
                here += have.total_bytes().min(*size);
            }
            if large {
                files.push(FileState {
                    // 0 is the list of contents and 1 the names.
                    offset: index as u64 + 2,
                    hash: *hash,
                    size: *size,
                    missing: if *size == 0 {
                        ChunkRanges::empty()
                    } else {
                        parallel::all_chunks(*size).difference(&have.ranges)
                    },
                });
            }
        }
        let name = listing.display_name();
        options.progress.update(|p| {
            p.stage = ProgressStage::Transferring;
            p.total_bytes = total;
            p.bytes_done = here.min(total);
            p.name = name;
        });
        let progress = &options.progress;
        let workers = options.parallel.streams.max(1) * (1 + source.mirrors.len());
        let mut deliveries = vec![delivery];
        match parallel::plan(&files, &options.parallel, workers) {
            Some(jobs) => {
                let mirrors = self
                    .fetch_parallel(
                        ParallelRun {
                            source,
                            options,
                            conn: &conn,
                            jobs,
                            here,
                            total,
                        },
                        &mut flow,
                        fetched_bytes,
                    )
                    .await?;
                deliveries.extend(mirrors);
            }
            None => {
                flow.run(
                    remote.fetch(conn.clone(), HashAndFormat::hash_seq(root)),
                    fetched_bytes,
                    |arrived| progress.update(|p| p.bytes_done = (here + arrived).min(total)),
                )
                .await?;
            }
        }

        let (channel, rtt_ms) = flow.sample(true);
        Ok((listing, channel, rtt_ms, sender, deliveries))
    }

    /// Ask the sender at `addr` for share `share_id` over the control channel, which makes
    /// it grant this node a lease on the share's content, then open the data connection that
    /// lease lets in. Returns the connection and who the sender says it is.
    async fn open_data_connection(
        &self,
        addr: &EndpointAddr,
        share_id: Uuid,
        password: Option<String>,
        options: &DownloadOptions,
    ) -> Result<(Connection, Option<PeerInfo>), NetError> {
        let timeouts = &options.timeouts;
        let endpoint = self.router.endpoint();

        // Step 1: Authorize against sender's SharePolicy via control ALPN.
        let control = connect(endpoint, addr.clone(), CONTROL_ALPN, timeouts.connect).await?;
        let auth_reply = tokio::time::timeout(
            timeouts.reply,
            request_authorization(&control, share_id, password, options.requester.clone()),
        )
        .await
        .map_err(|_| NetError::Timeout(NetStage::Authorize))??;
        control.close(0u32.into(), b"done");

        let sender = match auth_reply {
            ControlMessage::AuthorizeResponse {
                allowed: true,
                sender,
                ..
            } => sender,
            ControlMessage::AuthorizeResponse {
                allowed: false,
                reason,
                code,
                ..
            } => {
                let reason = reason.unwrap_or_else(|| "denied by sender".into());
                return Err(match code {
                    Some(code) => NetError::Refused { code, reason },
                    // A 0.1.0 sender: the text is all it gives.
                    None => NetError::Unauthorized(reason),
                });
            }
            _ => {
                return Err(NetError::Unauthorized("invalid auth response".into()));
            }
        };

        // Step 2: Connect via iroh-blobs ALPN (enforced by sender's DataAccessAuthorizer).
        let conn = connect(endpoint, addr.clone(), iroh_blobs::ALPN, timeouts.connect).await?;
        Ok((conn, sender))
    }

    /// Fetch `run.jobs` over several streams of the sender's data connection, and over the
    /// data connections of the source's mirrors as they come up. Returns the mirrors' delivery
    /// guards; a mirror that failed was left out and its pieces were fetched elsewhere.
    async fn fetch_parallel(
        &self,
        run: ParallelRun<'_>,
        flow: &mut Flow<'_>,
        fetched_bytes: &mut u64,
    ) -> Result<Vec<DeliveryGuard>, NetError> {
        let ParallelRun {
            source,
            options,
            conn,
            jobs,
            here,
            total,
        } = run;
        let progress = &options.progress;
        let on_progress =
            |arrived: u64| progress.update(|p| p.bytes_done = (here + arrived).min(total));
        let shared = Shared::new(
            source.root,
            &self.store,
            options.timeouts.stall,
            jobs,
            &on_progress,
        );
        let streams = options.parallel.streams.max(1);
        let mut workers: Workers<'_> = FuturesUnordered::new();
        for _ in 0..streams {
            workers.push(parallel::worker(&shared, conn.clone(), true));
        }
        let mut mirrors: FuturesUnordered<_> = source
            .mirrors
            .iter()
            .map(|mirror| {
                self.open_data_connection(
                    &mirror.addr,
                    mirror.share_id,
                    mirror.password.clone(),
                    options,
                )
            })
            .collect();
        let mut guards = Vec::new();
        let mut sample = tokio::time::interval(CHANNEL_SAMPLE_EVERY);
        let result = loop {
            tokio::select! {
                end = workers.next(), if !workers.is_empty() => {
                    if let Some(Err(err)) = end {
                        break Err(err);
                    }
                }
                opened = mirrors.next(), if !mirrors.is_empty() => match opened {
                    Some(Ok((mirror, _))) => {
                        if !shared.is_drained() {
                            for _ in 0..streams {
                                workers.push(parallel::worker(&shared, mirror.clone(), false));
                            }
                        }
                        guards.push(DeliveryGuard::new(&mirror));
                    }
                    Some(Err(err)) => debug!(%err, "a mirror could not be used"),
                    None => {}
                },
                _ = sample.tick() => {
                    flow.sample(false);
                }
            }
            if workers.is_empty() {
                if shared.is_drained() {
                    break Ok(());
                }
                // A mirror gave a piece back after the sender's workers had run out of work.
                workers.push(parallel::worker(&shared, conn.clone(), true));
            }
        };
        drop(workers);
        *fetched_bytes += shared.arrived.load(std::sync::atomic::Ordering::Relaxed);
        result.map(|()| guards)
    }

    /// The size of a blob the fetch has completed.
    async fn fetched_size(&self, hash: Hash) -> Result<u64, NetError> {
        match self.store.blobs().status(hash).await {
            Ok(BlobStatus::Complete { size }) => Ok(size),
            Ok(_) => Err(NetError::Transfer("the download is incomplete".into())),
            Err(err) => Err(NetError::Store(std::io::Error::other(err.to_string()))),
        }
    }

    /// What the store has of a blob.
    async fn local_ranges(&self, hash: Hash) -> Result<Bitfield, NetError> {
        self.store
            .blobs()
            .observe(hash)
            .await
            .map_err(|err| NetError::Store(std::io::Error::other(err.to_string())))
    }

    /// The share's entries with their sizes, from what the first request of a try brought.
    ///
    /// The list of hashes and the list of names are read into memory, so their sizes are
    /// checked first: the sender chooses them, and "a share" of a few gigabytes of names
    /// must fail here and not in the allocator.
    async fn load_listing(&self, root: Hash) -> Result<Listing, NetError> {
        let invalid = |what: &str| NetError::InvalidContent(what.to_owned());
        let blobs = self.store.blobs();

        if self.fetched_size(root).await? > (MAX_COLLECTION_ENTRIES + 1) * 32 {
            return Err(invalid("too many entries"));
        }
        let links = blobs
            .get_bytes(root)
            .await
            .map_err(|_| invalid("unreadable list of contents"))?;
        let links = HashSeq::try_from(links).map_err(|_| invalid("malformed list of contents"))?;
        let names = links.iter().next().ok_or_else(|| invalid("empty"))?;
        if self.fetched_size(names).await? > MAX_COLLECTION_NAMES_BYTES {
            return Err(invalid("the list of names is too large"));
        }
        let collection = Collection::load(root, &self.store)
            .await
            .map_err(|_| invalid("malformed collection"))?;

        let mut entries = Vec::with_capacity(collection.len());
        for (name, hash) in collection {
            // The sender said nothing about a file it does not have: its size is unproven.
            let size = self
                .store
                .blobs()
                .observe(hash)
                .await
                .map_err(|err| NetError::Store(std::io::Error::other(err.to_string())))?
                .validated_size()
                .ok_or_else(|| NetError::Transfer("the sender did not send a file".into()))?;
            entries.push((name, hash, size));
        }
        let manifest = entries.len().checked_sub(1).filter(|&last| {
            let (name, _, size) = &entries[last];
            name == MANIFEST_NAME && *size <= MAX_MANIFEST_BYTES
        });
        Ok(Listing { entries, manifest })
    }

    /// Write a fetched share's files into `dest_dir`. Returns their final paths.
    pub async fn export_share(
        &self,
        fetched: &FetchedShare,
        dest_dir: &Path,
    ) -> Result<Vec<PathBuf>, NetError> {
        self.export_share_reporting(fetched, dest_dir, &ProgressSink::none())
            .await
    }

    /// [`export_share`](Self::export_share), saying in `progress` when it begins to give the
    /// files their final names (`committing`).
    async fn export_share_reporting(
        &self,
        fetched: &FetchedShare,
        dest_dir: &Path,
        progress: &ProgressSink,
    ) -> Result<Vec<PathBuf>, NetError> {
        let dest_dir = std::path::absolute(dest_dir).map_err(NetError::Export)?;
        std::fs::create_dir_all(&dest_dir).map_err(NetError::Export)?;
        // A crashed receive can leave a whole tree behind: removing it is no job for an
        // async worker.
        let sweep_dir = dest_dir.clone();
        let _ =
            tokio::task::spawn_blocking(move || sweep_stale_temps(&sweep_dir, STALE_STAGING_AGE))
                .await;

        let mut staging = Staging::create(&dest_dir)?;
        let mut layout = Layout::new(staging.path());
        let mut staged: Vec<PathBuf> = Vec::with_capacity(fetched.entries.len());
        let mut executables = Vec::new();
        for entry in &fetched.entries {
            let target = layout.place_file(&entry.name)?;
            // Into a folder nothing else writes to, at a path that does not exist: the
            // export has nothing to overwrite and no link to follow.
            staging.export(&self.store, entry.hash, &target).await?;
            if entry.executable {
                executables.push(target.clone());
            }
            staged.push(target);
        }
        for dir in &fetched.empty_dirs {
            staged.push(layout.place_dir(dir)?);
        }
        for path in &executables {
            mark_executable(path).map_err(NetError::Export)?;
        }

        // One rename or link per top-level item, but a name may take many looks to find.
        // On the blocking pool, where dropping this future would not stop it: the files
        // would appear under their names after a cancel. So from here on it is not
        // cancelled (see `TransferProgress::committing`).
        progress.update(|p| p.committing = true);
        let publish_dir = dest_dir.clone();
        let (staging, published) = tokio::task::spawn_blocking(move || {
            // Before the files get their names: none is ever there without the system's
            // download mark (SP-10).
            lightning_storage::mark_received_tree(staging.path());
            let published = staging.publish(&publish_dir);
            (staging, published)
        })
        .await
        .map_err(|err| NetError::Other(err.into()))?;
        let published = published.map_err(NetError::Export)?;
        let exported = staged
            .iter()
            .filter_map(|path| {
                let below = path.strip_prefix(staging.path()).ok()?;
                let mut parts = below.components();
                let top = parts.next()?;
                let final_top = published.get(top.as_os_str())?;
                let rest = parts.as_path();
                // Joining nothing would still add a separator: `notes.txt/`.
                Some(if rest.as_os_str().is_empty() {
                    final_top.clone()
                } else {
                    final_top.join(rest)
                })
            })
            .collect();
        Ok(exported)
    }
}

/// Whether trying again could help: the network, not the share, the sender's answer or
/// this machine's disk.
fn is_transient(err: &NetError) -> bool {
    matches!(
        err,
        NetError::Connect(_) | NetError::Timeout(_) | NetError::Transfer(_)
    )
}

/// What a parallel fetch is given: the share, where it comes from, and what is to be fetched.
struct ParallelRun<'a> {
    source: &'a ShareSource,
    options: &'a DownloadOptions,
    conn: &'a Connection,
    jobs: Vec<parallel::Job>,
    /// File bytes the store had before this try, and the share's file bytes.
    here: u64,
    total: u64,
}

/// One request on the data connection, watched for silence, with the connection's path
/// sampled as data flows.
struct Flow<'a> {
    conn: &'a Connection,
    stall: Duration,
    progress: &'a ProgressSink,
    sampled_at: Option<Instant>,
}

impl Flow<'_> {
    /// Classify the connection's path now if `force` or if the last look is old, and report
    /// it. Returns the latest classification.
    fn sample(&mut self, force: bool) -> (ChannelKind, Option<u32>) {
        let due = self
            .sampled_at
            .is_none_or(|at| at.elapsed() >= CHANNEL_SAMPLE_EVERY);
        if force || due {
            self.sampled_at = Some(Instant::now());
            let (channel, rtt_ms) = classify_connection(self.conn);
            self.progress.update(|p| {
                p.channel = channel;
                p.rtt_ms = rtt_ms;
            });
            return (channel, rtt_ms);
        }
        let now = self.progress.current();
        (now.channel, now.rtt_ms)
    }

    /// Run one request to its end. `arrived` is told the payload bytes of this request so
    /// far; `moved` gets them added however the request ends, so that a try that breaks
    /// off still counts what it brought.
    async fn run(
        &mut self,
        request: GetProgress,
        moved: &mut u64,
        mut arrived: impl FnMut(u64),
    ) -> Result<(), NetError> {
        let mut items = std::pin::pin!(request.stream());
        let mut so_far = 0;
        let result = loop {
            // Keep-alives hold a connection open under a peer that has stopped sending, so
            // the transport never gives up on its own: this is the only thing that does.
            let Ok(item) = tokio::time::timeout(self.stall, items.next()).await else {
                self.conn
                    .close(crate::serve::BLOBS_CLOSE_ABANDONED.into(), b"stalled");
                break Err(NetError::Timeout(NetStage::Transfer));
            };
            match item {
                Some(GetProgressItem::Progress(bytes)) => {
                    so_far = bytes;
                    arrived(bytes);
                    self.sample(false);
                }
                Some(GetProgressItem::Done(stats)) => {
                    so_far = so_far.max(stats.payload_bytes_read);
                    break Ok(());
                }
                Some(GetProgressItem::Error(err)) => break Err(fetch_error(err)),
                None => break Err(NetError::Transfer("ended without a result".into())),
            }
        };
        *moved += so_far;
        result
    }
}

async fn connect(
    endpoint: &Endpoint,
    target: EndpointAddr,
    alpn: &[u8],
    limit: Duration,
) -> Result<Connection, NetError> {
    match tokio::time::timeout(limit, endpoint.connect(target, alpn)).await {
        Err(_) => Err(NetError::Timeout(NetStage::Connect)),
        Ok(Err(err)) => Err(NetError::Connect(err.to_string())),
        Ok(Ok(conn)) => Ok(conn),
    }
}

/// One `AuthorizeShare` round trip on an open control connection: the same exchange as
/// `send_control_request`, with the connection made by the caller so that "cannot reach the
/// sender" and "the sender does not answer" stay two different failures.
async fn request_authorization(
    conn: &Connection,
    share_id: Uuid,
    password: Option<String>,
    requester: Option<PeerInfo>,
) -> Result<ControlMessage, NetError> {
    let broke = |err: &dyn std::fmt::Display| NetError::Connect(format!("authorisation: {err}"));
    let (mut send, mut recv) = conn.open_bi().await.map_err(|e| broke(&e))?;
    let request = serde_json::to_vec(&ControlMessage::AuthorizeShare {
        share_id,
        password,
        requester,
    })
    .map_err(|err| NetError::Other(err.into()))?;
    send.write_all(&request).await.map_err(|e| broke(&e))?;
    send.finish().map_err(|e| broke(&e))?;
    let reply = recv
        .read_to_end(MAX_AUTH_REPLY_BYTES)
        .await
        .map_err(|e| broke(&e))?;
    serde_json::from_slice(&reply)
        .map_err(|_| NetError::Transfer("the sender's answer could not be read".into()))
}

/// Whether a failed fetch failed here or over there.
pub(crate) fn fetch_error(err: GetError) -> NetError {
    if let Some(io) = err.local_write() {
        return NetError::Store(std::io::Error::new(io.kind(), io.to_string()));
    }
    match err {
        // Alternate form: the plain one of these errors is only the outermost layer.
        GetError::LocalFailure { .. } => NetError::Store(std::io::Error::other(format!("{err:#}"))),
        _ => NetError::Transfer(format!("{err:#}")),
    }
}

pub(crate) type ExportStream = Pin<Box<dyn Stream<Item = ExportProgressItem> + Send>>;

/// How long a cancelled download waits for the store to begin an export it had asked for,
/// before it removes the staging folder regardless.
const EXPORT_SETTLE: Duration = Duration::from_secs(10);

/// The private folder a download is written to before its files get their final names.
/// Removed with everything in it when dropped, which is what cleans up after a failed or
/// cancelled download.
pub(crate) struct Staging {
    path: PathBuf,
    /// The export running into this folder, until the store has said it started it.
    unstarted: Option<ExportStream>,
}

impl Staging {
    pub(crate) fn create(dest_dir: &Path) -> Result<Self, NetError> {
        let path = temp_sibling(&dest_dir.join("download"));
        // `create_dir`, not `create_dir_all`: the folder must be new, so that everything in
        // it was put there by this download.
        std::fs::create_dir(&path).map_err(NetError::Export)?;
        Ok(Self {
            path,
            unstarted: None,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Stand in for an export the store was asked for and has not begun.
    #[cfg(test)]
    pub(crate) fn set_unstarted(&mut self, export: ExportStream) {
        self.unstarted = Some(export);
    }

    /// Copy blob `hash` out of the store to `target`, inside this folder. Returns its size.
    async fn export(&mut self, store: &Store, hash: Hash, target: &Path) -> Result<u64, NetError> {
        let stream: ExportStream = Box::pin(store.blobs().export(hash, target).stream().await);
        let first = self.unstarted.insert(stream).next().await;
        match first {
            // From here on the store only writes into a folder that exists: if this one is
            // removed now, the write fails instead of bringing the folder back.
            Some(ExportProgressItem::Size(size)) => self.finish_export(size).await,
            Some(ExportProgressItem::Error(iroh_blobs::api::Error::Io(err))) => {
                self.unstarted = None;
                Err(NetError::Export(err))
            }
            _ => {
                self.unstarted = None;
                Err(NetError::Export(std::io::Error::other(
                    "the export ended without a result",
                )))
            }
        }
    }

    /// The rest of an export the store has begun.
    async fn finish_export(&mut self, size: u64) -> Result<u64, NetError> {
        let Some(mut stream) = self.unstarted.take() else {
            return Ok(size);
        };
        while let Some(item) = stream.next().await {
            match item {
                ExportProgressItem::Done => return Ok(size),
                ExportProgressItem::Error(iroh_blobs::api::Error::Io(err)) => {
                    return Err(NetError::Export(err))
                }
                ExportProgressItem::Size(_) | ExportProgressItem::CopyProgress(_) => {}
            }
        }
        Err(NetError::Export(std::io::Error::other(
            "the export ended without a result",
        )))
    }

    /// Move every top-level item out of the staging folder to a name in `dest_dir` that
    /// nothing has. Returns, for each staged top-level name, where it is now. All or
    /// nothing: if one item cannot be placed, those already placed are taken back.
    fn publish(&self, dest_dir: &Path) -> std::io::Result<HashMap<OsString, PathBuf>> {
        let mut top: Vec<_> = std::fs::read_dir(&self.path)?.collect::<Result<_, _>>()?;
        top.sort_by_key(|entry| entry.file_name());

        let mut names = NamePicker::new();
        let mut placed: HashMap<OsString, PathBuf> = HashMap::new();
        for entry in top {
            let name = entry.file_name();
            let is_dir = entry.file_type()?.is_dir();
            let moved = if is_dir {
                place_dir(&entry.path(), dest_dir, &name.to_string_lossy(), &mut names)
            } else {
                place_file(&entry.path(), dest_dir, &name.to_string_lossy(), &mut names)
            };
            match moved {
                Ok(final_path) => {
                    placed.insert(name, final_path);
                }
                Err(err) => {
                    // These names did not exist before this download made them.
                    for path in placed.values() {
                        let _ = match std::fs::symlink_metadata(path) {
                            Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
                            _ => std::fs::remove_file(path),
                        };
                    }
                    return Err(err);
                }
            }
        }
        Ok(placed)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let path = std::mem::take(&mut self.path);
        // An export the store was asked for and has not begun yet. When it begins, it first
        // creates the folder its file goes into: removing this folder now could have it come
        // back, with a partial file in it, after the download was cancelled. So the removal
        // waits until the store has said something about that export (it then stops, since
        // nobody listens any more), or for a while if it never does.
        if let (Some(mut unstarted), Ok(runtime)) =
            (self.unstarted.take(), tokio::runtime::Handle::try_current())
        {
            runtime.spawn(async move {
                let _ = tokio::time::timeout(EXPORT_SETTLE, unstarted.next()).await;
                drop(unstarted);
                let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(path)).await;
            });
            return;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

fn taken(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::AlreadyExists
}

fn out_of_names() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free name could be found in the destination folder",
    )
}

/// Give the finished file `staged` a name in `dest_dir` that nothing has, and return it.
fn place_file(
    staged: &Path,
    dest_dir: &Path,
    name: &str,
    names: &mut NamePicker,
) -> std::io::Result<PathBuf> {
    // A hard link is the one portable way to say "this name, unless it exists": it fails on
    // a name that is taken (a link at that name included), and the file appears whole.
    for _ in 0..PLACE_ATTEMPTS {
        let candidate = names.file(dest_dir, name);
        match std::fs::hard_link(staged, &candidate) {
            Ok(()) => {
                let _ = std::fs::remove_file(staged);
                return Ok(candidate);
            }
            Err(err) if taken(&err) => continue,
            // No hard links on this file system (FAT, exFAT, some network shares).
            Err(_) => break,
        }
    }
    // Without them: claim the name with an empty file that only this call can have created,
    // then rename over that. The rename replaces nothing but the claim.
    for _ in 0..PLACE_ATTEMPTS {
        let candidate = names.file(dest_dir, name);
        let claim = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate);
        match claim {
            Ok(_) => {
                return match std::fs::rename(staged, &candidate) {
                    Ok(()) => Ok(candidate),
                    Err(err) => {
                        let _ = std::fs::remove_file(&candidate);
                        Err(err)
                    }
                };
            }
            Err(err) if taken(&err) => continue,
            Err(err) => return Err(err),
        }
    }
    Err(out_of_names())
}

/// Give the finished folder `staged` a name in `dest_dir` that nothing has, and return it.
/// A received folder never merges into one that is already there.
fn place_dir(
    staged: &Path,
    dest_dir: &Path,
    name: &str,
    names: &mut NamePicker,
) -> std::io::Result<PathBuf> {
    for _ in 0..PLACE_ATTEMPTS {
        let candidate = names.dir(dest_dir, name);
        // Claimed first, so that the only folder a rename can ever replace is this empty
        // one. A rename onto an existing empty folder succeeds on Unix, and that folder
        // could otherwise be the user's.
        match std::fs::create_dir(&candidate) {
            Ok(()) => {}
            Err(err) if taken(&err) => continue,
            Err(err) => return Err(err),
        }
        let first = match std::fs::rename(staged, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) => err,
        };
        // Where a rename cannot replace even an empty folder (Windows on some file systems),
        // give the claim up and move without one. Such a rename fails on any existing
        // target, so if something takes the name in between, the next name is tried.
        let _ = std::fs::remove_dir(&candidate);
        match std::fs::rename(staged, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(_) if std::fs::symlink_metadata(&candidate).is_ok() => continue,
            Err(_) => return Err(first),
        }
    }
    Err(out_of_names())
}

/// Where the entries of a share go inside the staging folder.
struct Layout {
    root: PathBuf,
    /// The local folder for each of the sender's folders, by the sender's own spelling of
    /// its path. Two of the sender's folders are never merged into one because their names
    /// come out the same here (`Docs` and `docs` on a file system that ignores case, `a?`
    /// and `a*` on Windows), and all files of one folder end up together.
    dirs: HashMap<String, PathBuf>,
    /// The sender chooses the names, and a share of a hundred thousand entries with one name
    /// must not cost a hundred thousand looks at the disk for each of them.
    names: NamePicker,
}

impl Layout {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            dirs: HashMap::new(),
            names: NamePicker::new(),
        }
    }

    fn components(name: &str) -> Result<Vec<&str>, NetError> {
        // The reason only: the name itself is the other side's text and ends up in logs.
        relative_components(name)
            .map_err(|err| NetError::InvalidPath(format!("rejected unsafe relative path: {err}")))
    }

    fn dir_for(&mut self, folders: &[&str]) -> Result<PathBuf, NetError> {
        let mut local = self.root.clone();
        let mut key = String::new();
        for folder in folders {
            key.push('/');
            key.push_str(folder);
            local = match self.dirs.get(&key) {
                Some(known) => known.clone(),
                None => {
                    let made = create_new_dir(&local, folder, &mut self.names)
                        .map_err(NetError::Export)?;
                    self.dirs.insert(key.clone(), made.clone());
                    made
                }
            };
        }
        Ok(local)
    }

    /// A path for the file `name`, in its folder (created if this is its first file), that
    /// no earlier entry of the share has: asked of the file system, which is the only one
    /// who knows whether it tells `README` from `Readme`.
    fn place_file(&mut self, name: &str) -> Result<PathBuf, NetError> {
        let components = Self::components(name)?;
        let (file, folders) = components
            .split_last()
            .expect("relative_components never returns an empty list");
        let dir = self.dir_for(folders)?;
        Ok(self.names.file(&dir, file))
    }

    fn place_dir(&mut self, name: &str) -> Result<PathBuf, NetError> {
        let components = Self::components(name)?;
        self.dir_for(&components)
    }
}

fn create_new_dir(parent: &Path, name: &str, names: &mut NamePicker) -> std::io::Result<PathBuf> {
    for _ in 0..PLACE_ATTEMPTS {
        let candidate = names.dir(parent, name);
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if taken(&err) => continue,
            Err(err) => return Err(err),
        }
    }
    Err(out_of_names())
}

/// Let whoever may read the file also execute it.
#[cfg(unix)]
fn mark_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode();
    std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(mode | ((mode & 0o444) >> 2)),
    )
}

#[cfg(not(unix))]
fn mark_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_file_is_placed_under_a_new_name_and_nothing_is_replaced() {
        let dest = tempdir().unwrap();
        std::fs::write(dest.path().join("notes.txt"), b"my precious local notes").unwrap();
        std::fs::create_dir(dest.path().join("notes (2).txt")).unwrap();

        let staging = Staging::create(dest.path()).unwrap();
        let staged = staging.path().join("notes.txt");
        std::fs::write(&staged, b"remote content").unwrap();
        let placed = place_file(&staged, dest.path(), "notes.txt", &mut NamePicker::new()).unwrap();

        assert_eq!(placed, dest.path().join("notes (3).txt"));
        assert_eq!(std::fs::read(&placed).unwrap(), b"remote content");
        assert_eq!(
            std::fs::read(dest.path().join("notes.txt")).unwrap(),
            b"my precious local notes"
        );
        assert!(!staged.exists(), "the staged copy is gone");
        drop(staging);
        assert_eq!(
            names_in(dest.path()),
            ["notes (2).txt", "notes (3).txt", "notes.txt"]
        );
    }

    #[test]
    fn a_folder_is_placed_next_to_an_existing_one_never_into_it() {
        let dest = tempdir().unwrap();
        std::fs::create_dir(dest.path().join("photos")).unwrap();
        std::fs::write(dest.path().join("photos/mine.jpg"), b"mine").unwrap();
        // An empty folder of the user's is still the user's.
        std::fs::create_dir(dest.path().join("photos (2)")).unwrap();

        let staging = Staging::create(dest.path()).unwrap();
        let staged = staging.path().join("photos");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("theirs.jpg"), b"theirs").unwrap();
        let placed = place_dir(&staged, dest.path(), "photos", &mut NamePicker::new()).unwrap();

        assert_eq!(placed, dest.path().join("photos (3)"));
        assert_eq!(names_in(&placed), ["theirs.jpg"]);
        assert_eq!(names_in(&dest.path().join("photos")), ["mine.jpg"]);
        assert!(names_in(&dest.path().join("photos (2)")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_final_name_is_not_written_through() {
        let dest = tempdir().unwrap();
        let elsewhere = tempdir().unwrap();
        let victim = elsewhere.path().join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();
        std::os::unix::fs::symlink(&victim, dest.path().join("report.txt")).unwrap();
        // A dangling one would have the file created wherever it points.
        std::os::unix::fs::symlink(
            elsewhere.path().join("created-here.txt"),
            dest.path().join("report (2).txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), dest.path().join("folder")).unwrap();

        let staging = Staging::create(dest.path()).unwrap();
        std::fs::write(staging.path().join("report.txt"), b"received").unwrap();
        std::fs::create_dir(staging.path().join("folder")).unwrap();
        std::fs::write(staging.path().join("folder/inner.txt"), b"received").unwrap();
        let published = staging.publish(dest.path()).unwrap();

        assert_eq!(
            published[std::ffi::OsStr::new("report.txt")],
            dest.path().join("report (3).txt")
        );
        assert_eq!(
            published[std::ffi::OsStr::new("folder")],
            dest.path().join("folder (2)")
        );
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert_eq!(names_in(elsewhere.path()), ["victim.txt"]);
    }

    #[test]
    fn a_dropped_staging_folder_takes_its_contents_with_it() {
        let dest = tempdir().unwrap();
        let staging = Staging::create(dest.path()).unwrap();
        std::fs::create_dir(staging.path().join("partial")).unwrap();
        std::fs::write(staging.path().join("partial/half.bin"), b"half").unwrap();
        assert_eq!(names_in(dest.path()).len(), 1);
        drop(staging);
        assert!(names_in(dest.path()).is_empty());
    }

    /// Files of one sender folder stay together, and two sender folders stay apart even
    /// when this machine would give them the same name.
    #[test]
    fn the_layout_keeps_folders_apart_and_names_unique() {
        let dir = tempdir().unwrap();
        let mut layout = Layout::new(dir.path());
        let mut put = |name: &str| {
            let path = layout.place_file(name).unwrap();
            std::fs::write(&path, name).unwrap();
            path.strip_prefix(dir.path())
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        };

        assert_eq!(put("proj/a.txt"), "proj/a.txt");
        assert_eq!(put("proj/sub/b.txt"), "proj/sub/b.txt");
        assert_eq!(put("proj/c.txt"), "proj/c.txt");
        // The same name twice, as a sender from before same-named selections were told
        // apart would send it.
        assert_eq!(put("proj/a.txt"), "proj/a (2).txt");
        assert_eq!(put("report.pdf"), "report.pdf");
        assert_eq!(put("report.pdf"), "report (2).pdf");
        // A file and a folder with one name.
        assert_eq!(put("report.pdf/inner.txt"), "report.pdf (2)/inner.txt");
        assert_eq!(put("report.pdf/second.txt"), "report.pdf (2)/second.txt");

        // Differing only in case: one name or two is the file system's call.
        let case_blind = dir.path().join("PROJ").exists();
        let upper = put("PROJ/a.txt");
        if case_blind {
            assert_eq!(upper, "PROJ (2)/a.txt");
        } else {
            assert_eq!(upper, "PROJ/a.txt");
        }
        // Either way the second file of that folder joins the first.
        assert_eq!(
            Path::new(&put("PROJ/z.txt")).parent(),
            Path::new(&upper).parent()
        );
    }

    #[test]
    fn the_layout_refuses_paths_that_leave_the_folder() {
        let dir = tempdir().unwrap();
        let mut layout = Layout::new(dir.path());
        for hostile in [
            "../escape.txt",
            "a/../../escape.txt",
            "/etc/passwd",
            "",
            "a/..",
        ] {
            assert!(
                matches!(layout.place_file(hostile), Err(NetError::InvalidPath(_))),
                "{hostile:?}"
            );
            assert!(matches!(
                layout.place_dir(hostile),
                Err(NetError::InvalidPath(_))
            ));
        }
        assert!(names_in(dir.path()).is_empty());
    }

    #[test]
    fn publishing_is_all_or_nothing() {
        let dest = tempdir().unwrap();
        let staging = Staging::create(dest.path()).unwrap();
        std::fs::write(staging.path().join("a.txt"), b"a").unwrap();
        std::fs::write(staging.path().join("b.txt"), b"b").unwrap();
        let published = staging.publish(dest.path()).unwrap();
        assert_eq!(published.len(), 2);
        drop(staging);
        assert_eq!(names_in(dest.path()), ["a.txt", "b.txt"]);

        // The destination vanishes under the second download: nothing of it stays behind.
        let gone = dest.path().join("gone");
        std::fs::create_dir(&gone).unwrap();
        let staging = Staging::create(dest.path()).unwrap();
        std::fs::write(staging.path().join("c.txt"), b"c").unwrap();
        std::fs::remove_dir(&gone).unwrap();
        assert!(staging.publish(&gone).is_err());
        drop(staging);
        assert_eq!(names_in(dest.path()), ["a.txt", "b.txt"]);
    }
}
