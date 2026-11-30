//! How long history is kept. Without this the transfers and shares tables only ever grew,
//! and every listing and every 60 s share sweep read all of it.

use super::{json_row, StateDb};
use crate::StorageError;
use chrono::{DateTime, Utc};
use lightning_proto::{ShareRecord, ShareStatus, TransferProgressEvent};
use rusqlite::{params, TransactionBehavior};

impl StateDb {
    /// Delete finished transfers that were last updated before `older_than`, and all but the
    /// `keep_newest` most recent finished ones. Transfers still running are never touched.
    /// Returns how many rows were deleted.
    pub fn prune_transfers(
        &self,
        older_than: DateTime<Utc>,
        keep_newest: usize,
    ) -> Result<usize, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let doomed: Vec<String> = {
            let mut stmt =
                tx.prepare("SELECT id, payload_json FROM transfers ORDER BY updated_at DESC")?;
            let rows = stmt.query_map([], json_row)?;
            let mut finished = 0usize;
            let mut doomed = Vec::new();
            for row in rows {
                let (id, json) = row?;
                // A row this version cannot read is left alone: it may be a newer
                // version's, and it is not in the way.
                let Some(transfer) =
                    self.decode_row::<TransferProgressEvent>("transfers", &id, &json)
                else {
                    continue;
                };
                if !transfer.state.is_terminal() {
                    continue;
                }
                finished += 1;
                if finished > keep_newest || transfer.updated_at < older_than {
                    doomed.push(id);
                }
            }
            doomed
        };
        for id in &doomed {
            tx.execute("DELETE FROM transfers WHERE id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(doomed.len())
    }

    /// Delete shares that ended (stopped, expired, used up, failed) and were created before
    /// `older_than`, and whose expiry, if any, is also before it. A share whose OpenList
    /// copy still has to be deleted is kept: its row is what the cleanup works from and what
    /// tells the user the file may still be online. Returns how many rows were deleted.
    pub fn prune_ended_shares(&self, older_than: DateTime<Utc>) -> Result<usize, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let doomed: Vec<String> = {
            let mut stmt = tx.prepare("SELECT id, payload_json FROM shares")?;
            let rows = stmt.query_map([], json_row)?;
            let mut doomed = Vec::new();
            for row in rows {
                let (id, json) = row?;
                let Some(share) = self.decode_row::<ShareRecord>("shares", &id, &json) else {
                    continue;
                };
                let ended = share.status != ShareStatus::Active;
                let old = share.created_at < older_than
                    && share.policy.expires_at.is_none_or(|at| at < older_than);
                let cleanup_due = share.cloud.as_ref().is_some_and(|o| o.cleanup.is_some());
                if ended && old && !cleanup_due {
                    doomed.push(id);
                }
            }
            doomed
        };
        for id in &doomed {
            super::shares::delete_share_rows(&tx, id)?;
        }
        tx.commit()?;
        Ok(doomed.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use lightning_proto::{
        CloudShareState, RemoteCleanup, RemoteCleanupState, ShareControlScope, ShareMode,
        SharePolicy, TransferDirection,
    };
    use uuid::Uuid;

    fn transfer_at(name: &str, at: DateTime<Utc>, finished: bool) -> TransferProgressEvent {
        let mut t = TransferProgressEvent::started(TransferDirection::Receive, name);
        if finished {
            t = t.completed(1);
        }
        t.updated_at = at;
        t
    }

    fn names(db: &StateDb) -> Vec<String> {
        let mut names: Vec<_> = db
            .list_transfers(1000)
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        names.sort();
        names
    }

    #[test]
    fn old_and_excess_finished_transfers_go_running_ones_stay() {
        let db = StateDb::open_in_memory().unwrap();
        let now = Utc::now();
        for (name, age_days, finished) in [
            ("ancient-done", 200, true),
            ("ancient-running", 200, false),
            ("old-done", 20, true),
            ("recent-1", 3, true),
            ("recent-2", 2, true),
            ("recent-3", 1, true),
        ] {
            db.upsert_transfer(&transfer_at(name, now - Duration::days(age_days), finished))
                .unwrap();
        }

        assert_eq!(
            db.prune_transfers(now - Duration::days(90), 1000).unwrap(),
            1
        );
        assert_eq!(
            names(&db),
            [
                "ancient-running",
                "old-done",
                "recent-1",
                "recent-2",
                "recent-3"
            ]
        );
        // Keeping only the two newest finished ones.
        assert_eq!(db.prune_transfers(now - Duration::days(90), 2).unwrap(), 2);
        assert_eq!(names(&db), ["ancient-running", "recent-2", "recent-3"]);
        assert_eq!(db.prune_transfers(now - Duration::days(90), 2).unwrap(), 0);
    }

    fn share(status: ShareStatus, created_days_ago: i64, cleanup: bool) -> ShareRecord {
        let now = Utc::now();
        ShareRecord {
            id: Uuid::new_v4(),
            mode: ShareMode::P2pSeeding,
            control_scope: ShareControlScope::LightningEnforced,
            name: format!("{status:?}-{created_days_ago}-{cleanup}"),
            source_paths: vec![],
            total_bytes: 1,
            file_count: 1,
            policy: SharePolicy::default(),
            downloads: 0,
            status,
            share_uri: "lightning://v2/x".into(),
            blob_hash: None,
            remote_path: None,
            encryption: None,
            created_at: now - Duration::days(created_days_ago),
            origin: Default::default(),
            audience_node_id: None,
            skipped_entries: 0,
            storage_id: None,
            cloud: cleanup.then_some(CloudShareState {
                origin: None,
                public_link: true,
                cleanup: Some(RemoteCleanup {
                    state: RemoteCleanupState::Pending,
                    attempts: 3,
                    last_error: None,
                    next_attempt_at: None,
                }),
            }),
        }
    }

    #[test]
    fn ended_shares_go_after_a_while_but_not_active_ones_or_pending_cleanups() {
        let db = StateDb::open_in_memory().unwrap();
        let now = Utc::now();
        let mut long_lived = share(ShareStatus::Revoked, 60, false);
        long_lived.policy.expires_at = Some(now - Duration::days(1));
        for s in [
            share(ShareStatus::Active, 400, false),
            share(ShareStatus::Revoked, 60, false),
            share(ShareStatus::Expired, 60, false),
            share(ShareStatus::Revoked, 60, true),
            share(ShareStatus::Revoked, 2, false),
            long_lived,
        ] {
            db.upsert_share(&s).unwrap();
        }
        assert_eq!(db.prune_ended_shares(now - Duration::days(30)).unwrap(), 2);
        let mut left: Vec<_> = db
            .list_shares()
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "Active-400-false",
                "Revoked-2-false",
                "Revoked-60-false",
                "Revoked-60-true"
            ]
        );
    }
}
