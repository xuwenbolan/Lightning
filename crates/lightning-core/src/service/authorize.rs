//! Whether a peer may download a share, and how a share stops being served.
//!
//! A share's row in the database and the leases the data layer holds for it are two halves of
//! one state, and requests that change it arrive concurrently: every control connection runs
//! on its own task. So every transition takes one gate, [`SharesState`]'s, around both
//! halves: counting a download and granting its lease on one side, ending a share and
//! purging its leases on the other. With the gate held, a revoke can neither be overwritten
//! by an authorisation that was already under way nor be followed by a lease for it.
//!
//! The rules the gate enforces:
//! - A download is counted once per node. The node may ask again (after a failure, to
//!   resume, after a restart of either side) without being counted again and without its
//!   lease lasting any longer than it was first given.
//! - A share that has given out its last download is `Completed` from that moment: nobody
//!   new gets in. The nodes that were counted keep their lease until it runs out or their
//!   download is delivered; then the share is over for good.
//! - A lease never outlasts the share: it ends at the share's expiry at the latest, and
//!   with the share when that is revoked.
//! - If the database cannot be read or written, the answer is no.

use super::password_throttle::{Failure, PasswordThrottle};
use super::serving::ServingState;
use crate::error::ErrorCode;
use crate::events::AppEvent;
use crate::state::CoreState;
use chrono::{DateTime, TimeDelta, Utc};
use lightning_proto::{ControlMessage, ShareRecord, ShareStatus};
use lightning_storage::{ShareGrant, ShareRemoval, StorageError};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;
use tokio::sync::Semaphore;
use tracing::warn;
use uuid::Uuid;

/// Every lease lasts at least this long: time to connect, and to come back after a failure.
const LEASE_BASE: TimeDelta = TimeDelta::minutes(10);
/// On top of that, the time the share takes at this rate, so that a large download on a slow
/// link can still be resumed near its end. A lease is not what keeps a running transfer
/// alive, only what lets a node start or restart one.
const LEASE_BYTES_PER_SECOND: u64 = 128 * 1024;
/// And never longer than this, however large the share.
const LEASE_MAX: TimeDelta = TimeDelta::hours(24);

/// Passwords checked at once. Each check holds an Argon2 memory block and a blocking thread;
/// the rest wait their turn instead of taking the machine with them.
const PASSWORD_CHECKS_AT_ONCE: usize = 2;

/// What the shares feature keeps in [`CoreState`].
pub(crate) struct SharesState {
    /// Held around every change to a share's status or download count together with the
    /// lease change that belongs to it. Never held across an `await`.
    gate: Mutex<()>,
    passwords: PasswordThrottle,
    password_checks: Semaphore,
    pub(crate) serving: ServingState,
}

impl Default for SharesState {
    fn default() -> Self {
        Self {
            gate: Mutex::new(()),
            passwords: PasswordThrottle::default(),
            password_checks: Semaphore::new(PASSWORD_CHECKS_AT_ONCE),
            serving: ServingState::default(),
        }
    }
}

impl SharesState {
    fn gate(&self) -> MutexGuard<'_, ()> {
        // The gate guards no data of its own: a panic while it was held left the database
        // transaction rolled back and at worst a lease too few.
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Why a download request is turned away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    NotFound,
    Expired,
    Revoked,
    LimitReached,
    /// The share failed on this side (its files are gone).
    Inactive,
    /// Not a share that is fetched over P2P.
    NoBlob,
    PasswordRequired,
    WrongPassword,
    TooManyAttempts,
    /// The database could not be asked, so nothing can be allowed.
    Unavailable,
}

impl Refusal {
    fn code(self) -> ErrorCode {
        match self {
            Self::NotFound | Self::Inactive | Self::NoBlob => ErrorCode::ShareNotFound,
            Self::Expired => ErrorCode::ShareExpired,
            Self::Revoked => ErrorCode::ShareRevoked,
            Self::LimitReached => ErrorCode::DownloadLimitReached,
            Self::PasswordRequired => ErrorCode::PasswordRequired,
            Self::WrongPassword => ErrorCode::WrongPassword,
            Self::TooManyAttempts => ErrorCode::TooManyAttempts,
            Self::Unavailable => ErrorCode::PeerRefused,
        }
    }

