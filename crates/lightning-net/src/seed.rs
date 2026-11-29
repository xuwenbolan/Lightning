//! Putting files into the blob store as a share, and keeping them there exactly as long as
//! the share lives.
//!
//! The store deletes whatever nothing holds (`BLOB_GC_INTERVAL` in `node.rs`). A share holds
//! its content with one named tag, `share-<share id>`, set by [`P2pNode::seed_share`] and
//! removed by [`P2pNode::release_share_content`]. Tags are per share, never per content: two
//! shares of the same files have two tags on the same data, and ending one leaves the other
//! whole. Nothing here ever deletes data by hash.

use crate::error::NetError;
use crate::manifest::{ShareManifest, MANIFEST_NAME};
use crate::node::P2pNode;
use crate::progress::{ProgressSink, ProgressStage};
use futures::{Stream, StreamExt};
use iroh::EndpointAddr;
use iroh_blobs::{
    api::{blobs::AddProgressItem, TempTag},
    format::collection::Collection,
    ticket::BlobTicket,
    Hash, HashAndFormat,
};
use lightning_proto::{CompactShareTicket, LightningTicket};
use lightning_storage::safe_path::{numbered_name, relative_components};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::AsyncRead;
use tokio_util::io::ReaderStream;
use tracing::debug;
use uuid::Uuid;
use walkdir::WalkDir;

const SHARE_TAG_PREFIX: &str = "share-";

fn share_tag(share_id: Uuid) -> String {
    format!("{SHARE_TAG_PREFIX}{share_id}")
}

fn store_error(err: impl std::fmt::Display) -> NetError {
    NetError::Iroh(format!("blob store: {err}"))
}

#[derive(Debug, Clone)]
pub struct SeededContent {
    pub blob_ticket: String,
    pub hash: String,
    pub name: String,
    pub total_bytes: u64,
    pub file_count: u32,
    pub is_dir: bool,
    /// The share this content is kept for. The content stays in the blob store until
    /// [`P2pNode::release_share_content`] is called with this id, so it has to be the id of
    /// the share record that goes with it.
    pub share_id: Uuid,
    /// What was found in the selection and is not part of the share.
    pub skipped: SkippedEntries,
    /// This node's address when the content was seeded, which is what `blob_ticket` holds.
    sender: EndpointAddr,
    /// `hash`, as the link needs it.
    root: Hash,
}

impl SeededContent {
    /// The link to hand out for this content: names the sender by its node id and relay,
    /// never by its IP addresses (see `lightning_proto::share_link`).
    pub fn link(&self, requires_password: bool) -> LightningTicket {
        LightningTicket::P2pCompact(CompactShareTicket {
            share_id: self.share_id,
            node_id: *self.sender.id.as_bytes(),
            root_hash: *self.root.as_bytes(),
            relay_url: self.sender.relay_urls().next().map(|url| url.to_string()),
            is_dir: self.is_dir,
            requires_password,
        })
    }
}

/// One file to seed that is not a path: an open byte stream, such as an Android
/// `content://` document behind a descriptor, a picture on the clipboard, a file being
/// generated.
pub struct SeedStream {
    /// The entry's name in the share, `/`-separated (`photo.jpg`, `album/photo.jpg`).
    pub name: String,
    pub reader: Box<dyn AsyncRead + Send + Unpin + 'static>,
    /// How many bytes the reader will give, when the caller knows: it is the total that
    /// progress is reported against. Nothing else relies on it.
    pub size_hint: Option<u64>,
}

impl std::fmt::Debug for SeedStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeedStream")
            .field("size_hint", &self.size_hint)
            .finish_non_exhaustive()
    }
}

/// Entries of a selected folder that are not sent. Never silently: the counts are there for
/// the sender's UI to show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SkippedEntries {
    /// Symbolic links that are not followed: to a folder, to anything outside the selected
    /// folder, or to nothing.
    pub symlinks: u32,
    /// Files and folders that could not be read.
    pub unreadable: u32,
    /// Sockets, pipes and devices.
    pub special: u32,
}

