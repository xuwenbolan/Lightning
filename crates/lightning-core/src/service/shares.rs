use super::transfers::ActiveTransfer;
use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::events::StartupNotice;
use chrono::Utc;
use lightning_net::{ProgressSink, SeedStream, SeededContent};
use lightning_proto::{
    LightningTicket, ShareControlScope, ShareMode, ShareOrigin, SharePolicy, ShareRecord,
    ShareStatus,
};
use lightning_storage::ShareRemoval;
use std::path::PathBuf;
use tracing::{debug, info, warn};
use uuid::Uuid;

/// A share id as logs show it: enough to tell shares apart in one log, not enough to ask a
/// sender for the share. The log file is something users send to other people.
fn short_id(id: Uuid) -> String {
    let mut text = id.simple().to_string();
    text.truncate(8);
    text
}

/// What a selection is called before it is a share: as `seed_share` will call it.
fn selection_name(paths: &[PathBuf]) -> String {
    match paths {
        [only] => only
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "share".into()),
        many => format!("{} items", many.len()),
    }
}

fn is_p2p(share: &ShareRecord) -> bool {
    matches!(share.mode, ShareMode::P2pInstant | ShareMode::P2pSeeding)
}

impl LightningService {
    /// Verify and restore active P2P background shares persisted in SQLite across restarts/updates.
    /// If the persistent `FsStore` blob is intact, the exact existing Ticket remains valid immediately.
    /// If the blob is missing (e.g. cache cleared), re-seeds from persisted `source_paths` when present.
    ///
    /// A share that gave out its last download before the restart is restored too while a
    /// node that was counted may still fetch it (its grant is stored; see
    /// [`shares_keeping_content`](Self::shares_keeping_content)): that download resumes.
    pub async fn restore_active_p2p_shares(&self) -> anyhow::Result<usize> {
        let live = self.shares_keeping_content(Utc::now())?;
        let mut restored = 0usize;

        for share in live {
            if let Some(ref hash) = share.blob_hash {
                if self.p2p.has_collection(hash).await {
                    restored += 1;
                    continue;
                }
            }

            // Blob missing from store: attempt recovery from original source paths
            let paths: Vec<PathBuf> = share.source_paths.iter().map(PathBuf::from).collect();
            let all_exist = !paths.is_empty() && paths.iter().all(|p| p.exists());
            if all_exist {
                // Under the share's own id, which is what its content is kept by.
                match self.p2p.seed_share(share.id, &paths).await {
                    Ok(seeded) => {
                        let share_uri =
                            seeded.link(share.policy.requires_password()).encode_uri()?;
                        let skipped = seeded.skipped.total();
                        self.state.db.update_share(share.id, |share| {
                            share.blob_hash = Some(seeded.hash);
                            share.share_uri = share_uri;
                            share.skipped_entries = skipped;
                        })?;
                        restored += 1;
                    }
                    Err(err) => {
                        warn!(share = %short_id(share.id), %err, "could not re-seed persisted share");
                        // A used-up share stays `Completed` (`end_share` keeps how a share
                        // ended first); its grants go, nobody can fetch it any more.
                        self.state.end_share(share.id, ShareStatus::Failed)?;
                    }
                }
            } else {
                warn!(share = %short_id(share.id), "source paths missing after restart; marking share failed");
                self.state.end_share(share.id, ShareStatus::Failed)?;
            }
        }

        if restored > 0 {
            info!(restored, "restored persisted background P2P shares");
        }
        Ok(restored)
    }

    /// Create an immediate or background-seeding P2P share enforced by Lightning at the data layer.
    ///
    /// While the files are read and hashed, Activity shows a send row in phase `preparing`
    /// with its progress; it can be cancelled with [`cancel_transfer`](Self::cancel_transfer).
    /// Once the share exists the row is removed (the share is what the user looks at then).
    pub async fn create_p2p_share(
        &self,
        paths: Vec<PathBuf>,
        mode: ShareMode,
        policy: SharePolicy,
    ) -> anyhow::Result<ShareRecord> {
        policy
            .check_new(Utc::now())
            .map_err(crate::AppError::from)?;
        self.create_p2p_share_as(paths, mode, policy, ShareOrigin::Link, None)
            .await
    }