    /// The text that goes with the code. 0.1.0 receivers have nothing else and match on it
    /// (`ErrorCode::from_peer_reason`), so the wording of the reasons they know is frozen.
    fn reason(self) -> &'static str {
        match self {
            Self::NotFound => "share not found",
            Self::Expired => "share has expired",
            Self::Revoked => "share has been revoked",
            Self::LimitReached => "download limit reached",
            Self::Inactive => "share is no longer active",
            Self::NoBlob => "share blob unavailable",
            Self::PasswordRequired => "password required",
            Self::WrongPassword => "invalid password",
            Self::TooManyAttempts => "too many password attempts",
            Self::Unavailable => "the sender could not check this share",
        }
    }

    fn reply(self) -> ControlMessage {
        ControlMessage::refused(self.code().as_str(), self.reason())
    }

    /// How a share that is no longer served turns a request away.
    fn for_ended(status: ShareStatus) -> Option<Self> {
        match status {
            ShareStatus::Active | ShareStatus::Completed => None,
            ShareStatus::Expired => Some(Self::Expired),
            ShareStatus::Revoked => Some(Self::Revoked),
            ShareStatus::Failed => Some(Self::Inactive),
        }
    }
}

/// What the gate decided about one request.
enum Decision {
    /// The node may fetch until `lease_until`.
    Allow {
        lease_until: DateTime<Utc>,
    },
    Refuse(Refusal),
}

/// Until when a node that is counted now may fetch `share`.
fn lease_deadline(share: &ShareRecord, now: DateTime<Utc>) -> DateTime<Utc> {
    let transfer_secs = share.total_bytes / LEASE_BYTES_PER_SECOND;
    let transfer = i64::try_from(transfer_secs)
        .ok()
        .and_then(TimeDelta::try_seconds)
        .unwrap_or(LEASE_MAX);
    let window = LEASE_BASE.checked_add(&transfer).unwrap_or(LEASE_MAX);
    let until = now + window.min(LEASE_MAX);
    match share.policy.expires_at {
        Some(expiry) => until.min(expiry),
        None => until,
    }
}

/// The data layer counts in `Instant`s; the database remembers wall-clock times.
fn instant_of(deadline: DateTime<Utc>, now: DateTime<Utc>) -> Instant {
    Instant::now() + (deadline - now).to_std().unwrap_or_default()
}

/// The status a share has after it ended as `wanted`. The owner's revoke always shows; any
/// other end only applies to a share that had not ended yet, so that a share keeps saying
/// how it ended first.
fn ended_as(current: ShareStatus, wanted: ShareStatus) -> ShareStatus {
    match (current, wanted) {
        (_, ShareStatus::Revoked) | (ShareStatus::Active, _) => wanted,
        (current, _) => current,
    }
}

/// The decision itself. Runs inside the database transaction that stores its outcome, with
/// the gate held: `share` and `grant` are the rows as they are now.
/// Whether `node` is someone a share is for. A direct send is for its audience alone, and
/// to anyone else it does not exist.
fn is_for(share: &ShareRecord, node: &str) -> bool {
    share
        .audience_node_id
        .as_deref()
        .is_none_or(|audience| audience == node)
}

