//! Everything that talks to cloud storage: archiving to it, receiving from it, and deleting
//! the copies of stopped shares. Which server and account that is comes from `storage.rs`:
//! a new archive goes to the default backend and remembers it (`ShareRecord.storage_id`), and
//! its copy is only ever deleted there.
//!
//! A stopped share (revoked or expired) is marked as stopped at once, but its remote copy is
//! only reported gone once the server confirms it. Until then the share carries a pending
//! cleanup (`ShareRecord.cloud.cleanup`) that a background loop retries with backoff, so
//! the UI can show that the link may still work.

use super::storage::BackendUnavailable;
use super::transfers::{ActiveTransfer, Received};
use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use chrono::{DateTime, Utc};
use lightning_net::{ProgressSink, ProgressStage};
use lightning_proto::{
    ArchiveEncryption, ChannelKind, CloudShareState, CloudSource, LightningTicket, RemoteCleanup,
    RemoteCleanupState, ShareControlScope, ShareMode, SharePolicy, ShareRecord, ShareStatus,
    TransferDirection, TransferFailure,
};
use lightning_storage::{
    archive_name, archive_paths_with, check_fetch_url, download_e2ee_archive, fetch_e2ee_archive,
    fetch_e2ee_archive_parts, remote_delete_target, ArchivePhase, ArchiveProgressFn, ArchivedShare,
    E2eeDownload, ExtractLimits, FetchAccess, FetchPolicy, ProgressFn, ReceivedArchive,
    StorageBackend, StorageError, UploadTuning,
};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, SystemTime};
use tracing::{debug, info, warn};
use uuid::Uuid;

/// Where archives are packed and partial downloads are kept, under the data directory.
const TEMP_DIR: &str = "tmp";

/// How long a partial download is kept for a later attempt to continue.
const PARTIAL_DOWNLOAD_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// The wait before the first retry of a failed remote delete. It doubles with every failure.
const CLEANUP_FIRST_RETRY: Duration = Duration::from_secs(60);
/// The longest wait between two retries.
const CLEANUP_MAX_RETRY: Duration = Duration::from_secs(6 * 3600);

/// What cloud delivery keeps while the service runs.
#[derive(Default)]
pub(crate) struct CloudState {
    /// How large encrypted archives are cut into parts and uploaded. Fixed in the app;
    /// tests make the parts small.
    upload_tuning: RwLock<UploadTuning>,
}

impl CloudState {
    fn upload_tuning(&self) -> UploadTuning {
        *self
            .upload_tuning
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn set_upload_tuning(&self, tuning: UploadTuning) {
        *self
            .upload_tuning
            .write()
            .unwrap_or_else(PoisonError::into_inner) = tuning;
    }
}

/// What the OpenList connection check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StorageCheck {
    /// The account can get download links signed by the server. Without that, plain links
    /// cannot be made at all, and encrypted links only work on devices that use this account.
    pub public_links: bool,
    /// The password travels unencrypted (an `http://` address on the local network, or one
    /// the user explicitly allowed). Settings should say so.
    pub cleartext_http: bool,
}