    /// [`create_p2p_share`](Self::create_p2p_share) for a share that is not a link: a direct
    /// send that only `audience_node_id` may fetch.
    pub(super) async fn create_p2p_share_as(
        &self,
        paths: Vec<PathBuf>,
        mode: ShareMode,
        policy: SharePolicy,
        origin: ShareOrigin,
        audience_node_id: Option<String>,
    ) -> anyhow::Result<ShareRecord> {
        let share_id = Uuid::new_v4();
        let mut transfer = ActiveTransfer::begin_preparing(&self.state, selection_name(&paths));
        let (progress, watching) = ProgressSink::new();
        let seeding = async {
            Ok(self
                .p2p
                .seed_share_with(share_id, &paths, &progress)
                .await?)
        };
        let source_paths = paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let outcome = match transfer.run(Some(watching), seeding).await {
            Ok(seeded) => {
                self.register_p2p_share(
                    seeded,
                    source_paths,
                    mode,
                    policy,
                    origin,
                    audience_node_id,
                )
                .await
            }
            Err(err) => Err(err),
        };
        match outcome {
            Ok(record) => {
                transfer.prepared(record.total_bytes);
                Ok(record)
            }
            Err(err) => {
                // Cancelled at the very end, the share's content may be pinned already.
                self.release_share_content(share_id).await;
                transfer.fail(&err);
                Err(err)
            }
        }
    }

    /// Like [`create_p2p_share`](Self::create_p2p_share), for content that has no path: each
    /// source is an open byte stream (on Android the descriptor behind a `content://` URI,
    /// on a desktop a picture from the clipboard or a generated file). `source_refs` are
    /// kept for display only. Such a share cannot be seeded again after a restart: if its
    /// content is gone from the store then, the share is marked failed.
    pub async fn create_p2p_share_from_streams(
        &self,
        display_name: String,
        sources: Vec<SeedStream>,
        source_refs: Vec<String>,
        mode: ShareMode,
        policy: SharePolicy,
    ) -> anyhow::Result<ShareRecord> {
        let share_id = Uuid::new_v4();
        let mut transfer = ActiveTransfer::begin_preparing(&self.state, display_name.clone());
        let (progress, watching) = ProgressSink::new();
        let seeding = async {
            Ok(self
                .p2p
                .seed_streams(share_id, display_name, sources, &progress)
                .await?)
        };
        let outcome = match transfer.run(Some(watching), seeding).await {
            Ok(seeded) => {
                self.register_p2p_share(seeded, source_refs, mode, policy, ShareOrigin::Link, None)
                    .await
            }
            Err(err) => Err(err),
        };
        match outcome {
            Ok(record) => {
                transfer.prepared(record.total_bytes);
                Ok(record)
            }
            Err(err) => {
                self.release_share_content(share_id).await;
                transfer.fail(&err);
                Err(err)
            }
        }
    }

    /// Record seeded content as a share and announce it.
    async fn register_p2p_share(
        &self,
        seeded: SeededContent,
        source_paths: Vec<String>,
        mode: ShareMode,
        policy: SharePolicy,
        origin: ShareOrigin,
        audience_node_id: Option<String>,
    ) -> anyhow::Result<ShareRecord> {
        let share_id = seeded.share_id;
        // No addresses in it: whoever sees the link learns this device's id, not its IPs.
        let share_uri = seeded.link(policy.requires_password()).encode_uri()?;
        let record = ShareRecord {
            id: share_id,
            mode,
            control_scope: ShareControlScope::LightningEnforced,
            name: seeded.name,
            source_paths,
            total_bytes: seeded.total_bytes,
            file_count: seeded.file_count,
            policy,
            downloads: 0,
            status: ShareStatus::Active,
            share_uri,
            blob_hash: Some(seeded.hash),
            remote_path: None,
            encryption: None,
            created_at: Utc::now(),
            origin,
            audience_node_id,
            skipped_entries: seeded.skipped.total(),
            storage_id: None,
            cloud: None,
        };
        // Seeded but never a share, nothing else would ever release the content: the
        // caller does, on this error.
        self.state.db.upsert_share(&record)?;
        self.state.announce_share(&record);
        if record.skipped_entries > 0 {
            info!(
                share = %short_id(record.id),
                skipped = record.skipped_entries,
                "some entries of the selection are not part of the share"
            );
        }
        info!(share = %short_id(record.id), mode = ?record.mode, "P2P share active");
        Ok(record)
    }