fn decide(
    share: &mut ShareRecord,
    grant: &mut Option<ShareGrant>,
    node: &str,
    now: DateTime<Utc>,
) -> Decision {
    if !is_for(share, node) {
        return Decision::Refuse(Refusal::NotFound);
    }
    // Looked at before the password was checked too, but that was a while ago: the owner
    // may have revoked meanwhile, and another node may have taken the last download.
    if let Some(refusal) = Refusal::for_ended(share.status) {
        return Decision::Refuse(refusal);
    }
    if share.policy.is_expired(now) {
        return Decision::Refuse(Refusal::Expired);
    }
    if share.blob_hash.is_none() {
        return Decision::Refuse(Refusal::NoBlob);
    }
    if let Some(held) = grant.as_ref().filter(|held| held.is_live(now)) {
        // Counted before, and its lease still runs: the same lease again, to the same
        // deadline. Asking again must not be a way to make a one-time link last.
        return Decision::Allow {
            lease_until: held.lease_expires_at,
        };
    }
    if share.status == ShareStatus::Completed {
        return Decision::Refuse(Refusal::LimitReached);
    }
    let lease_until = lease_deadline(share, now);
    match grant {
        // Counted before, lease run out, and the share still takes downloads: a node is
        // counted once, so it gets a new lease without using up another download.
        Some(held) => held.lease_expires_at = lease_until,
        None => {
            if share.policy.is_exhausted(share.downloads) {
                share.status = ShareStatus::Completed;
                return Decision::Refuse(Refusal::LimitReached);
            }
            share.downloads += 1;
            if share.policy.is_exhausted(share.downloads) {
                // The last one. Closed to everyone new from this transaction on; the
                // nodes that were counted finish on the leases they hold.
                share.status = ShareStatus::Completed;
            }
            *grant = Some(ShareGrant {
                share_id: share.id,
                node_id: node.to_owned(),
                granted_at: now,
                lease_expires_at: lease_until,
            });
        }
    }
    Decision::Allow { lease_until }
}

impl CoreState {
    /// A peer asks to download a share: check it against the share's policy and, if it passes,
    /// grant that peer a data-layer lease for the share's blobs.
    pub(crate) async fn authorize_share(
        &self,
        remote_node_id: &str,
        share_id: Uuid,
        password: Option<String>,
    ) -> ControlMessage {
        match self.check_request(remote_node_id, share_id, password).await {
            Ok(()) => self.admit(remote_node_id, share_id),
            Err(refusal) => refusal.reply(),
        }
    }

    /// What `node` may learn about `share_id` before it decides to download it (a
    /// `ShareDescription`): whether it can be downloaded and, for a share without a
    /// password, what it is. Counts nothing, grants nothing, and asks for no password; a
    /// share that is not for `node` (a direct send to someone else) does not exist to it.
    pub(crate) fn describe_share(&self, node: &str, share_id: Uuid) -> ControlMessage {
        let refused = |refusal: Refusal| ControlMessage::ShareDescription {
            code: Some(refusal.code().as_str().to_owned()),
            sender: None,
            requires_password: false,
            name: None,
            total_bytes: None,
            file_count: None,
            expires_at: None,
        };
        let share = match self.db.get_share(share_id) {
            Ok(Some(share)) if is_for(&share, node) => share,
            Ok(_) => return refused(Refusal::NotFound),
            Err(err) => {
                warn!(%err, %share_id, "could not look up a share to describe it");
                return refused(Refusal::Unavailable);
            }
        };
        let now = Utc::now();
        let refusal = Refusal::for_ended(share.status)
            .or_else(|| share.policy.is_expired(now).then_some(Refusal::Expired))
            .or_else(|| share.blob_hash.is_none().then_some(Refusal::NoBlob))
            .or_else(|| {
                // Used up: still open to a node that was counted and may still fetch it.
                let counted = || {
                    self.db
                        .get_share_grant(share_id, node)
                        .ok()
                        .flatten()
                        .is_some_and(|grant| grant.is_live(now))
                };
                (share.status == ShareStatus::Completed && !counted())
                    .then_some(Refusal::LimitReached)
            });
        if let Some(refusal) = refusal {
            return refused(refusal);
        }
        let open = !share.policy.requires_password();
        ControlMessage::ShareDescription {
            code: None,
            sender: self.own_peer_info(),
            requires_password: !open,
            name: open.then(|| share.name.clone()),
            total_bytes: open.then_some(share.total_bytes),
            file_count: open.then_some(share.file_count),
            expires_at: share.policy.expires_at,
        }
    }