impl LightningService {
    /// Archive file(s)/folder(s) to the configured OpenList WebDAV storage.
    ///
    /// Shows a row in Activity with packing and upload progress. Download limits and
    /// passwords are dropped from the policy: nothing can enforce them for a file on
    /// OpenList (`ShareControlScope::CloudNative`), and a share must not look protected
    /// when it is not. If the share cannot be recorded after the upload, the upload is
    /// deleted again so that no remote copy exists that nothing knows about.
    pub async fn create_cloud_archive(
        &self,
        paths: Vec<PathBuf>,
        encryption: ArchiveEncryption,
        mut policy: SharePolicy,
    ) -> anyhow::Result<ShareRecord> {
        policy.max_downloads = None;
        policy.burn_after_read = false;
        policy.password_hash = None;
        policy.check_new(Utc::now()).map_err(AppError::from)?;

        if paths.is_empty() {
            return Err(AppError::new(ErrorCode::InvalidInput, "nothing to send").into());
        }
        // The share remembers its backend, so that its copy is deleted there even after the
        // default changes.
        let storage_id = self.state.default_storage_id();
        let backend = self.state.storage_backend(storage_id).await?;
        let share_id = Uuid::new_v4();
        let name = archive_name(share_id, &paths);
        let mut transfer = ActiveTransfer::begin(&self.state, TransferDirection::Send, &name);
        self.state
            .net
            .note_route(transfer.task_id(), backend.via_proxy());

        // Packing shows as preparing, the upload as the transfer itself.
        let (sink, watching) = ProgressSink::new();
        let progress: ArchiveProgressFn = {
            let sink = sink.clone();
            Arc::new(move |phase, done, total| {
                let stage = match phase {
                    ArchivePhase::Packing => ProgressStage::Preparing,
                    ArchivePhase::Uploading => ProgressStage::Transferring,
                };
                report_cloud_bytes(&sink, stage, done, total);
            })
        };
        let temp_dir = self.state.data_dir.join(TEMP_DIR);
        let tuning = self.state.cloud.upload_tuning();
        let work = async {
            let archived = archive_paths_with(
                backend.as_ref(),
                share_id,
                &paths,
                encryption,
                &temp_dir,
                Some(progress),
                &tuning,
            )
            .await?;
            // On the server now; recording it is the last step and is not cancelled (a
            // record without its object, or an object without its record, is what a cancel
            // here could leave).
            sink.update(|p| p.committing = true);
            self.record_archive(
                (backend.as_ref(), storage_id),
                share_id,
                &paths,
                encryption,
                policy,
                archived,
            )
            .await
        };
        let result = transfer.run(Some(watching), work).await;
        if result
            .as_ref()
            .is_err_and(|err| ErrorCode::of(err) == ErrorCode::Cancelled)
        {
            // Cancelled while packing (nothing is on the server) or uploading (part of it
            // may be): what the server kept is removed, as `archive_paths` does on a failure.
            let target = remote_delete_target(share_id, encryption);
            if let Err(err) = backend.delete(&target).await {
                debug!(%share_id, kind = err.kind(), "nothing to remove after a cancelled upload");
            }
        }

        let duration_ms = u64::try_from(transfer.elapsed().as_millis()).unwrap_or(u64::MAX);
        match result {
            Ok(record) => {
                self.state.record_transfer_telemetry(
                    ShareMode::CloudArchive,
                    ChannelKind::Cloud,
                    record.total_bytes,
                    duration_ms,
                    true,
                    None,
                );
                let local_path = match paths.as_slice() {
                    [only] => Some(only.clone()),
                    _ => None,
                };
                transfer.complete(record.total_bytes, ChannelKind::Cloud, None, local_path);
                let _ = self
                    .state
                    .events
                    .send(AppEvent::ShareUpdated(record.clone()));
                Ok(record)
            }
            Err(err) => {
                self.state.record_transfer_telemetry(
                    ShareMode::CloudArchive,
                    ChannelKind::Cloud,
                    0,
                    duration_ms,
                    false,
                    Some(TransferFailure::CloudUploadFailed),
                );
                transfer.fail(&err);
                Err(err)
            }
        }
    }

    /// Store the share for an archive that is on the server now. If that fails, the upload
    /// is removed again: a copy that no record points at would never be cleaned up.
    async fn record_archive(
        &self,
        (backend, storage_id): (&dyn StorageBackend, Option<Uuid>),
        share_id: Uuid,
        paths: &[PathBuf],
        encryption: ArchiveEncryption,
        policy: SharePolicy,
        archived: ArchivedShare,
    ) -> anyhow::Result<ShareRecord> {
        let stored = (|| -> anyhow::Result<ShareRecord> {
            let backend_fp = backend.origin_id();
            let ticket = fitting_link(cloud_ticket(&archived.ticket, &backend_fp), &backend_fp);
            let share_uri = match ticket {
                // A plain archive is an ordinary download: the link is its address, for a
                // browser.
                LightningTicket::Cloud {
                    key_b64: None,
                    source: CloudSource::Link { parts, .. },
                    ..
                } if parts.len() == 1 => parts[0].clone(),
                ticket => ticket.encode_uri()?,
            };
            let record = ShareRecord {
                id: share_id,
                mode: ShareMode::CloudArchive,
                control_scope: ShareControlScope::CloudNative,
                name: archived.name.clone(),
                source_paths: paths
                    .iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect(),
                total_bytes: archived.plain_bytes,
                file_count: archived.file_count,
                policy,
                downloads: 0,
                status: ShareStatus::Active,
                share_uri,
                blob_hash: None,
                remote_path: Some(archived.remote_path.clone()),
                encryption: Some(encryption),
                created_at: Utc::now(),
                origin: Default::default(),
                audience_node_id: None,
                skipped_entries: 0,
                storage_id,
                cloud: Some(CloudShareState {
                    origin: Some(backend.origin_id()),
                    public_link: archived.has_public_link(),
                    cleanup: None,
                }),
            };
            self.state.db.upsert_share(&record)?;
            Ok(record)
        })();
        if stored.is_err() {
            let target = delete_target(share_id, encryption, &archived.remote_path);
            if let Err(err) = backend.delete(&target).await {
                warn!(
                    %share_id,
                    kind = err.kind(),
                    "an archive that could not be recorded could not be removed from OpenList"
                );
            }
        }
        stored
    }