    /// The link to offer a share to a trusted device with: the v2 form, with this device's
    /// current addresses (the device can then connect without a lookup, and a device still
    /// on 0.1.0 can read it). The share's own link has no addresses; this one is never shown.
    pub(crate) async fn device_offer_uri(&self, share: &ShareRecord) -> anyhow::Result<String> {
        let hash = share
            .blob_hash
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("not a P2P share"))?;
        // Descriptive only; the share's own link knows.
        let is_dir = match LightningTicket::decode_uri(&share.share_uri) {
            Ok(LightningTicket::P2pCompact(link)) => link.is_dir,
            Ok(LightningTicket::P2p { is_dir, .. }) => is_dir,
            _ => share.file_count > 1,
        };
        let link = self
            .p2p
            .offer_link(
                share.id,
                hash,
                share.name.clone(),
                is_dir,
                share.policy.requires_password(),
            )
            .await?;
        Ok(link.encode_uri()?)
    }

    pub async fn revoke_share(&self, share_id: Uuid) -> anyhow::Result<bool> {
        // Marked before it ends, so that the share's end is announced with its OpenList copy
        // already due for deletion.
        if let Some(share) = self.state.db.get_share(share_id)? {
            self.mark_remote_cleanup(&share)?;
        }
        let Some(share) = self.state.end_share(share_id, ShareStatus::Revoked)? else {
            return Ok(false);
        };
        // Right away: a revoked share's files should not sit in the store until the next
        // cleanup round.
        self.release_share_content(share_id).await;
        // One delete of the OpenList copy now; the cleanup loop retries what fails.
        if share.remote_path.is_some() {
            let share = self.remove_cloud_copy_now(share).await;
            self.state.announce_share(&share);
        }
        Ok(true)
    }

    pub async fn run_ttl_cleanup_once(&self) -> anyhow::Result<usize> {
        let expired = self.state.db.list_expired_active_shares(Utc::now())?;
        let mut cleaned = 0;

        for share in expired {
            // Only the record changes here; the remote copy is deleted by the cleanup loop.
            self.mark_remote_cleanup(&share)?;
            let status = if share.policy.is_expired(Utc::now()) {
                ShareStatus::Expired
            } else {
                ShareStatus::Completed
            };
            self.state.end_share(share.id, status)?;
            cleaned += 1;
        }
        self.state.sweep_share_grants()?;
        self.release_ended_share_content().await;
        Ok(cleaned)
    }

    /// Mark a cloud share's remote copy as due for deletion; the cleanup loop
    /// (`cloud.rs`) deletes it and retries what fails. Nothing for other shares.
    fn mark_remote_cleanup(&self, share: &ShareRecord) -> anyhow::Result<()> {
        if share.mode == ShareMode::CloudArchive && share.remote_path.is_some() {
            self.state
                .db
                .update_share(share.id, super::cloud::begin_remote_cleanup)?;
        }
        Ok(())
    }

    /// Whether `share_id` is still being served: it is active, or it has given out its
    /// last download and a node that was counted may still fetch it (its download is
    /// running, or it may resume it). A one-time link is `Completed` from the moment its
    /// download is authorised; this stays true until that download is delivered or its
    /// lease runs out. What `lightning send --burn` waits for before it quits.
    pub fn is_share_serving(&self, share_id: Uuid) -> anyhow::Result<bool> {
        let Some(share) = self.state.db.get_share(share_id)? else {
            return Ok(false);
        };
        Ok(self.keeps_content(&share, Utc::now()) || self.state.authorizer.is_serving(share_id))
    }

    pub fn list_shares(&self) -> anyhow::Result<Vec<ShareRecord>> {
        // Direct sends are not links: they show as sends to their device or person.
        Ok(self
            .state
            .db
            .list_shares()?
            .into_iter()
            .filter(|share| share.origin.is_link())
            .collect())
    }

    /// Remove an ended link from the share list. Only the record goes: the share already
    /// stopped serving when it ended (`end_share`), and its files stay where they are.
    /// Returns whether there was such a record; a direct send never is one.
    ///
    /// A share whose time has passed but that the expiry sweep has not reached yet is ended
    /// first, exactly as the sweep would end it (for a cloud share that is when its copy
    /// is deleted). A cloud share that ended earlier had its copy deleted then: removing
    /// its record never contacts the server. While that deletion is still being retried the
    /// record stays (`share_cleanup_pending`); one whose deletion was given up on (cloud storage
    /// no longer set up, or another account) may be removed, and nothing retries it after.
    ///
    /// Refused with `share_active` while the share is active, or a node it counted may still
    /// download it.
    pub async fn delete_share_record(&self, share_id: Uuid) -> anyhow::Result<bool> {
        if let Some(share) = self.state.db.get_share(share_id)? {
            self.end_if_past_expiry(share).await?;
        }
        match self.state.forget_ended_share(share_id, Utc::now())? {
            ShareRemoval::Removed => {
                self.after_forgetting(share_id).await;
                Ok(true)
            }
            ShareRemoval::NotFound => Ok(false),
            ShareRemoval::Active | ShareRemoval::InUse => Err(AppError::new(
                ErrorCode::ShareActive,
                "the share is still active or being downloaded; stop it first",
            )
            .into()),
            ShareRemoval::CleanupPending => Err(AppError::new(
                ErrorCode::ShareCleanupPending,
                "the share's cloud storage copy is still being deleted",
            )
            .into()),
        }
    }

    /// Remove every ended link that can go from the share list (see
    /// [`delete_share_record`](Self::delete_share_record)); the others stay. Returns the ids
    /// of the removed records.
    pub async fn clear_ended_shares(&self) -> anyhow::Result<Vec<Uuid>> {
        for share in self.state.db.list_active_shares()? {
            self.end_if_past_expiry(share).await?;
        }
        let removed = self.state.forget_ended_shares(Utc::now())?;
        for id in &removed {
            self.after_forgetting(*id).await;
        }
        Ok(removed)
    }

    /// End `share` now if it is an active link whose expiry has passed, as the TTL sweep
    /// would.
    async fn end_if_past_expiry(&self, share: ShareRecord) -> anyhow::Result<()> {
        if share.status != ShareStatus::Active
            || !share.origin.is_link()
            || !share.policy.is_expired(Utc::now())
        {
            return Ok(());
        }
        self.mark_remote_cleanup(&share)?;
        let Some(share) = self.state.end_share(share.id, ShareStatus::Expired)? else {
            return Ok(());
        };
        self.release_share_content(share.id).await;
        if share.remote_path.is_some() {
            let share = self.remove_cloud_copy_now(share).await;
            self.state.announce_share(&share);
        }
        Ok(())
    }

    /// A forgotten share's content was let go when it ended. Should a hold on it be left
    /// anyway (letting go failed then), it goes now: with the row gone, no cleanup round
    /// would find it before the next start. Only the share's own tag, never content by hash.
    async fn after_forgetting(&self, share_id: Uuid) {
        match self.p2p.release_share_content(share_id).await {
            Ok(false) => {}
            Ok(true) => {
                debug!(share = %short_id(share_id), "a forgotten share still held its content")
            }
            Err(err) => {
                warn!(share = %short_id(share_id), %err, "could not release a forgotten share's content")
            }
        }
        debug!(share = %short_id(share_id), "forgot an ended share");
    }
}