impl SkippedEntries {
    pub fn total(&self) -> u32 {
        self.symlinks + self.unreadable + self.special
    }
}

/// How a seeded share is described, as opposed to what is in it.
struct SeedDisplay {
    name: String,
    is_dir: bool,
    total_bytes: u64,
    skipped: SkippedEntries,
}

/// Run one import into the store to its end and return the pin on what it imported.
/// `progress` is told the copy and hash offsets as they come.
async fn import(
    items: impl Stream<Item = AddProgressItem> + Unpin,
    mut progress: impl FnMut(u64, u64),
) -> Result<TempTag, NetError> {
    let mut items = items;
    let (mut copied, mut hashed) = (0, 0);
    while let Some(item) = items.next().await {
        match item {
            AddProgressItem::CopyProgress(offset) => copied = offset,
            AddProgressItem::CopyDone => copied = u64::MAX,
            // Hashing starts once the copy is done, or right away when the file was cloned.
            AddProgressItem::OutboardProgress(offset) => {
                copied = u64::MAX;
                hashed = offset;
            }
            AddProgressItem::Size(_) => {}
            AddProgressItem::Done(pin) => {
                // Not every store reports both passes; done is done.
                progress(u64::MAX, u64::MAX);
                return Ok(pin);
            }
            // The selected file went away or could not be read, or the store's disk is full:
            // either way an I/O error with the reason, which is what the user can act on.
            AddProgressItem::Error(err) => return Err(NetError::Io(err)),
        }
        progress(copied, hashed);
    }
    Err(NetError::Iroh("the import ended without a result".into()))
}

/// Full entry names for streams, each one different (case-insensitively, like
/// [`TopNames`]), the manifest's name never among them.
struct EntryNames(HashSet<String>);

impl EntryNames {
    fn new() -> Self {
        Self(HashSet::from([MANIFEST_NAME.to_lowercase()]))
    }

    fn assign(&mut self, name: &str) -> String {
        let (folder, file) = match name.rsplit_once('/') {
            Some((folder, file)) => (Some(folder), file),
            None => (None, name),
        };
        let mut candidate = name.to_owned();
        let mut n = 1;
        while !self.0.insert(candidate.to_lowercase()) {
            n += 1;
            let numbered = numbered_name(file, n, false);
            candidate = match folder {
                Some(folder) => format!("{folder}/{numbered}"),
                None => numbered,
            };
        }
        candidate
    }
}

/// What a share will consist of, worked out before anything is imported.
#[derive(Debug, Default)]
struct SeedPlan {
    /// Collection name and the file whose content goes under it, in collection order.
    files: Vec<(String, PathBuf)>,
    empty_dirs: Vec<String>,
    executable: Vec<String>,
    total_bytes: u64,
    skipped: SkippedEntries,
}

/// The names of the selected items as the share will carry them, each one different.
///
/// Two selections can have the same base name (`q1/report.pdf` and `q2/report.pdf`). Under
/// one name the receiver would get one file and both sides would count two.
struct TopNames(HashSet<String>);

impl TopNames {
    fn new() -> Self {
        // A selected file with the manifest's name would be taken for the manifest.
        Self(HashSet::from([MANIFEST_NAME.to_lowercase()]))
    }

    fn assign(&mut self, name: &str, is_dir: bool) -> String {
        let mut candidate = name.to_owned();
        let mut n = 1;
        // Compared without case: the receiver's file system may not tell `Report.pdf` from
        // `report.pdf`.
        while !self.0.insert(candidate.to_lowercase()) {
            n += 1;
            candidate = numbered_name(name, n, is_dir);
        }
        candidate
    }
}

impl P2pNode {
    /// [`seed_share`](Self::seed_share) under a new share id, returned in
    /// [`SeededContent::share_id`].
    pub async fn seed_paths(&self, paths: &[PathBuf]) -> Result<SeededContent, NetError> {
        self.seed_share(Uuid::new_v4(), paths).await
    }

