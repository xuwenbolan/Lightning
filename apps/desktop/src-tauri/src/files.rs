//! Which local files a webview may ask about.
//!
//! Thumbnails, "Show in Finder" and "Open" act on files, and the webview must not be able to
//! point them at an arbitrary path. The only paths it may name are the ones the app itself
//! recorded: where a transfer was saved or read from, what a share was created from, and the
//! file or folder of a direct send (`OutgoingOffer.local_path`) or of a request that was
//! saved (`IncomingOffer.local_path`).
//!
//! The answers are kept in memory, updated from the core's events, so that a list of a hundred
//! thumbnails does not read the transfer and share tables a hundred times while progress
//! writes wait for the same database lock.

use lightning_core::{AppEvent, LightningService};
use lightning_proto::{IncomingOffer, OutgoingOffer, ShareRecord, TransferProgressEvent};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, RwLock},
    time::{Duration, Instant},
};
use tracing::warn;
use uuid::Uuid;

/// An id or path that is not in memory is looked up in the database, but not more often than
/// this: unknown paths are what a misbehaving webview would send in bulk.
const MIN_RELOAD_INTERVAL: Duration = Duration::from_secs(2);

/// `StateDb::list_transfers` binds its limit as an SQLite integer.
const ALL_ROWS: usize = i64::MAX as usize;

#[derive(Default)]
struct Index {
    /// Transfer id to the file or top-level folder it was saved to or read from.
    transfers: HashMap<Uuid, PathBuf>,
    /// Share id to the files and folders it was created from.
    shares: HashMap<Uuid, Vec<PathBuf>>,
    /// Every path named above, plus those of offers. Only ever grows: a path that was recorded once stays
    /// previewable for the session, as the rows that name it are never deleted either.
    paths: HashSet<PathBuf>,
}

impl Index {
    fn add_transfer(&mut self, transfer: &TransferProgressEvent) {
        if let Some(path) = &transfer.local_path {
            self.paths.insert(path.clone());
            self.transfers.insert(transfer.task_id, path.clone());
        }
    }

    fn add_share(&mut self, share: &ShareRecord) {
        let sources: Vec<PathBuf> = share.source_paths.iter().map(PathBuf::from).collect();
        self.paths.extend(sources.iter().cloned());
        self.shares.insert(share.id, sources);
    }

    /// The file of a send or a saved request: previewable, nothing else.
    fn add_offers(&mut self, incoming: &[IncomingOffer], outgoing: &[OutgoingOffer]) {
        let paths = incoming
            .iter()
            .filter_map(|offer| offer.local_path.as_ref())
            .chain(
                outgoing
                    .iter()
                    .filter_map(|offer| offer.local_path.as_ref()),
            );
        self.paths.extend(paths.cloned());
    }

    /// A fresh read of the tables, plus what was known before it. Merged rather than
    /// replaced: an event observed while the tables were being read may be newer than what
    /// the read saw. A record that was deleted meanwhile (pruned, or removed from Activity by
    /// the user) stays known until the next start: its file may then still be previewed.
    fn merged_with(mut self, previous: Index) -> Index {
        self.paths.extend(previous.paths);
        for (id, path) in previous.transfers {
            self.transfers.entry(id).or_insert(path);
        }
        for (id, sources) in previous.shares {
            self.shares.entry(id).or_insert(sources);
        }
        self
    }
}

#[derive(Default)]
pub struct KnownFiles {
    index: RwLock<Index>,
    reloaded_at: Mutex<Option<Instant>>,
}

impl KnownFiles {
    /// Read everything from the database, replacing what is in memory.
    pub fn reload(&self, service: &LightningService) {
        *self.reloaded_at.lock().unwrap() = Some(Instant::now());
        let (transfers, shares) = match (service.list_transfers(ALL_ROWS), service.list_shares()) {
            (Ok(transfers), Ok(shares)) => (transfers, shares),
            (Err(err), _) | (_, Err(err)) => {
                // Keep what is known: forgetting it would break previews of files that are
                // perfectly fine.
                warn!(%err, "could not read the recorded files");
                return;
            }
        };
        let mut index = Index::default();
        for transfer in &transfers {
            index.add_transfer(transfer);
        }
        for share in &shares {
            index.add_share(share);
        }
        match (
            service.list_incoming_offers(),
            service.list_outgoing_offers(),
        ) {
            (Ok(incoming), Ok(outgoing)) => index.add_offers(&incoming, &outgoing),
            // Previews of sends are a nicety; the rest of the index is still right.
            (Err(err), _) | (_, Err(err)) => warn!(%err, "could not read the offers"),
        }
        let mut current = self.index.write().unwrap();
        let previous = std::mem::take(&mut *current);
        *current = index.merged_with(previous);
    }