// --- What the blob store keeps for shares ---
//
// A P2P share's files live in the blob store for as long as the store holds them under the
// share's id (`P2pNode::seed_share`). These three functions are where that hold ends. They
// look only at the share rows, never at how a share came to end, so whatever sets a share's
// status (revoking, the TTL sweep above, the download limit in `authorize.rs`) needs to know
// nothing about the store: the next cleanup round finds the ended share and lets go.
impl LightningService {
    /// Stop keeping the content of one share. The store deletes what no other share holds
    /// at its next garbage collection; a second share of the same files is not affected.
    pub(crate) async fn release_share_content(&self, share_id: Uuid) {
        match self.p2p.release_share_content(share_id).await {
            Ok(true) => debug!(share = %short_id(share_id), "released a share's content"),
            Ok(false) => {}
            Err(err) => {
                warn!(share = %short_id(share_id), %err, "could not release a share's content")
            }
        }
    }

    /// Release the content of every share that has ended: revoked, expired, used up, failed.
    /// Runs with every TTL cleanup round, at startup and once a minute.
    ///
    /// A share that reached its download limit ends when its last download is authorised,
    /// not when it is finished, so its content is kept for as long as a peer still holds a
    /// lease on it or a connection that fetched it is open (a large download outlasts its
    /// lease). Revoking and expiry take the leases away themselves.
    pub(crate) async fn release_ended_share_content(&self) {
        let pinned = match self.p2p.pinned_share_ids().await {
            Ok(pinned) => pinned,
            Err(err) => {
                warn!(%err, "could not list the content kept for shares");
                return;
            }
        };
        for share_id in pinned {
            // No row is not the same as an ended share: a share that is being created right
            // now is seeded before its row is written. What no row will ever claim is
            // dropped at the next start (`reclaim_blob_store`).
            let Ok(Some(share)) = self.state.db.get_share(share_id) else {
                continue;
            };
            if self.keeps_content(&share, Utc::now()) {
                continue;
            }
            let still_downloading = share
                .blob_hash
                .as_deref()
                .is_some_and(|hash| self.state.authorizer.is_content_in_use(hash));
            if !still_downloading {
                self.release_share_content(share_id).await;
            }
        }
    }