    /// Seed one or more files/directories into `iroh-blobs` as a verifiable Collection, kept
    /// in the store for share `share_id` until [`release_share_content`](Self::release_share_content).
    /// Preserves directory hierarchy without creating duplicate ZIP files.
    ///
    /// What a selected folder contributes:
    /// - every regular file, under its path in the folder;
    /// - folders with nothing in them, and which files are executable, in a manifest entry
    ///   (see `manifest.rs`);
    /// - a symbolic link to a file inside the same selected folder, as a copy of that file.
    ///   Any other link is left out and counted in [`SeededContent::skipped`]: following it
    ///   would send files the user did not select (a project folder with a link to `~/.ssh`),
    ///   or the same tree again and again;
    /// - nothing for what cannot be read or is not a file (also counted).
    pub async fn seed_share(
        &self,
        share_id: Uuid,
        paths: &[PathBuf],
    ) -> Result<SeededContent, NetError> {
        self.seed_share_with(share_id, paths, &ProgressSink::none())
            .await
    }

    /// [`seed_share`](Self::seed_share), reporting how much of the selection has been read
    /// and hashed. Dropping the future stops the import; what it had imported is held by
    /// nothing and leaves the store at its next collection.
    pub async fn seed_share_with(
        &self,
        share_id: Uuid,
        paths: &[PathBuf],
        progress: &ProgressSink,
    ) -> Result<SeededContent, NetError> {
        if paths.is_empty() {
            return Err(NetError::InvalidPath("no paths provided".into()));
        }

        let mut is_dir = paths.len() > 1;
        let display_name = if paths.len() == 1 {
            paths[0]
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "share".into())
        } else {
            format!("{} items", paths.len())
        };

        let mut plan = SeedPlan::default();
        let mut top_names = TopNames::new();
        for raw_path in paths {
            let abs = std::path::absolute(raw_path)?;
            // Follows a link: the user selected this very path.
            let meta = tokio::fs::metadata(&abs).await?;
            let base = abs
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "item".into());
            let root_name = top_names.assign(&base, meta.is_dir());