    /// Try once, right now, to delete the remote copy of a share that was just stopped (see
    /// [`begin_remote_cleanup`]). Returns the share as stored afterwards: without a pending
    /// cleanup if the copy is gone, with the failure recorded (and retried in the
    /// background) if not.
    pub(super) async fn remove_cloud_copy_now(&self, share: ShareRecord) -> ShareRecord {
        if !cleanup_pending(&share) {
            return share;
        }
        let backend = self.state.backend_for_share(&share).await;
        self.state
            .clean_up_remote_copy(&backend, &share, Utc::now())
            .await
            .unwrap_or(share)
    }

    /// One round of the background cleanup: delete the remote copies of stopped shares that
    /// are due. Returns how many were confirmed gone.
    pub async fn run_cloud_cleanup_once(&self) -> usize {
        self.state.run_cloud_cleanup_at(Utc::now()).await
    }

    /// Runs inside the receive's `ActiveTransfer::run` (which shows what `sink` reports and
    /// cancels by dropping this future: the partial download is kept for a later try, and
    /// nothing appears under a final name before it is complete).
    pub(super) async fn receive_cloud_e2ee(
        &self,
        ticket: &LightningTicket,
        task_id: Uuid,
        sink: ProgressSink,
        out_dir: &Path,
    ) -> anyhow::Result<Received> {
        let Some(fetch) = CloudFetch::of(ticket) else {
            return Err(AppError::new(
                ErrorCode::UnsupportedTicket,
                "this cloud link was made by a newer version of Lightning",
            )
            .into());
        };

        // The receiver's own copy of the sender's account, if it has one: the fallback when
        // the link's address stopped working, and the only way for an own-devices link.
        let own: Result<Arc<dyn StorageBackend>, BackendUnavailable> = match &fetch.own {
            OwnCopy::None => Err(BackendUnavailable::Settings(StorageError::NotConfigured)),
            OwnCopy::Default(_) => self.state.storage_backend(None).await,
            OwnCopy::Fingerprint(fp, _) => self
                .state
                .storage_backend_with_fingerprint(fp)
                .await
                .unwrap_or(Err(BackendUnavailable::Settings(
                    StorageError::NotConfigured,
                ))),
        };
        let remote_path = fetch.own.remote_path();
        let progress: ProgressFn = Arc::new(move |done, total| {
            report_cloud_bytes(&sink, ProgressStage::Transferring, done, total)
        });
        let temp_dir = self.state.data_dir.join(TEMP_DIR);
        let req = E2eeDownload {
            share_id: fetch.share_id,
            key_b64: fetch.key_b64,
            file_name: fetch.file_name,
            is_zip: fetch.is_zip,
            total_bytes: fetch.total_bytes,
            dest_dir: out_dir,
            temp_dir: &temp_dir,
            limits: ExtractLimits::default(),
            progress: Some(progress),
        };

        // The addresses in the link: of the object, or of each of its parts, in order.
        let link_urls: Vec<&String> = fetch.link.iter().collect();
        match (fetch.link.first(), &own) {
            (Some(url), _) => self.state.net.note_link_route(task_id, url),
            (None, Ok(own)) => self.state.net.note_route(task_id, own.via_proxy()),
            (None, Err(_)) => {}
        }
        let received = match fetch.link.first() {
            Some(_) => {
                let access = FetchAccess {
                    policy: fetch_policy_for_all(own.as_deref().ok(), &link_urls),
                    net: self.state.net.env.clone(),
                    timeouts: Default::default(),
                };
                let fetched = match fetch.link {
                    [url] => fetch_e2ee_archive(url, &access, &req).await,
                    parts => fetch_e2ee_archive_parts(parts, &access, &req).await,
                };
                match fetched {
                    Ok(received) => received,
                    // The signed address can stop working before the archive is deleted.
                    // A device that uses the sender's account can still get the object.
                    Err(err) => match (&own, remote_path) {
                        (Ok(own), Some(remote_path)) if may_fall_back(&err) => {
                            debug!(kind = err.kind(), "trying WebDAV for a cloud link");
                            match download_e2ee_archive(own.as_ref(), remote_path, &req).await {
                                Ok(received) => received,
                                // Not on this account either: what the link said counts.
                                Err(fallback) if may_fall_back(&fallback) => return Err(err.into()),
                                Err(fallback) => return Err(fallback.into()),
                            }
                        }
                        _ => return Err(err.into()),
                    },
                }
            }
            None => match (own, remote_path) {
                (Ok(own), Some(remote_path)) => {
                    match download_e2ee_archive(own.as_ref(), remote_path, &req).await {
                        Ok(received) => received,
                        Err(StorageError::NotFound(_)) => {
                            return Err(AppError::new(
                                ErrorCode::ShareNotFound,
                                "the archive is not on this storage account: it was deleted, \
                                 or the link belongs to another account",
                            )
                            .into())
                        }
                        Err(err) => return Err(err.into()),
                    }
                }
                // Links from 0.1.0, from accounts that cannot get links signed, and for the
                // sender's own devices carry no download address.
                (Err(BackendUnavailable::Settings(StorageError::NotConfigured)), _) | (_, None) => {
                    return Err(AppError::new(
                        ErrorCode::LinkNeedsAccount,
                        "this link has no public download address; it can only be received \
                         on a device set up with the sender's storage account",
                    )
                    .into())
                }
                (Err(err), _) => return Err(err.into()),
            },
        };
        let ReceivedArchive { paths, bytes } = received;
        Ok(Received {
            paths,
            bytes,
            channel: ChannelKind::Cloud,
            rtt_ms: None,
        })
    }
}