    /// Keep up with a core event. Called before the event is passed on to the webviews, so a
    /// row never appears in the UI before its file may be previewed.
    pub fn observe(&self, event: &AppEvent) {
        match event {
            AppEvent::TransferProgress(transfer) if transfer.local_path.is_some() => {
                self.index.write().unwrap().add_transfer(transfer);
            }
            AppEvent::ShareUpdated(share) => self.index.write().unwrap().add_share(share),
            AppEvent::OffersUpdated { incoming, outgoing } => {
                self.index.write().unwrap().add_offers(incoming, outgoing);
            }
            _ => {}
        }
    }

    /// Whether `path` is named by a recorded transfer or share (exact match).
    pub fn contains(&self, service: &LightningService, path: &Path) -> bool {
        self.lookup(service, |index| index.paths.contains(path).then_some(()))
            .is_some()
    }

    /// Where the transfer `id` lives on this machine, if it recorded a place.
    pub fn transfer_path(&self, service: &LightningService, id: Uuid) -> Option<PathBuf> {
        self.lookup(service, |index| index.transfers.get(&id).cloned())
    }

    /// What the share `id` was created from.
    pub fn share_sources(&self, service: &LightningService, id: Uuid) -> Option<Vec<PathBuf>> {
        self.lookup(service, |index| index.shares.get(&id).cloned())
    }

    /// Answer from memory; on a miss, from the database once (a row written without an event,
    /// or events that were dropped), unless that was done a moment ago.
    fn lookup<T>(
        &self,
        service: &LightningService,
        find: impl Fn(&Index) -> Option<T>,
    ) -> Option<T> {
        if let Some(found) = find(&self.index.read().unwrap()) {
            return Some(found);
        }
        if !self.reload_is_due(Instant::now()) {
            return None;
        }
        self.reload(service);
        find(&self.index.read().unwrap())
    }