    /// Everything that can be said without the gate: whether the share is there at all, and
    /// whether the request comes with the right password. Cheap checks first, so that a
    /// share that is over costs no password hashing.
    async fn check_request(
        &self,
        node: &str,
        share_id: Uuid,
        password: Option<String>,
    ) -> Result<(), Refusal> {
        let unavailable = |err: StorageError| {
            warn!(%err, %share_id, "could not look up a share for a download request");
            Refusal::Unavailable
        };
        let share = self
            .db
            .get_share(share_id)
            .map_err(unavailable)?
            .filter(|share| is_for(share, node))
            .ok_or(Refusal::NotFound)?;
        if let Some(refusal) = Refusal::for_ended(share.status) {
            return Err(refusal);
        }
        let now = Utc::now();
        if share.policy.is_expired(now) {
            // Noticed here before the periodic sweep got to it.
            if let Err(err) = self.end_share(share_id, ShareStatus::Expired) {
                warn!(%err, %share_id, "could not record that a share expired");
            }
            return Err(Refusal::Expired);
        }
        if share.status == ShareStatus::Completed {
            // Used up: only a node that was counted, and whose lease still runs, gets
            // further than this.
            let grant = self
                .db
                .get_share_grant(share_id, node)
                .map_err(unavailable)?;
            if !grant.is_some_and(|grant| grant.is_live(now)) {
                return Err(Refusal::LimitReached);
            }
        }
        match share.policy.password_hash {
            Some(expected) => {
                self.check_password(share_id, node, expected, password)
                    .await
            }
            None => Ok(()),
        }
    }

    async fn check_password(
        &self,
        share_id: Uuid,
        node: &str,
        expected_hash: String,
        password: Option<String>,
    ) -> Result<(), Refusal> {
        // A blank password field arrives as an empty string. Neither is a guess.
        let Some(password) = password.filter(|password| !password.is_empty()) else {
            return Err(Refusal::PasswordRequired);
        };
        let attempt = self
            .shares
            .passwords
            .begin(share_id, node, Instant::now())
            .map_err(|_| Refusal::TooManyAttempts)?;
        let correct = {
            let _slot = self.shares.password_checks.acquire().await;
            // Argon2 takes tens of milliseconds by design: not on a runtime worker.
            tokio::task::spawn_blocking(move || {
                lightning_crypto::verify_password(&password, &expected_hash)
            })
            .await
            .unwrap_or(false)
        };
        if attempt.finish(correct, Instant::now()) == Failure::ShareThrottled {
            warn!(
                %share_id,
                "repeated wrong passwords for a share; further attempts are being spaced out"
            );
        }
        if correct {
            Ok(())
        } else {
            Err(Refusal::WrongPassword)
        }
    }

    /// The part under the gate: decide on the share as it is now, store the decision, and
    /// grant the lease that goes with a yes.
    fn admit(&self, node: &str, share_id: Uuid) -> ControlMessage {
        let now = Utc::now();
        let _gate = self.shares.gate();
        let mut before = None;
        let outcome = self
            .db
            .update_share_and_grant(share_id, node, |share, grant| {
                before = Some((share.status, share.downloads));
                decide(share, grant, node, now)
            });
        let (share, decision) = match outcome {
            Ok(Some(decided)) => decided,
            Ok(None) => return Refusal::NotFound.reply(),
            Err(err) => {
                // Nothing was stored, so nothing is granted.
                warn!(%err, %share_id, "could not record a download; refusing it");
                return Refusal::Unavailable.reply();
            }
        };
        if before != Some((share.status, share.downloads)) {
            self.announce_share(&share);
        }
        match decision {
            Decision::Refuse(refusal) => {
                if refusal == Refusal::Expired {
                    if let Err(err) = self.end_share_gated(share_id, ShareStatus::Expired) {
                        warn!(%err, %share_id, "could not record that a share expired");
                    }
                }
                refusal.reply()
            }
            Decision::Allow { lease_until } => {
                let leased = share.blob_hash.as_deref().is_some_and(|hash| {
                    self.authorizer.grant_lease_str(
                        node,
                        hash,
                        share_id,
                        instant_of(lease_until, now),
                    )
                });
                if !leased {
                    // The stored hash is not one: there is nothing this share could serve.
                    return Refusal::NoBlob.reply();
                }
                let remaining = share
                    .policy
                    .effective_max_downloads()
                    .map(|max| max.saturating_sub(share.downloads));
                ControlMessage::authorized(remaining, share.total_bytes, share.file_count)
            }
        }
    }