impl CoreState {
    pub(super) async fn run_cloud_cleanup_at(&self, now: DateTime<Utc>) -> usize {
        let shares = match self.db.list_shares() {
            Ok(shares) => shares,
            Err(err) => {
                warn!(%err, "could not list shares for the OpenList cleanup");
                return 0;
            }
        };
        let mut candidates: Vec<ShareRecord> = shares.into_iter().filter(cleanup_pending).collect();
        if candidates.is_empty() {
            // The usual case: no client is built and nothing is sent anywhere.
            return 0;
        }
        // Each share's copy is deleted on the backend it was uploaded to (the default one for
        // archives from before backends had ids). One client per backend.
        let mut backends: HashMap<BackendKey, Result<Arc<dyn StorageBackend>, BackendUnavailable>> =
            HashMap::new();
        for share in &candidates {
            if let std::collections::hash_map::Entry::Vacant(slot) =
                backends.entry(backend_key(share))
            {
                slot.insert(self.backend_for_share(share).await);
            }
        }
        candidates.retain(|share| {
            let origin = backends[&backend_key(share)]
                .as_ref()
                .ok()
                .map(|backend| backend.origin_id());
            cleanup_due(share, origin.as_deref(), now)
        });

        let mut removed = 0;
        for share in candidates {
            let backend = &backends[&backend_key(&share)];
            if let Some(after) = self.clean_up_remote_copy(backend, &share, now).await {
                if !cleanup_pending(&after) {
                    removed += 1;
                }
            }
        }
        if removed > 0 {
            info!(removed, "removed the OpenList copies of stopped shares");
        }
        removed
    }

    /// The backend a share's copy is on: the one it was uploaded to, by id; failing that (the
    /// backend was removed, and maybe added again) the configured one for the same account;
    /// for archives from before shares remembered either, the default one.
    async fn backend_for_share(
        &self,
        share: &ShareRecord,
    ) -> Result<Arc<dyn StorageBackend>, BackendUnavailable> {
        let origin = share.cloud.as_ref().and_then(|c| c.origin.as_deref());
        if let Some(id) = share.storage_id {
            if self.config().storage.get(id).is_some() {
                let backend = self.storage_backend(Some(id)).await;
                // Unless that backend was since pointed at another account: then the one
                // that is still this account, if any, holds the copy.
                let moved = matches!((&backend, origin), (Ok(b), Some(o)) if b.origin_id() != o);
                if !moved {
                    return backend;
                }
                if let Some(found) = self
                    .storage_backend_with_fingerprint(origin.unwrap_or(""))
                    .await
                {
                    return found;
                }
                return backend;
            }
        }
        if let Some(found) = match origin {
            Some(origin) => self.storage_backend_with_fingerprint(origin).await,
            None => None,
        } {
            return found;
        }
        if share.storage_id.is_some() {
            // Its backend is gone and no other one is that account: nothing to delete with.
            return Err(BackendUnavailable::Settings(StorageError::NotConfigured));
        }
        self.storage_backend(None).await
    }