            if meta.is_file() {
                if is_executable(&meta) {
                    plan.executable.push(root_name.clone());
                }
                plan.total_bytes += meta.len();
                plan.files.push((root_name, abs));
            } else if meta.is_dir() {
                is_dir = true;
                // Walking a large tree is a lot of blocking file-system calls.
                plan = tokio::task::spawn_blocking(move || {
                    plan_dir(&abs, &root_name, &mut plan);
                    plan
                })
                .await
                .map_err(|err| NetError::Other(err.into()))?;
            } else {
                return Err(NetError::InvalidPath(
                    "only files and folders can be shared".into(),
                ));
            }
        }

        progress.update(|p| {
            p.stage = ProgressStage::Preparing;
            p.total_bytes = plan.total_bytes;
            p.bytes_done = 0;
        });
        // Temporary pins: they keep each blob out of the garbage collector's reach until the
        // share's own tag covers the whole collection, and no longer.
        let mut pins: Vec<TempTag> = Vec::with_capacity(plan.files.len() + 1);
        let mut entries: Vec<(String, Hash)> = Vec::with_capacity(plan.files.len() + 1);
        let mut done = 0;
        for (name, path) in plan.files {
            let size = tokio::fs::metadata(&path)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            let added = self.store.blobs().add_path(&path).stream().await;
            let pin = import(added, |copied, hashed| {
                // Two passes over each file (copy, then hash) count as one read of it.
                let file_done = (copied.min(size) + hashed.min(size)) / 2;
                progress.update(|p| p.bytes_done = (done + file_done).min(plan.total_bytes));
            })
            .await?;
            done += size;
            entries.push((name, pin.hash()));
            pins.push(pin);
        }

        let described = SeedDisplay {
            name: display_name,
            is_dir,
            total_bytes: plan.total_bytes,
            skipped: plan.skipped,
        };
        self.finish_share(
            share_id,
            entries,
            pins,
            plan.empty_dirs,
            plan.executable,
            described,
        )
        .await
    }

    /// Seed open byte streams as one share, kept for share `share_id` like
    /// [`seed_share`](Self::seed_share). Each stream is hashed as it is read into the store:
    /// one copy of the data on this device, inside the store, and no temporary file. Names
    /// that leave the share (`..`, absolute) are refused; names that repeat get a number.
    pub async fn seed_streams(
        &self,
        share_id: Uuid,
        display_name: String,
        sources: Vec<SeedStream>,
        progress: &ProgressSink,
    ) -> Result<SeededContent, NetError> {
        if sources.is_empty() {
            return Err(NetError::InvalidPath("nothing to share".into()));
        }
        let mut names = EntryNames::new();
        let mut planned = Vec::with_capacity(sources.len());
        for source in sources {
            let parts = relative_components(&source.name)
                .map_err(|err| NetError::InvalidPath(format!("unusable entry name: {err}")))?;
            planned.push((names.assign(&parts.join("/")), source));
        }
        let is_dir = planned.len() > 1 || planned.iter().any(|(name, _)| name.contains('/'));
        let total: u64 = planned.iter().filter_map(|(_, s)| s.size_hint).sum();
        progress.update(|p| {
            p.stage = ProgressStage::Preparing;
            p.total_bytes = total;
            p.bytes_done = 0;
        });

        let mut pins: Vec<TempTag> = Vec::with_capacity(planned.len());
        let mut entries: Vec<(String, Hash)> = Vec::with_capacity(planned.len());
        let read = Arc::new(AtomicU64::new(0));
        for (name, source) in planned {
            let counter = read.clone();
            let bytes = ReaderStream::with_capacity(source.reader, 256 * 1024).map(move |chunk| {
                if let Ok(chunk) = &chunk {
                    counter.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                }
                chunk
            });
            let added = self.store.blobs().add_stream(bytes).await.stream().await;
            let pin = import(added, |_, _| {
                let so_far = read.load(Ordering::Relaxed);
                progress.update(|p| {
                    p.bytes_done = so_far;
                    p.total_bytes = p.total_bytes.max(so_far);
                });
            })
            .await?;
            entries.push((name, pin.hash()));
            pins.push(pin);
        }
        let total_bytes = read.load(Ordering::Relaxed);
        let described = SeedDisplay {
            name: display_name,
            is_dir,
            total_bytes,
            skipped: SkippedEntries::default(),
        };
        self.finish_share(share_id, entries, pins, Vec::new(), Vec::new(), described)
            .await
    }

    /// Store the collection of `entries` (and a manifest when one is needed) under the
    /// share's tag, then let go of the per-file pins.
    async fn finish_share(
        &self,
        share_id: Uuid,
        mut entries: Vec<(String, Hash)>,
        mut pins: Vec<TempTag>,
        empty_dirs: Vec<String>,
        executable: Vec<String>,
        described: SeedDisplay,
    ) -> Result<SeededContent, NetError> {
        let file_count = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let manifest = ShareManifest::new(empty_dirs, executable);
        if !manifest.is_empty() {
            let pin = self
                .store
                .blobs()
                .add_bytes(manifest.encode())
                .temp_tag()
                .await
                .map_err(store_error)?;
            // Last, where a receiver looks for it.
            entries.push((MANIFEST_NAME.to_owned(), pin.hash()));
            pins.push(pin);
        }

        if entries.is_empty() {
            return Err(NetError::InvalidPath(
                "target directory contains no files".into(),
            ));
        }

        let collection = Collection::from_iter(entries);
        let root = collection
            .store(&self.store)
            .await
            .map_err(|e| NetError::Iroh(format!("failed to store collection: {e}")))?;
        self.store
            .tags()
            .set(share_tag(share_id), root.hash_and_format())
            .await
            .map_err(|e| NetError::Iroh(format!("failed to pin the share's content: {e}")))?;
        drop(pins);

        let sender = self.ticket_addr().await;
        let ticket = BlobTicket::new(sender.clone(), root.hash(), root.format());
        let hash = root.hash().to_string();

        // No hash here: with this node's id and a share id it is a working ticket, and the
        // log file is something users hand to other people.
        debug!(
            file_count,
            total_bytes = described.total_bytes,
            "seeded collection ready"
        );

        Ok(SeededContent {
            blob_ticket: ticket.to_string(),
            hash,
            name: described.name,
            total_bytes: described.total_bytes,
            file_count,
            is_dir: described.is_dir,
            share_id,
            skipped: described.skipped,
            sender,
            root: root.hash(),
        })
    }

    /// A v2 link to a share this node seeds, with all of this node's current addresses in
    /// it: what goes to a trusted device in an offer, where the addresses save it a lookup
    /// and no one else sees them, and what a 0.1.0 receiver can read.
    pub async fn offer_link(
        &self,
        share_id: Uuid,
        root_hash: &str,
        name: String,
        is_dir: bool,
        requires_password: bool,
    ) -> Result<LightningTicket, NetError> {
        let hash: Hash = root_hash
            .parse()
            .map_err(|_| NetError::InvalidTicket("not a content hash".into()))?;
        let ticket = BlobTicket::new(
            self.ticket_addr().await,
            hash,
            iroh_blobs::BlobFormat::HashSeq,
        );
        Ok(LightningTicket::P2p {
            share_id,
            blob_ticket: ticket.to_string(),
            name,
            is_dir,
            requires_password,
        })
    }

    /// Stop keeping the content of share `share_id`. Whatever no other share (or running
    /// download) still holds is deleted from the store at its next garbage collection.
    /// Returns whether there was anything to release.
    pub async fn release_share_content(&self, share_id: Uuid) -> Result<bool, NetError> {
        let removed = self
            .store
            .tags()
            .delete(share_tag(share_id))
            .await
            .map_err(store_error)?;
        Ok(removed > 0)
    }

    /// The shares whose content the store is keeping.
    pub async fn pinned_share_ids(&self) -> Result<Vec<Uuid>, NetError> {
        let mut tags = self
            .store
            .tags()
            .list_prefix(SHARE_TAG_PREFIX)
            .await
            .map_err(store_error)?;
        let mut ids = Vec::new();
        while let Some(tag) = tags.next().await {
            let tag = tag.map_err(store_error)?;
            let id = std::str::from_utf8(tag.name.as_ref())
                .ok()
                .and_then(|name| name.strip_prefix(SHARE_TAG_PREFIX))
                .and_then(|id| id.parse::<Uuid>().ok());
            ids.extend(id);
        }
        Ok(ids)
    }

    /// Make the store keep the content of exactly these shares (id and root hash) and of
    /// nothing else. Returns how many other holds were dropped.
    ///
    /// For startup, before anything else uses the store: a hold that no live share accounts
    /// for is left over (a share that ended while the app was not running, a crash between
    /// seeding and recording the share), and a store written by 0.1.0 has nothing but such
    /// leftovers, since that version pinned every file it ever imported under a generated
    /// name and never unpinned one. The shares to keep get their tags first, so there is no
    /// moment at which their content is unprotected.
    pub async fn retain_share_content(&self, live: &[(Uuid, String)]) -> Result<usize, NetError> {
        let tags = self.store.tags();
        let mut keep: HashSet<Vec<u8>> = HashSet::new();
        for (share_id, hash) in live {
            let Ok(hash) = hash.parse::<Hash>() else {
                continue;
            };
            let name = share_tag(*share_id);
            tags.set(&name, HashAndFormat::hash_seq(hash))
                .await
                .map_err(store_error)?;
            keep.insert(name.into_bytes());
        }

        let mut stale = Vec::new();
        {
            let mut all = tags.list().await.map_err(store_error)?;
            while let Some(tag) = all.next().await {
                let name = tag.map_err(store_error)?.name;
                if !keep.contains(name.as_ref()) {
                    stale.push(name);
                }
            }
        }
        for name in &stale {
            tags.delete(name).await.map_err(store_error)?;
        }
        Ok(stale.len())
    }
}