    /// Whether `share`'s content has to stay in the store at `now`: the share is active, or
    /// it has given out its last download and a node that was counted for it may still fetch
    /// it. That node's grant is stored (it outlives a restart, the in-memory lease does not),
    /// and asking again gets it the same lease to the same deadline, so its download can
    /// resume. When the database cannot say, the content is kept: the next round decides.
    fn keeps_content(&self, share: &ShareRecord, now: chrono::DateTime<Utc>) -> bool {
        match share.status {
            ShareStatus::Active => true,
            ShareStatus::Completed => self
                .state
                .db
                .list_share_grants(share.id)
                .map(|grants| grants.iter().any(|grant| grant.is_live(now)))
                .unwrap_or(true),
            ShareStatus::Expired | ShareStatus::Revoked | ShareStatus::Failed => false,
        }
    }

    /// The P2P shares whose content the store keeps at `now`: the active ones and the
    /// used-up ones a counted node may still fetch ([`keeps_content`](Self::keeps_content)).
    pub(super) fn shares_keeping_content(
        &self,
        now: chrono::DateTime<Utc>,
    ) -> anyhow::Result<Vec<ShareRecord>> {
        let mut live = self.state.db.list_active_shares()?;
        live.extend(
            self.state
                .db
                .list_shares_with_status(ShareStatus::Completed)?
                .into_iter()
                .filter(|share| self.keeps_content(share, now)),
        );
        live.retain(is_p2p);
        Ok(live)
    }

    /// What to tell the user when this start found the blob store unusable and replaced it.
    pub(super) fn blob_store_notice(&self) -> Option<StartupNotice> {
        self.p2p
            .store_reset()
            .map(|backup| StartupNotice::BlobStoreReset {
                backup_path: backup.to_path_buf(),
            })
    }

    /// Make the blob store keep the content of the shares that still serve someone (see
    /// [`shares_keeping_content`](Self::shares_keeping_content)) and of nothing else.
    ///
    /// Only at startup, after `restore_active_p2p_shares` and before anything else uses the
    /// store. This is what empties a store left by 0.1.0, which kept everything it ever
    /// imported or downloaded, and what picks up after a crash between seeding a share and
    /// recording it.
    pub(super) async fn reclaim_blob_store(&self) {
        let live: Vec<(Uuid, String)> = match self.shares_keeping_content(Utc::now()) {
            Ok(live) => live
                .into_iter()
                .filter_map(|share| Some((share.id, share.blob_hash?)))
                .collect(),
            // Without the list of what is live, nothing can be called dead.
            Err(err) => {
                warn!(%err, "could not list the active shares; the blob store is left as it is");
                return;
            }
        };
        match self.p2p.retain_share_content(&live).await {
            Ok(0) => {}
            Ok(dropped) => info!(
                dropped,
                kept = live.len(),
                "released blob store content that no active share uses"
            ),
            Err(err) => warn!(%err, "could not reclaim unused blob store content"),
        }
    }
}