    /// Delete one share's remote copy and store the outcome. `None` if the share is gone.
    async fn clean_up_remote_copy(
        &self,
        backend: &Result<Arc<dyn StorageBackend>, BackendUnavailable>,
        share: &ShareRecord,
        now: DateTime<Utc>,
    ) -> Option<ShareRecord> {
        let origin = share.cloud.as_ref().and_then(|o| o.origin.as_deref());
        let outcome = match (backend, share.remote_path.as_deref()) {
            (_, None) => Outcome::Gone,
            (Err(BackendUnavailable::Settings(err)), Some(_)) => {
                Outcome::Abandon(Some(settings_code(err)))
            }
            // The keychain is locked or refused: that passes.
            (Err(BackendUnavailable::Secrets(_)), Some(_)) => {
                Outcome::Retry(ErrorCode::SecretStoreUnavailable)
            }
            // A "not found" from another account proves nothing about this copy.
            (Ok(backend), Some(_)) if origin.is_some_and(|o| o != backend.origin_id()) => {
                Outcome::Abandon(None)
            }
            (Ok(backend), Some(remote)) => {
                let encryption = share.encryption.unwrap_or(ArchiveEncryption::E2ee);
                match backend
                    .delete(&delete_target(share.id, encryption, remote))
                    .await
                {
                    Ok(()) => Outcome::Gone,
                    Err(err) => {
                        warn!(
                            share_id = %share.id,
                            kind = err.kind(),
                            "could not delete a stopped share's copy from OpenList"
                        );
                        Outcome::Retry(ErrorCode::of(&err.into()))
                    }
                }
            }
        };

        let updated = self.db.update_share(share.id, |row| {
            let Some(state) = row.cloud.as_mut() else {
                return;
            };
            // Another attempt may have settled it meanwhile; never undo that.
            let Some(cleanup) = state.cleanup.as_mut() else {
                return;
            };
            match outcome {
                Outcome::Gone => state.cleanup = None,
                Outcome::Abandon(code) => {
                    cleanup.state = RemoteCleanupState::Abandoned;
                    cleanup.last_error = code.map(|c| c.as_str().to_owned());
                    cleanup.next_attempt_at = None;
                }
                Outcome::Retry(code) => {
                    cleanup.state = RemoteCleanupState::Pending;
                    cleanup.attempts = cleanup.attempts.saturating_add(1);
                    cleanup.last_error = Some(code.as_str().to_owned());
                    cleanup.next_attempt_at = Some(now + retry_delay(cleanup.attempts));
                }
            }
        });
        match updated {
            Ok(Some(row)) => {
                let _ = self.events.send(AppEvent::ShareUpdated(row.clone()));
                Some(row)
            }
            Ok(None) => None,
            Err(err) => {
                warn!(%err, share_id = %share.id, "could not store the outcome of an OpenList cleanup");
                Some(share.clone())
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Gone,
    /// Retrying is pointless until the settings change.
    Abandon(Option<ErrorCode>),
    /// Try again later.
    Retry(ErrorCode),
}

/// The code for settings a backend cannot be built from.
fn settings_code(err: &StorageError) -> ErrorCode {
    match err {
        StorageError::NotConfigured => ErrorCode::StorageNotConfigured,
        _ => ErrorCode::InvalidConfig,
    }
}

/// Mark a share that has just stopped as still having a copy on OpenList, before the stop
/// is stored. Whatever happens next (a failed delete, the app quitting), the copy is not
/// forgotten. Shares that were never archived to OpenList are left alone.
pub(super) fn begin_remote_cleanup(share: &mut ShareRecord) {
    if share.mode != ShareMode::CloudArchive || share.remote_path.is_none() {
        return;
    }
    share
        .cloud
        .get_or_insert_with(CloudShareState::default)
        .cleanup = Some(RemoteCleanup::pending());
}

fn cleanup_pending(share: &ShareRecord) -> bool {
    share.cloud.as_ref().is_some_and(|o| o.cleanup.is_some())
}

/// Whether a share's remote copy should be tried now, with `origin` the account the current
/// settings reach (`None` when OpenList is not usable).
fn cleanup_due(share: &ShareRecord, origin: Option<&str>, now: DateTime<Utc>) -> bool {
    let Some(state) = &share.cloud else {
        return false;
    };
    let Some(cleanup) = &state.cleanup else {
        return false;
    };
    match cleanup.state {
        RemoteCleanupState::Pending => cleanup.next_attempt_at.is_none_or(|at| at <= now),
        // Given up because the settings no longer reached the account the copy is on: try
        // again once they do. A share archived before shares remembered their account is
        // tried on whatever account is configured, as a pending one is.
        RemoteCleanupState::Abandoned => {
            origin.is_some()
                && state
                    .origin
                    .as_deref()
                    .is_none_or(|own| Some(own) == origin)
        }
    }
}

fn retry_delay(attempts: u32) -> chrono::Duration {
    let doublings = attempts.saturating_sub(1).min(16);
    let delay = CLEANUP_FIRST_RETRY
        .saturating_mul(1u32 << doublings)
        .min(CLEANUP_MAX_RETRY);
    chrono::Duration::from_std(delay).unwrap_or(chrono::Duration::hours(6))
}

/// What to delete to remove everything a share put on the server: the encrypted object, or
/// the folder a plain archive was given for itself (`<share id>/<file>`).
fn delete_target(share_id: Uuid, encryption: ArchiveEncryption, remote_path: &str) -> String {
    let folder = share_id.to_string();
    match encryption {
        ArchiveEncryption::PlainDirect if remote_path.split('/').next() == Some(&folder) => folder,
        _ => remote_path.to_owned(),
    }
}

/// Whether a failed download may be tried another way: the address did not work, as
/// opposed to the content being bad or this machine failing.
fn may_fall_back(err: &StorageError) -> bool {
    matches!(
        err,
        StorageError::LinkExpired
            | StorageError::UnsafeUrl(_)
            | StorageError::NotFound(_)
            | StorageError::Unauthorized
            | StorageError::Network(_)
            | StorageError::HttpStatus { .. }
            | StorageError::Remote(_)
    )
}

#[cfg(test)]
thread_local! {
    /// Lets a test's links point at its mock server on 127.0.0.1, which links normally may
    /// not. Per thread, so it only affects the (current-thread) test that sets it.
    pub(super) static ALLOW_LOCAL_FETCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`fetch_policy`] for every address of a link: this machine is allowed only if all of them
/// are on the user's own server.
fn fetch_policy_for_all(own: Option<&dyn StorageBackend>, urls: &[&String]) -> FetchPolicy {
    FetchPolicy {
        allow_local_hosts: urls
            .iter()
            .all(|url| fetch_policy(own, url).allow_local_hosts),
    }
}

/// A link may lead to this machine only if it points at the user's own OpenList server.
fn fetch_policy(own: Option<&dyn StorageBackend>, url: &str) -> FetchPolicy {
    let own_server = own.is_some_and(|backend| {
        check_fetch_url(
            url,
            FetchPolicy {
                allow_local_hosts: true,
            },
        )
        .is_ok_and(|parsed| backend.serves(&parsed))
    });
    #[cfg(test)]
    let own_server = own_server || ALLOW_LOCAL_FETCH.get();
    FetchPolicy {
        allow_local_hosts: own_server,
    }
}

/// Remove what earlier runs left in the temp folder: packed archives of uploads that never
/// finished (they hold plaintext) and partial downloads too old to be continued. Runs at
/// startup, before anything in this process can be using the folder.
pub(super) fn sweep_temp_dir(data_dir: &Path) {
    sweep_temp_dir_older_than(data_dir, SystemTime::now(), Duration::ZERO);
}

/// [`sweep_temp_dir`] for a folder that may be in use: only entries last changed more than
/// `min_age` before `now` go (resumable partial downloads keep their own, longer limit).
/// Returns how many entries were removed.
pub(super) fn sweep_temp_dir_older_than(
    data_dir: &Path,
    now: SystemTime,
    min_age: Duration,
) -> usize {
    let dir = data_dir.join(TEMP_DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let fresh = meta
            .modified()
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age < PARTIAL_DOWNLOAD_MAX_AGE);
        if meta.is_file() && is_resumable_part(&path) && fresh {
            continue;
        }
        let recent = meta
            .modified()
            .ok()
            .is_none_or(|at| now.duration_since(at).unwrap_or_default() < min_age);
        if !min_age.is_zero() && recent {
            continue;
        }
        let gone = if meta.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if gone.is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        info!(removed, "removed leftovers from the temp folder");
    }
    removed
}

/// `<64 hex digits>.part`: the partial download of one link, kept so the next attempt can
/// continue it. Other `.part` names belong to a single attempt and are never resumed.
fn is_resumable_part(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".part"))
        .is_some_and(|stem| stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// What an OpenList transfer reports, for its Activity row (shown by `ActiveTransfer::run`,
/// a few times a second however often this is called).
fn report_cloud_bytes(sink: &ProgressSink, stage: ProgressStage, done: u64, total: u64) {
    sink.update(|p| {
        p.stage = stage;
        p.bytes_done = done;
        p.total_bytes = total.max(done);
        p.channel = ChannelKind::Cloud;
    });
}

/// A plain (unencrypted) OpenList link is an ordinary download URL: the sender's UI hands out
/// the URL itself and a browser fetches it. Should one arrive wrapped as a ticket anyway, say
/// so without repeating the URL, which carries the OpenList signature.
pub(super) fn receive_cloud_direct() -> anyhow::Result<Received> {
    Err(AppError::new(
        ErrorCode::UnsupportedTicket,
        "plain OpenList links are downloaded in a browser, not by Lightning",
    )
    .into())
}

/// Which shares [`CoreState::backend_for_share`] answers alike.
type BackendKey = (Option<Uuid>, Option<String>);

fn backend_key(share: &ShareRecord) -> BackendKey {
    (
        share.storage_id,
        share.cloud.as_ref().and_then(|c| c.origin.clone()),
    )
}

/// Turn what the archiver made into the ticket this version hands out. The archiver still
/// speaks the 0.1.0 forms; `backend_fp` is the uploading backend's fingerprint (its
/// `origin_id`: address, folder and user, never a credential).
/// A cloud link too long to be read back (every part's address is in it: a very deep folder
/// on the server, a great many parts) only serves the own account, like an archive no
/// address could be issued for.
fn fitting_link(ticket: LightningTicket, backend_fp: &str) -> LightningTicket {
    let too_long = ticket
        .encode_uri()
        .is_ok_and(|uri| uri.len() > lightning_proto::MAX_LINK_CHARS);
    match ticket {
        LightningTicket::Cloud {
            share_id,
            file_name,
            is_zip,
            total_bytes,
            source:
                CloudSource::Link {
                    remote_path: Some(remote_path),
                    ..
                },
            key_b64: key_b64 @ Some(_),
        } if too_long => {
            warn!("the part addresses do not fit into a link; leaving them out");
            LightningTicket::Cloud {
                share_id,
                file_name,
                is_zip,
                total_bytes,
                source: CloudSource::OwnBackend {
                    backend_fp: backend_fp.to_owned(),
                    remote_path,
                },
                key_b64,
            }
        }
        ticket => ticket,
    }
}

fn cloud_ticket(made: &LightningTicket, backend_fp: &str) -> LightningTicket {
    match made {
        LightningTicket::OpenListE2ee {
            share_id,
            remote_path,
            key_b64,
            file_name,
            is_zip,
            total_bytes,
            fetch_url,
            fetch_parts,
        } => LightningTicket::Cloud {
            share_id: *share_id,
            file_name: file_name.clone(),
            is_zip: *is_zip,
            total_bytes: *total_bytes,
            source: match (fetch_url, fetch_parts.is_empty()) {
                (Some(url), _) => CloudSource::Link {
                    parts: vec![url.clone()],
                    expires_at: None,
                    remote_path: Some(remote_path.clone()),
                },
                // A large archive in parts: one server-signed address per part, in order.
                (None, false) => CloudSource::Link {
                    parts: fetch_parts.clone(),
                    expires_at: None,
                    remote_path: Some(remote_path.clone()),
                },
                // No link could be issued: only devices with the same account can fetch it.
                (None, true) => CloudSource::OwnBackend {
                    backend_fp: backend_fp.to_owned(),
                    remote_path: remote_path.clone(),
                },
            },
            key_b64: Some(key_b64.clone()),
        },
        LightningTicket::OpenListDirect {
            share_id,
            download_url,
            file_name,
            total_bytes,
        } => LightningTicket::Cloud {
            share_id: *share_id,
            file_name: file_name.clone(),
            is_zip: file_name.ends_with(".zip"),
            total_bytes: *total_bytes,
            source: CloudSource::Link {
                parts: vec![download_url.clone()],
                expires_at: None,
                remote_path: None,
            },
            key_b64: None,
        },
        other => other.clone(),
    }
}

/// Where the receiver's own account may hold an encrypted archive.
enum OwnCopy<'a> {
    /// Nowhere it could know of.
    None,
    /// At this path on the default backend (links of 0.1.0, and links whose addresses may
    /// expire).
    Default(&'a str),
    /// At this path on the configured backend with this fingerprint.
    Fingerprint(&'a str, &'a str),
}

impl<'a> OwnCopy<'a> {
    fn remote_path(&self) -> Option<&'a str> {
        match self {
            OwnCopy::None => None,
            OwnCopy::Default(path) | OwnCopy::Fingerprint(_, path) => Some(path),
        }
    }
}

/// An encrypted cloud link, old or new, in the terms the receive works in.
struct CloudFetch<'a> {
    share_id: Uuid,
    key_b64: &'a str,
    file_name: &'a str,
    is_zip: bool,
    total_bytes: u64,
    /// Addresses anyone may fetch from: of the archive, or of each of its parts in order
    /// (empty: none).
    link: &'a [String],
    own: OwnCopy<'a>,
}