/// Add the contents of the selected folder `root` to `plan`, under `root_name`.
fn plan_dir(root: &Path, root_name: &str, plan: &mut SeedPlan) {
    // What the folder's links are measured against. Without it no link can be shown to stay
    // inside, so none is followed.
    let canonical_root = std::fs::canonicalize(root).ok();
    let first_file = plan.files.len();
    let mut dirs: Vec<String> = Vec::new();

    // Sorted, so the same folder always makes the same collection, whatever order the file
    // system lists it in.
    for entry in WalkDir::new(root).follow_links(false).sort_by_file_name() {
        let Ok(entry) = entry else {
            plan.skipped.unreadable += 1;
            continue;
        };
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel = path_to_slash(rel);
        let name = if rel.is_empty() {
            root_name.to_owned()
        } else {
            format!("{root_name}/{rel}")
        };

        let file_type = entry.file_type();
        if file_type.is_dir() {
            dirs.push(name);
            continue;
        }
        let source = if file_type.is_symlink() {
            match link_to_file_inside(entry.path(), canonical_root.as_deref()) {
                Some(target) => target,
                None => {
                    plan.skipped.symlinks += 1;
                    continue;
                }
            }
        } else if file_type.is_file() {
            entry.path().to_path_buf()
        } else {
            plan.skipped.special += 1;
            continue;
        };
        // Opened, not just looked at: a file without read permission has metadata too.
        let Ok(meta) = std::fs::File::open(&source).and_then(|file| file.metadata()) else {
            plan.skipped.unreadable += 1;
            continue;
        };
        if is_executable(&meta) {
            plan.executable.push(name.clone());
        }
        plan.total_bytes += meta.len();
        plan.files.push((name, source));
    }

    // A folder needs a manifest entry when nothing else will make the receiver create it:
    // no file below it and no folder below it (the deepest empty folder brings its parents).
    let mut made_anyway: HashSet<&str> = HashSet::new();
    let below = plan.files[first_file..]
        .iter()
        .map(|(name, _)| name.as_str())
        .chain(dirs.iter().map(String::as_str));
    for name in below {
        for (slash, _) in name.match_indices('/') {
            made_anyway.insert(&name[..slash]);
        }
    }
    let empty: Vec<String> = dirs
        .iter()
        .filter(|dir| !made_anyway.contains(dir.as_str()))
        .cloned()
        .collect();
    plan.empty_dirs.extend(empty);
}