    /// Stop serving a share: its status, the grants and leases given out for it, and the
    /// transfers running on those leases all end as one step. Every way a share ends goes
    /// through here: the owner revoking it (`Revoked`), its time running out (`Expired`),
    /// its files being gone (`Failed`), and the last cleanup of a share that gave out all
    /// its downloads (`Completed`).
    ///
    /// Returns the share as stored, `None` if there is no such share. `status` is how the
    /// share ends unless it had already ended otherwise; a revoke always shows.
    pub(crate) fn end_share(
        &self,
        id: Uuid,
        status: ShareStatus,
    ) -> Result<Option<ShareRecord>, StorageError> {
        let _gate = self.shares.gate();
        self.end_share_gated(id, status)
    }

    fn end_share_gated(
        &self,
        id: Uuid,
        status: ShareStatus,
    ) -> Result<Option<ShareRecord>, StorageError> {
        let mut changed = false;
        let stored = self.db.close_share(id, |share| {
            let next = ended_as(share.status, status);
            changed = next != share.status;
            share.status = next;
        });
        // Whatever the database said. Someone wanted this share to stop: at the very least
        // it stops handing out data.
        self.authorizer.revoke_scope(id);
        let stored = stored?;
        if let (Some(share), true) = (&stored, changed) {
            self.announce_share(share);
        }
        Ok(stored)
    }

    /// Tell the frontend about a change to a link. Direct sends are not links and show
    /// through their offers (`OffersUpdated`) instead.
    pub(crate) fn announce_share(&self, share: &ShareRecord) {
        if share.origin.is_link() {
            let _ = self.events.send(AppEvent::ShareUpdated(share.clone()));
        }
    }