impl<'a> CloudFetch<'a> {
    fn of(ticket: &'a LightningTicket) -> Option<Self> {
        match ticket {
            LightningTicket::OpenListE2ee {
                share_id,
                remote_path,
                key_b64,
                file_name,
                is_zip,
                total_bytes,
                fetch_url,
                fetch_parts,
            } => Some(Self {
                share_id: *share_id,
                key_b64,
                file_name,
                is_zip: *is_zip,
                total_bytes: *total_bytes,
                link: match fetch_url {
                    Some(url) => std::slice::from_ref(url),
                    None => fetch_parts,
                },
                own: OwnCopy::Default(remote_path),
            }),
            LightningTicket::Cloud {
                share_id,
                file_name,
                is_zip,
                total_bytes,
                source,
                key_b64: Some(key_b64),
            } => {
                let (link, own) = match source {
                    CloudSource::Link {
                        parts, remote_path, ..
                    } => {
                        // One address for an archive in one object, one per part (in
                        // order) for a large archive in parts.
                        let own = remote_path
                            .as_deref()
                            .map_or(OwnCopy::None, OwnCopy::Default);
                        (parts.as_slice(), own)
                    }
                    CloudSource::OwnBackend {
                        backend_fp,
                        remote_path,
                    } => (&[][..], OwnCopy::Fingerprint(backend_fp, remote_path)),
                };
                Some(Self {
                    share_id: *share_id,
                    key_b64,
                    file_name,
                    is_zip: *is_zip,
                    total_bytes: *total_bytes,
                    link,
                    own,
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_too_long_to_read_back_only_serves_the_own_account() {
        let ticket = |parts: usize| {
            LightningTicket::Cloud {
            share_id: Uuid::nil(),
            file_name: "a.zip".into(),
            is_zip: true,
            total_bytes: 1,
            source: CloudSource::Link {
                parts: (0..parts)
                    .map(|i| format!("https://files.example.com/d/very/deep/folder/part-{i:05}?sign=0123456789abcdef"))
                    .collect(),
                expires_at: None,
                remote_path: Some("/lightning/a".into()),
            },
            key_b64: Some("k".into()),
        }
        };
        assert_eq!(fitting_link(ticket(3), "fp"), ticket(3));
        let LightningTicket::Cloud { source, .. } = fitting_link(ticket(400), "fp") else {
            panic!("still a cloud ticket");
        };
        assert_eq!(
            source,
            CloudSource::OwnBackend {
                backend_fp: "fp".into(),
                remote_path: "/lightning/a".into()
            }
        );
    }

    #[test]
    fn retries_back_off_up_to_a_ceiling() {
        assert_eq!(retry_delay(1), chrono::Duration::minutes(1));
        assert_eq!(retry_delay(2), chrono::Duration::minutes(2));
        assert_eq!(retry_delay(4), chrono::Duration::minutes(8));
        assert_eq!(retry_delay(40), chrono::Duration::hours(6));
        assert_eq!(retry_delay(u32::MAX), chrono::Duration::hours(6));
    }

    #[test]
    fn a_plain_archive_is_deleted_with_its_folder() {
        let id = Uuid::new_v4();
        assert_eq!(
            delete_target(id, ArchiveEncryption::PlainDirect, &format!("{id}/a.txt")),
            id.to_string()
        );
        assert_eq!(
            delete_target(id, ArchiveEncryption::E2ee, &format!("{id}.lenc")),
            format!("{id}.lenc")
        );
        // A path this version did not write is deleted as it is, never widened.
        assert_eq!(
            delete_target(id, ArchiveEncryption::PlainDirect, "other/a.txt"),
            "other/a.txt"
        );
    }

    #[test]
    fn only_old_or_foreign_files_are_swept_from_the_temp_folder() {
        let data = tempfile::tempdir().unwrap();
        let tmp = data.path().join(TEMP_DIR);
        std::fs::create_dir_all(tmp.join("stray-dir")).unwrap();
        let resumable = format!("{}.part", "ab".repeat(32));
        let private = format!("{}-{}.part", "ab".repeat(32), Uuid::new_v4().simple());
        let stale = format!("{}.part", "cd".repeat(32));
        let zip = format!("{}.zip", Uuid::new_v4());
        for name in [&resumable, &private, &stale, &zip] {
            std::fs::write(tmp.join(name), b"x").unwrap();
        }
        let old = SystemTime::now() - PARTIAL_DOWNLOAD_MAX_AGE - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(tmp.join(&stale))
            .unwrap()
            .set_modified(old)
            .unwrap();

        sweep_temp_dir(data.path());

        let left: Vec<_> = std::fs::read_dir(&tmp)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, [resumable]);
        // A data directory without a temp folder is fine too.
        sweep_temp_dir(&data.path().join("nothing-here"));
    }
}