/// The file a link points to, if it is a regular file inside `root` (both resolved, so no
/// chain of links and no `..` leads out unnoticed).
fn link_to_file_inside(link: &Path, root: Option<&Path>) -> Option<PathBuf> {
    let root = root?;
    let target = std::fs::canonicalize(link).ok()?;
    (target.starts_with(root) && std::fs::metadata(&target).ok()?.is_file()).then_some(target)
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

fn path_to_slash(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn same_named_selections_get_different_names() {
        let mut names = TopNames::new();
        assert_eq!(names.assign("report.pdf", false), "report.pdf");
        assert_eq!(names.assign("report.pdf", false), "report (2).pdf");
        assert_eq!(names.assign("REPORT.PDF", false), "REPORT (3).PDF");
        assert_eq!(names.assign("photos", true), "photos");
        assert_eq!(names.assign("photos", true), "photos (2)");
        assert_eq!(names.assign("v1.2", true), "v1.2");
        assert_eq!(names.assign("v1.2", true), "v1.2 (2)");
        // A name that an earlier numbering already produced is not handed out twice.
        assert_eq!(names.assign("report (2).pdf", false), "report (2) (2).pdf");
        // The manifest's name is not available to a file.
        assert_ne!(names.assign(MANIFEST_NAME, false), MANIFEST_NAME);
    }

    #[test]
    fn a_folder_plan_lists_files_empty_folders_and_what_it_left_out() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("empty/deeper")).unwrap();
        std::fs::create_dir_all(root.join("only-folders/inner")).unwrap();
        std::fs::write(root.join("src/main.rs"), b"fn main() {}").unwrap();
        std::fs::write(root.join("b.txt"), b"b").unwrap();
        std::fs::write(root.join("a.txt"), b"").unwrap();

        let mut plan = SeedPlan::default();
        plan_dir(&root, "proj", &mut plan);
        let names: Vec<_> = plan.files.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["proj/a.txt", "proj/b.txt", "proj/src/main.rs"]);
        assert_eq!(plan.total_bytes, 13);
        // Only the deepest empty folders: making them makes their parents.
        assert_eq!(
            plan.empty_dirs,
            ["proj/empty/deeper", "proj/only-folders/inner"]
        );
        assert_eq!(plan.skipped, SkippedEntries::default());

        // A folder with nothing at all in it is itself the empty folder.
        let bare = dir.path().join("bare");
        std::fs::create_dir(&bare).unwrap();
        let mut plan = SeedPlan::default();
        plan_dir(&bare, "bare", &mut plan);
        assert!(plan.files.is_empty());
        assert_eq!(plan.empty_dirs, ["bare"]);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_followed_only_to_files_inside_the_selected_folder() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret.key"), b"PRIVATE KEY").unwrap();

        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::write(root.join("lib/libfoo.so.1"), b"library").unwrap();
        symlink("libfoo.so.1", root.join("lib/libfoo.so")).unwrap();
        symlink(outside.join("secret.key"), root.join("id_rsa")).unwrap();
        symlink("../outside/secret.key", root.join("relative-escape")).unwrap();
        symlink(&outside, root.join("outside-dir")).unwrap();
        symlink("lib", root.join("lib-again")).unwrap();
        symlink("nowhere", root.join("dangling")).unwrap();
        // A chain that ends outside is outside, however harmless its first hop looks.
        symlink("id_rsa", root.join("lib/chain")).unwrap();

        let mut plan = SeedPlan::default();
        plan_dir(&root, "proj", &mut plan);
        let names: Vec<_> = plan.files.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["proj/lib/libfoo.so", "proj/lib/libfoo.so.1"]);
        assert_eq!(plan.skipped.symlinks, 6);
        for (_, source) in &plan.files {
            assert_eq!(std::fs::read(source).unwrap(), b"library");
        }
    }

    #[cfg(unix)]
    #[test]
    fn executables_unreadable_files_and_pipes_are_noticed() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().unwrap();
        let root = dir.path().join("tools");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("run.sh"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::write(root.join("notes.txt"), b"notes").unwrap();
        std::fs::write(root.join("locked.txt"), b"locked").unwrap();
        std::fs::set_permissions(
            root.join("locked.txt"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(root.join("agent.sock")).unwrap();

        let mut plan = SeedPlan::default();
        plan_dir(&root, "tools", &mut plan);
        assert_eq!(plan.executable, ["tools/run.sh"]);
        assert_eq!(plan.skipped.special, 1);
        let names: Vec<_> = plan.files.iter().map(|(name, _)| name.as_str()).collect();
        // Root reads everything, permission bits or not.
        if std::fs::File::open(root.join("locked.txt")).is_ok() {
            assert_eq!(plan.skipped.unreadable, 0);
            assert_eq!(names.len(), 3);
        } else {
            assert_eq!(plan.skipped.unreadable, 1);
            assert_eq!(names, ["tools/notes.txt", "tools/run.sh"]);
        }
    }
}