    /// Forget the record of a link that has ended, with whatever grants are left on it.
    /// Refused while the share still serves anyone: it is active, a node it counted may
    /// still fetch it, or a connection is still fetching it. With the gate held, so no
    /// authorisation is under way meanwhile; an ended share gives out nothing anyway, and
    /// once the row is gone a node asking for it gets the same answer as for a share that
    /// never existed. Direct sends are never forgotten here (`NotFound`).
    ///
    /// The share went through [`end_share`](Self::end_share) when it ended: grants, leases
    /// and (in the caller) its content were let go then. The leases are dropped again here
    /// all the same, which costs nothing.
    pub(crate) fn forget_ended_share(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<ShareRemoval, StorageError> {
        let _gate = self.shares.gate();
        if self.authorizer.is_serving(id) {
            return Ok(ShareRemoval::InUse);
        }
        let removal = self.db.remove_ended_share(id, now)?;
        if removal == ShareRemoval::Removed {
            self.authorizer.revoke_scope(id);
        }
        Ok(removal)
    }

    /// [`forget_ended_share`](Self::forget_ended_share) for every ended link that may go.
    /// Returns the ids of the forgotten ones.
    pub(crate) fn forget_ended_shares(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<Uuid>, StorageError> {
        let _gate = self.shares.gate();
        let removed = self
            .db
            .remove_ended_shares(now, |id| self.authorizer.is_serving(id))?;
        for id in &removed {
            self.authorizer.revoke_scope(*id);
        }
        Ok(removed)
    }

    /// `node` has received `share_id` in full. Its lease has done what it was for, so it
    /// ends now instead of at its deadline; for a share that gave out its last download
    /// this is what makes the link really used up once it has been used.
    pub(crate) fn delivery_finished(&self, share_id: Uuid, node: &str) {
        let now = Utc::now();
        let _gate = self.shares.gate();
        let closed = self
            .db
            .update_share_and_grant(share_id, node, |share, grant| {
                if let Some(grant) = grant {
                    grant.lease_expires_at = grant.lease_expires_at.min(now);
                }
                share.status
            });
        self.authorizer.revoke_lease(share_id, node);
        match closed {
            Ok(Some((_, ShareStatus::Completed))) => {
                if let Err(err) = self.end_if_spent(share_id, now) {
                    warn!(%err, %share_id, "could not close a share after its last delivery");
                }
            }
            Ok(_) => {}
            Err(err) => warn!(%err, %share_id, "could not record a delivery"),
        }
    }

    /// End a used-up share once nobody is left who could still fetch it. Gate held.
    fn end_if_spent(&self, id: Uuid, now: DateTime<Utc>) -> Result<(), StorageError> {
        let waiting = self
            .db
            .list_share_grants(id)?
            .iter()
            .any(|grant| grant.is_live(now));
        if !waiting && !self.authorizer.is_serving(id) {
            self.end_share_gated(id, ShareStatus::Completed)?;
        }
        Ok(())
    }

    /// Housekeeping for the grants handed out so far, run with the periodic expiry sweep:
    /// used-up shares that nobody can fetch any more are ended, and grants that have run
    /// out are forgotten where nothing depends on them.
    pub(crate) fn sweep_share_grants(&self) -> Result<(), StorageError> {
        let now = Utc::now();
        for id in self.db.list_granted_share_ids()? {
            let _gate = self.shares.gate();
            let Some(share) = self.db.get_share(id)? else {
                // No such share (any more): its grants allow nothing, and go as they lapse.
                self.db.delete_lapsed_share_grants(id, now)?;
                continue;
            };
            match share.status {
                // A share with a download limit needs its grants: they are what keeps a
                // node from being counted twice. One without only counts for show, so
                // there the table is kept from growing with every node that ever asked.
                ShareStatus::Active if share.policy.effective_max_downloads().is_none() => {
                    self.db.delete_lapsed_share_grants(id, now)?;
                }
                ShareStatus::Active => {}
                ShareStatus::Completed if share.policy.is_expired(now) => {
                    self.end_share_gated(id, ShareStatus::Completed)?;
                }
                ShareStatus::Completed => self.end_if_spent(id, now)?,
                // Ended, and still has grants: not ended through `end_share`. Finish it.
                ended @ (ShareStatus::Expired | ShareStatus::Revoked | ShareStatus::Failed) => {
                    self.end_share_gated(id, ended)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_proto::{ShareControlScope, ShareMode, SharePolicy};

    fn share(policy: SharePolicy, total_bytes: u64) -> ShareRecord {
        ShareRecord {
            id: Uuid::new_v4(),
            mode: ShareMode::P2pSeeding,
            control_scope: ShareControlScope::LightningEnforced,
            name: "a.bin".into(),
            source_paths: vec![],
            total_bytes,
            file_count: 1,
            policy,
            downloads: 0,
            status: ShareStatus::Active,
            share_uri: "lightning://v2/x".into(),
            blob_hash: Some("hash".into()),
            remote_path: None,
            encryption: None,
            created_at: Utc::now(),
            origin: Default::default(),
            audience_node_id: None,
            skipped_entries: 0,
            storage_id: None,
            cloud: None,
        }
    }

    #[test]
    fn a_lease_is_as_long_as_the_share_needs_and_never_longer_than_the_share() {
        let now = Utc::now();
        let window =
            |bytes: u64, policy: SharePolicy| lease_deadline(&share(policy, bytes), now) - now;
        let unlimited = SharePolicy::default;

        // Small shares: the base, not the hour every lease used to last.
        assert_eq!(window(0, unlimited()), LEASE_BASE);
        assert_eq!(
            window(10 * 1024 * 1024, unlimited()),
            LEASE_BASE + TimeDelta::seconds(80)
        );
        // Large ones get the time they take on a slow link, up to a day.
        let gib = 1024 * 1024 * 1024;
        assert_eq!(
            window(4 * gib, unlimited()),
            LEASE_BASE + TimeDelta::seconds(32_768)
        );
        assert_eq!(window(500 * gib, unlimited()), LEASE_MAX);
        assert_eq!(window(u64::MAX, unlimited()), LEASE_MAX);

        // Never past the share's own end.
        let soon = SharePolicy {
            expires_at: Some(now + TimeDelta::seconds(90)),
            ..Default::default()
        };
        assert_eq!(window(4 * gib, soon), TimeDelta::seconds(90));
        let later = SharePolicy {
            expires_at: Some(now + TimeDelta::days(7)),
            ..Default::default()
        };
        assert_eq!(window(0, later), LEASE_BASE);
    }

    #[test]
    fn a_share_keeps_the_way_it_ended_first_except_for_a_revoke() {
        use ShareStatus::*;
        assert_eq!(ended_as(Active, Expired), Expired);
        assert_eq!(ended_as(Active, Completed), Completed);
        assert_eq!(ended_as(Active, Failed), Failed);
        // Used up, then its time ran out: it was used up.
        assert_eq!(ended_as(Completed, Expired), Completed);
        assert_eq!(ended_as(Expired, Completed), Expired);
        assert_eq!(ended_as(Revoked, Expired), Revoked);
        // The owner's revoke shows whatever came before.
        for current in [Active, Completed, Expired, Failed, Revoked] {
            assert_eq!(ended_as(current, Revoked), Revoked);
        }
    }

    #[test]
    fn the_decision_counts_a_node_once_and_closes_the_share_with_its_last_download() {
        let now = Utc::now();
        let mut once = share(
            SharePolicy {
                burn_after_read: true,
                ..Default::default()
            },
            1,
        );
        let allowed = |decision: Decision| match decision {
            Decision::Allow { lease_until } => Some(lease_until),
            Decision::Refuse(_) => None,
        };
        let refused = |decision: Decision| match decision {
            Decision::Refuse(refusal) => Some(refusal),
            Decision::Allow { .. } => None,
        };

        let mut alice = None;
        let first = allowed(decide(&mut once, &mut alice, "alice", now)).unwrap();
        assert_eq!((once.downloads, once.status), (1, ShareStatus::Completed));
        assert_eq!(alice.as_ref().unwrap().lease_expires_at, first);

        // The same node, a minute later: allowed, not counted, the same deadline.
        let later = now + TimeDelta::minutes(1);
        let again = allowed(decide(&mut once, &mut alice, "alice", later)).unwrap();
        assert_eq!(again, first);
        assert_eq!(once.downloads, 1);

        // Anyone else is too late, and is not remembered.
        let mut bob = None;
        assert_eq!(
            refused(decide(&mut once, &mut bob, "bob", later)),
            Some(Refusal::LimitReached)
        );
        assert!(bob.is_none());

        // Once the lease has run out, the link is used up for the first node too.
        let after = first + TimeDelta::seconds(1);
        assert_eq!(
            refused(decide(&mut once, &mut alice, "alice", after)),
            Some(Refusal::LimitReached)
        );

        // A share with downloads left: a counted node whose lease ran out gets a new
        // lease without using another download.
        let mut three = share(
            SharePolicy {
                max_downloads: Some(3),
                ..Default::default()
            },
            1,
        );
        let mut carol = None;
        let first = allowed(decide(&mut three, &mut carol, "carol", now)).unwrap();
        let after = first + TimeDelta::seconds(1);
        let renewed = allowed(decide(&mut three, &mut carol, "carol", after)).unwrap();
        assert!(renewed > first);
        assert_eq!((three.downloads, three.status), (1, ShareStatus::Active));

        // Ended shares refuse whoever asks, grant or not.
        three.status = ShareStatus::Revoked;
        assert_eq!(
            refused(decide(&mut three, &mut carol, "carol", after)),
            Some(Refusal::Revoked)
        );
        three.status = ShareStatus::Active;
        three.policy.expires_at = Some(now);
        assert_eq!(
            refused(decide(&mut three, &mut carol, "carol", after)),
            Some(Refusal::Expired)
        );
    }

    #[test]
    fn refusals_keep_the_wording_old_receivers_match_on() {
        for refusal in [
            Refusal::NotFound,
            Refusal::Expired,
            Refusal::Revoked,
            Refusal::LimitReached,
            Refusal::PasswordRequired,
            Refusal::WrongPassword,
        ] {
            // What a 0.1.0 receiver makes of the text is what the code says.
            assert_eq!(
                ErrorCode::from_peer_reason(refusal.reason()),
                refusal.code(),
                "{refusal:?}"
            );
        }
        for refusal in [Refusal::TooManyAttempts, Refusal::Inactive, Refusal::NoBlob] {
            let ControlMessage::AuthorizeResponse {
                allowed,
                reason,
                code,
                ..
            } = refusal.reply()
            else {
                panic!("a refusal is an authorize response");
            };
            assert!(!allowed);
            assert_eq!(
                ErrorCode::from_peer(code.as_deref(), &reason.unwrap()),
                refusal.code()
            );
        }
    }
}