    fn reload_is_due(&self, now: Instant) -> bool {
        self.reloaded_at
            .lock()
            .unwrap()
            .is_none_or(|at| now.duration_since(at) >= MIN_RELOAD_INTERVAL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lightning_proto::{
        ChannelKind, OutgoingState, PairKind, ShareControlScope, ShareMode, ShareOrigin,
        SharePolicy, ShareStatus, TransferDirection, TransferState,
    };

    fn transfer(id: Uuid, local_path: Option<&str>) -> TransferProgressEvent {
        TransferProgressEvent {
            task_id: id,
            direction: TransferDirection::Receive,
            name: "a.txt".into(),
            bytes_done: 1,
            total_bytes: 1,
            speed_bps: 0,
            channel: ChannelKind::LanDirect,
            rtt_ms: None,
            state: TransferState::Completed,
            error: None,
            error_code: None,
            updated_at: Utc::now(),
            local_path: local_path.map(PathBuf::from),
            peer: None,
            phase: None,
            offer_id: None,
            via_proxy: None,
        }
    }

    fn share(id: Uuid, sources: &[&str]) -> ShareRecord {
        ShareRecord {
            id,
            mode: ShareMode::P2pSeeding,
            control_scope: ShareControlScope::LightningEnforced,
            name: "share".into(),
            source_paths: sources.iter().map(|s| s.to_string()).collect(),
            total_bytes: 1,
            file_count: 1,
            policy: SharePolicy::default(),
            downloads: 0,
            status: ShareStatus::Active,
            share_uri: "lightning://v2/x".into(),
            blob_hash: None,
            remote_path: None,
            encryption: None,
            created_at: Utc::now(),
            origin: ShareOrigin::Link,
            audience_node_id: None,
            skipped_entries: 0,
            storage_id: None,
            cloud: None,
        }
    }

    fn outgoing(local_path: Option<&str>) -> OutgoingOffer {
        let now = Utc::now();
        OutgoingOffer {
            id: Uuid::new_v4(),
            share_id: Uuid::new_v4(),
            peer_kind: PairKind::Device,
            peer_id: Uuid::new_v4(),
            node_id: "node".into(),
            peer_name: "Mac".into(),
            name: "photo.jpg".into(),
            total_bytes: 1,
            file_count: 1,
            local_path: local_path.map(PathBuf::from),
            state: OutgoingState::Waiting,
            attempts: 0,
            next_attempt_at: None,
            error_code: None,
            created_at: now,
            updated_at: now,
            expires_at: now,
        }
    }

    #[test]
    fn the_file_of_a_send_can_be_previewed() {
        let known = KnownFiles::default();
        known.observe(&AppEvent::OffersUpdated {
            incoming: vec![],
            outgoing: vec![outgoing(Some("/pics/photo.jpg")), outgoing(None)],
        });
        let index = known.index.read().unwrap();
        assert!(index.paths.contains(Path::new("/pics/photo.jpg")));
        // Previewable only: no transfer or share is made up for it.
        assert!(index.transfers.is_empty() && index.shares.is_empty());
    }

    #[test]
    fn events_make_their_files_known() {
        let known = KnownFiles::default();
        let (task, shared) = (Uuid::new_v4(), Uuid::new_v4());

        // A running transfer has no place yet and makes nothing known.
        known.observe(&AppEvent::TransferProgress(transfer(task, None)));
        assert!(known.index.read().unwrap().transfers.is_empty());

        known.observe(&AppEvent::TransferProgress(transfer(
            task,
            Some("/dl/a.txt"),
        )));
        known.observe(&AppEvent::ShareUpdated(share(
            shared,
            &["/docs/b.pdf", "/docs/c"],
        )));

        let index = known.index.read().unwrap();
        assert_eq!(index.transfers[&task], PathBuf::from("/dl/a.txt"));
        assert_eq!(
            index.shares[&shared],
            [PathBuf::from("/docs/b.pdf"), PathBuf::from("/docs/c")]
        );
        for path in ["/dl/a.txt", "/docs/b.pdf", "/docs/c"] {
            assert!(index.paths.contains(Path::new(path)));
        }
        // Exact matches only: neither a parent nor a child of a recorded path.
        assert!(!index.paths.contains(Path::new("/docs")));
        assert!(!index.paths.contains(Path::new("/docs/c/inner.txt")));
    }

    #[test]
    fn a_reload_keeps_what_an_event_added_meanwhile() {
        let (seen_by_read, seen_by_event) = (Uuid::new_v4(), Uuid::new_v4());
        let mut fresh = Index::default();
        fresh.add_transfer(&transfer(seen_by_read, Some("/dl/new-name.txt")));
        let mut previous = Index::default();
        previous.add_transfer(&transfer(seen_by_read, Some("/dl/old-name.txt")));
        previous.add_transfer(&transfer(seen_by_event, Some("/dl/b.txt")));

        let merged = fresh.merged_with(previous);
        // The table read wins for what it saw...
        assert_eq!(
            merged.transfers[&seen_by_read],
            PathBuf::from("/dl/new-name.txt")
        );
        // ...and what only the event knew is not lost.
        assert_eq!(merged.transfers[&seen_by_event], PathBuf::from("/dl/b.txt"));
        for path in ["/dl/new-name.txt", "/dl/old-name.txt", "/dl/b.txt"] {
            assert!(merged.paths.contains(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn the_database_is_not_asked_again_right_after_a_reload() {
        let known = KnownFiles::default();
        let start = Instant::now();
        assert!(known.reload_is_due(start));
        *known.reloaded_at.lock().unwrap() = Some(start);
        assert!(!known.reload_is_due(start + MIN_RELOAD_INTERVAL / 2));
        assert!(known.reload_is_due(start + MIN_RELOAD_INTERVAL));
    }
}
