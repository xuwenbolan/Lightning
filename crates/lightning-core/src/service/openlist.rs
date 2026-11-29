//! Everything that talks to OpenList: archiving to it, receiving from it, deleting the copies
//! of stopped shares, and the connection check behind Settings.
//!
//! A stopped share (revoked or expired) is marked as stopped at once, but its remote copy is
//! only reported gone once the server confirms it. Until then the share carries a pending
//! cleanup (`ShareRecord.openlist.cleanup`) that a background loop retries with backoff, so
//! the UI can show that the link may still work.

use super::transfers::{ActiveTransfer, Received};
use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use chrono::{DateTime, Utc};
use lightning_net::{ProgressSink, ProgressStage};
use lightning_proto::{
    ArchiveEncryption, ChannelKind, LightningTicket, OpenListShareState, RemoteCleanup,
    RemoteCleanupState, ShareControlScope, ShareMode, SharePolicy, ShareRecord, ShareStatus,
    TransferDirection, TransferFailure,
};
use lightning_storage::{
    archive_name, check_fetch_url, fetch_e2ee_archive, remote_delete_target, ArchivePhase,
    ArchiveProgressFn, ArchivedShare, E2eeDownload, ExtractLimits, FetchAccess, FetchPolicy,
    OpenListConfig, OpenListWebDavBackend, ProgressFn, ReceivedArchive, StorageBackend,
    StorageError,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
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

/// What the OpenList connection check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OpenListCheck {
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
    /// OpenList (`ShareControlScope::OpenListNative`), and a share must not look protected
    /// when it is not. If the share cannot be recorded after the upload, the upload is
    /// deleted again so that no remote copy exists that nothing knows about.
    pub async fn create_openlist_archive(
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
        let cfg = self.config();
        let backend = OpenListWebDavBackend::new(&cfg.openlist)?;
        let share_id = Uuid::new_v4();
        let name = archive_name(share_id, &paths);
        let mut transfer = ActiveTransfer::begin(&self.state, TransferDirection::Send, &name);

        // Packing shows as preparing, the upload as the transfer itself.
        let (sink, watching) = ProgressSink::new();
        let progress: ArchiveProgressFn = {
            let sink = sink.clone();
            Arc::new(move |phase, done, total| {
                let stage = match phase {
                    ArchivePhase::Packing => ProgressStage::Preparing,
                    ArchivePhase::Uploading => ProgressStage::Transferring,
                };
                report_openlist_bytes(&sink, stage, done, total);
            })
        };
        let temp_dir = self.state.data_dir.join(TEMP_DIR);
        let work = async {
            let archived = backend
                .archive_paths(share_id, &paths, encryption, &temp_dir, Some(progress))
                .await?;
            // On the server now; recording it is the last step and is not cancelled (a
            // record without its object, or an object without its record, is what a cancel
            // here could leave).
            sink.update(|p| p.committing = true);
            self.record_archive(&backend, share_id, &paths, encryption, policy, archived)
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
                    ShareMode::OpenListArchive,
                    ChannelKind::OpenList,
                    record.total_bytes,
                    duration_ms,
                    true,
                    None,
                );
                let local_path = match paths.as_slice() {
                    [only] => Some(only.clone()),
                    _ => None,
                };
                transfer.complete(record.total_bytes, ChannelKind::OpenList, None, local_path);
                let _ = self
                    .state
                    .events
                    .send(AppEvent::ShareUpdated(record.clone()));
                Ok(record)
            }
            Err(err) => {
                self.state.record_transfer_telemetry(
                    ShareMode::OpenListArchive,
                    ChannelKind::OpenList,
                    0,
                    duration_ms,
                    false,
                    Some(TransferFailure::OpenlistUploadFailed),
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
        backend: &OpenListWebDavBackend,
        share_id: Uuid,
        paths: &[PathBuf],
        encryption: ArchiveEncryption,
        policy: SharePolicy,
        archived: ArchivedShare,
    ) -> anyhow::Result<ShareRecord> {
        let stored = (|| -> anyhow::Result<ShareRecord> {
            let share_uri = match &archived.ticket {
                LightningTicket::OpenListDirect { download_url, .. } => download_url.clone(),
                ticket => ticket.encode_uri()?,
            };
            let record = ShareRecord {
                id: share_id,
                mode: ShareMode::OpenListArchive,
                control_scope: ShareControlScope::OpenListNative,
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
                openlist: Some(OpenListShareState {
                    origin: Some(backend.origin_id()),
                    public_link: archived.public_url.is_some(),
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
    pub(super) async fn remove_openlist_copy_now(&self, share: ShareRecord) -> ShareRecord {
        if !cleanup_pending(&share) {
            return share;
        }
        let backend = OpenListWebDavBackend::new(&self.config().openlist);
        self.state
            .clean_up_remote_copy(&backend, &share, Utc::now())
            .await
            .unwrap_or(share)
    }

    /// One round of the background cleanup: delete the remote copies of stopped shares that
    /// are due. Returns how many were confirmed gone.
    pub async fn run_openlist_cleanup_once(&self) -> usize {
        self.state.run_openlist_cleanup_at(Utc::now()).await
    }

    /// Runs inside the receive's `ActiveTransfer::run` (which shows what `sink` reports and
    /// cancels by dropping this future: the partial download is kept for a later try, and
    /// nothing appears under a final name before it is complete).
    pub(super) async fn receive_openlist_e2ee(
        &self,
        ticket: &LightningTicket,
        sink: ProgressSink,
        out_dir: &Path,
    ) -> anyhow::Result<Received> {
        let LightningTicket::OpenListE2ee {
            share_id,
            remote_path,
            key_b64,
            file_name,
            is_zip,
            total_bytes,
            fetch_url,
        } = ticket
        else {
            return Err(
                AppError::new(ErrorCode::Internal, "not an encrypted OpenList link").into(),
            );
        };

        let cfg = self.config();
        let own = OpenListWebDavBackend::new(&cfg.openlist);
        let progress: ProgressFn = Arc::new(move |done, total| {
            report_openlist_bytes(&sink, ProgressStage::Transferring, done, total)
        });
        let temp_dir = self.state.data_dir.join(TEMP_DIR);
        let req = E2eeDownload {
            share_id: *share_id,
            key_b64,
            file_name,
            is_zip: *is_zip,
            total_bytes: *total_bytes,
            dest_dir: out_dir,
            temp_dir: &temp_dir,
            limits: ExtractLimits::default(),
            progress: Some(progress),
        };

        let received = match fetch_url {
            Some(url) => {
                let access = FetchAccess {
                    policy: fetch_policy(own.as_ref().ok(), url),
                    proxy_url: cfg.openlist.proxy_url.clone(),
                    timeouts: Default::default(),
                };
                match fetch_e2ee_archive(url, &access, &req).await {
                    Ok(received) => received,
                    // The signed address can stop working before the archive is deleted.
                    // A device that uses the sender's account can still get the object.
                    Err(err) => match &own {
                        Ok(own) if may_fall_back(&err) => {
                            debug!(kind = err.kind(), "trying WebDAV for an OpenList link");
                            match own.download_e2ee_archive(remote_path, &req).await {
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
            None => match own {
                Ok(own) => match own.download_e2ee_archive(remote_path, &req).await {
                    Ok(received) => received,
                    Err(StorageError::NotFound(_)) => {
                        return Err(AppError::new(
                            ErrorCode::ShareNotFound,
                            "the archive is not on this OpenList account: it was deleted, or \
                             the link belongs to another account",
                        )
                        .into())
                    }
                    Err(err) => return Err(err.into()),
                },
                // Links from 0.1.0, and from accounts that cannot get links signed, carry no
                // download address.
                Err(StorageError::NotConfigured) => {
                    return Err(AppError::new(
                        ErrorCode::LinkNeedsAccount,
                        "this link has no public download address; it can only be received \
                         on a device set up with the sender's OpenList account",
                    )
                    .into())
                }
                Err(err) => return Err(err.into()),
            },
        };
        let ReceivedArchive { paths, bytes } = received;
        Ok(Received {
            paths,
            bytes,
            channel: ChannelKind::OpenList,
            rtt_ms: None,
        })
    }

    pub async fn test_openlist(&self, cfg: &OpenListConfig) -> anyhow::Result<()> {
        self.check_openlist(cfg).await.map(drop)
    }

    /// Check settings before they are saved: the WebDAV folder is usable (it is created if
    /// missing), and whether the account can get public links signed.
    pub async fn check_openlist(&self, cfg: &OpenListConfig) -> anyhow::Result<OpenListCheck> {
        let backend = OpenListWebDavBackend::new(cfg)?;
        backend.test_connection().await?;
        let public_links = match backend.check_share_links().await {
            Ok(()) => true,
            Err(err) => {
                debug!(kind = err.kind(), "OpenList will not sign download links");
                false
            }
        };
        Ok(OpenListCheck {
            public_links,
            cleartext_http: backend.uses_cleartext_http(),
        })
    }
}

impl CoreState {
    pub(super) async fn run_openlist_cleanup_at(&self, now: DateTime<Utc>) -> usize {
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
        let backend = OpenListWebDavBackend::new(&self.config().openlist);
        let origin = backend.as_ref().ok().map(OpenListWebDavBackend::origin_id);
        candidates.retain(|share| cleanup_due(share, origin.as_deref(), now));

        let mut removed = 0;
        for share in candidates {
            if let Some(after) = self.clean_up_remote_copy(&backend, &share, now).await {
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

    /// Delete one share's remote copy and store the outcome. `None` if the share is gone.
    async fn clean_up_remote_copy(
        &self,
        backend: &Result<OpenListWebDavBackend, StorageError>,
        share: &ShareRecord,
        now: DateTime<Utc>,
    ) -> Option<ShareRecord> {
        let origin = share.openlist.as_ref().and_then(|o| o.origin.as_deref());
        let outcome = match (backend, share.remote_path.as_deref()) {
            (_, None) => Outcome::Gone,
            (Err(err), Some(_)) => Outcome::Abandon(Some(settings_code(err))),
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
            let Some(state) = row.openlist.as_mut() else {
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
        StorageError::NotConfigured => ErrorCode::OpenListNotConfigured,
        _ => ErrorCode::InvalidConfig,
    }
}

/// Mark a share that has just stopped as still having a copy on OpenList, before the stop
/// is stored. Whatever happens next (a failed delete, the app quitting), the copy is not
/// forgotten. Shares that were never archived to OpenList are left alone.
pub(super) fn begin_remote_cleanup(share: &mut ShareRecord) {
    if share.mode != ShareMode::OpenListArchive || share.remote_path.is_none() {
        return;
    }
    share
        .openlist
        .get_or_insert_with(OpenListShareState::default)
        .cleanup = Some(RemoteCleanup::pending());
}

fn cleanup_pending(share: &ShareRecord) -> bool {
    share.openlist.as_ref().is_some_and(|o| o.cleanup.is_some())
}

/// Whether a share's remote copy should be tried now, with `origin` the account the current
/// settings reach (`None` when OpenList is not usable).
fn cleanup_due(share: &ShareRecord, origin: Option<&str>, now: DateTime<Utc>) -> bool {
    let Some(state) = &share.openlist else {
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

/// A link may lead to this machine only if it points at the user's own OpenList server.
fn fetch_policy(own: Option<&OpenListWebDavBackend>, url: &str) -> FetchPolicy {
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
fn report_openlist_bytes(sink: &ProgressSink, stage: ProgressStage, done: u64, total: u64) {
    sink.update(|p| {
        p.stage = stage;
        p.bytes_done = done;
        p.total_bytes = total.max(done);
        p.channel = ChannelKind::OpenList;
    });
}

/// A plain (unencrypted) OpenList link is an ordinary download URL: the sender's UI hands out
/// the URL itself and a browser fetches it. Should one arrive wrapped as a ticket anyway, say
/// so without repeating the URL, which carries the OpenList signature.
pub(super) fn receive_openlist_direct() -> anyhow::Result<Received> {
    Err(AppError::new(
        ErrorCode::UnsupportedTicket,
        "plain OpenList links are downloaded in a browser, not by Lightning",
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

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
