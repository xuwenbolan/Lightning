use super::{json_row, StateDb};
use crate::StorageError;
use chrono::{DateTime, Utc};
use lightning_proto::{RemoteCleanupState, ShareRecord, ShareStatus};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use uuid::Uuid;

const TABLE: &str = "shares";

/// One node's permission to download one share. It is what makes a download count once per
/// node however often that node asks, and it outlives a restart, which the lease it stands
/// for (kept in memory by the data layer) does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareGrant {
    pub share_id: Uuid,
    pub node_id: String,
    /// When the node was counted as a download.
    pub granted_at: DateTime<Utc>,
    /// Until when the node may fetch the share's data.
    pub lease_expires_at: DateTime<Utc>,
}

impl ShareGrant {
    /// Whether the node may still fetch at `now`.
    pub fn is_live(&self, now: DateTime<Utc>) -> bool {
        now < self.lease_expires_at
    }
}

type GrantRow = (String, String, String, String);

fn grant_row(row: &Row<'_>) -> rusqlite::Result<GrantRow> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

/// A grant row with an unreadable id or time counts as absent: the node then has to be
/// authorised again, which errs on the side of the share's limits.
fn decode_grant((share_id, node_id, granted_at, lease_expires_at): GrantRow) -> Option<ShareGrant> {
    let time = |text: &str| {
        DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|t| t.with_timezone(&Utc))
    };
    Some(ShareGrant {
        share_id: share_id.parse().ok()?,
        node_id,
        granted_at: time(&granted_at)?,
        lease_expires_at: time(&lease_expires_at)?,
    })
}

const SELECT_GRANT: &str =
    "SELECT share_id, node_id, granted_at, lease_expires_at FROM share_grants";

fn read_share(
    db: &StateDb,
    conn: &Connection,
    id: Uuid,
) -> Result<Option<ShareRecord>, StorageError> {
    let row = conn
        .query_row(
            "SELECT id, payload_json FROM shares WHERE id = ?1",
            params![id.to_string()],
            json_row,
        )
        .optional()?;
    Ok(row.and_then(|(id, json)| db.decode_row(TABLE, &id, &json)))
}

fn read_grants(conn: &Connection, id: Uuid) -> Result<Vec<ShareGrant>, StorageError> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT_GRANT} WHERE share_id = ?1 ORDER BY granted_at"
    ))?;
    let rows = stmt.query_map(params![id.to_string()], grant_row)?;
    let mut grants = Vec::new();
    for row in rows {
        grants.extend(decode_grant(row?));
    }
    Ok(grants)
}

/// What [`StateDb::remove_ended_share`] did, or why it did not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareRemoval {
    Removed,
    /// There is no such link (any more), its row cannot be read, or it is a direct send.
    NotFound,
    /// The share has not ended: it has to be stopped first.
    Active,
    /// The share gave out its last download and a node that was counted may still fetch it.
    InUse,
    /// The share's cloud storage copy is still being deleted, and the row is what that works from.
    CleanupPending,
}

/// Whether `share` (with `grants`, its rows in `share_grants`) may be forgotten at `now`.
fn removal_of(share: &ShareRecord, grants: &[ShareGrant], now: DateTime<Utc>) -> ShareRemoval {
    if !share.origin.is_link() {
        return ShareRemoval::NotFound;
    }
    if share.status == ShareStatus::Active {
        return ShareRemoval::Active;
    }
    let cleanup_pending = share
        .cloud
        .as_ref()
        .and_then(|o| o.cleanup.as_ref())
        .is_some_and(|c| c.state == RemoteCleanupState::Pending);
    if cleanup_pending {
        return ShareRemoval::CleanupPending;
    }
    if grants.iter().any(|grant| grant.is_live(now)) {
        return ShareRemoval::InUse;
    }
    ShareRemoval::Removed
}

/// Delete a share's row and its grants. Part of a caller's transaction.
pub(super) fn delete_share_rows(conn: &Connection, id: &str) -> Result<(), StorageError> {
    conn.execute("DELETE FROM share_grants WHERE share_id = ?1", params![id])?;
    conn.execute("DELETE FROM shares WHERE id = ?1", params![id])?;
    Ok(())
}

fn write_share(conn: &Connection, share: &ShareRecord) -> Result<(), StorageError> {
    conn.execute(
        "UPDATE shares SET status = ?2, expires_at = ?3, payload_json = ?4 WHERE id = ?1",
        params![
            share.id.to_string(),
            serde_json::to_string(&share.status)?,
            share.policy.expires_at.map(|t| t.to_rfc3339()),
            serde_json::to_string(share)?,
        ],
    )?;
    Ok(())
}

impl StateDb {
    pub fn upsert_share(&self, share: &ShareRecord) -> Result<(), StorageError> {
        let json = serde_json::to_string(share)?;
        let status = serde_json::to_string(&share.status)?;
        let mode = serde_json::to_string(&share.mode)?;
        let expires = share.policy.expires_at.map(|t| t.to_rfc3339());
        let conn = self.conn();
        conn.execute(
            r#"
            INSERT INTO shares (id, status, mode, expires_at, payload_json, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(id) DO UPDATE SET
                status = excluded.status,
                expires_at = excluded.expires_at,
                payload_json = excluded.payload_json
            "#,
            params![
                share.id.to_string(),
                status,
                mode,
                expires,
                json,
                share.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    /// Change a stored share: read the current row, apply `change`, write it back, all in one
    /// transaction. Returns the row as stored, or `None` if there is no such share. Unlike
    /// read, modify, `upsert_share`, two of these cannot overwrite each other's change.
    /// `change` runs with the database locked: it may only edit the value it is given.
    pub fn update_share(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut ShareRecord),
    ) -> Result<Option<ShareRecord>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut share) = read_share(self, &tx, id)? else {
            return Ok(None);
        };
        change(&mut share);
        share.id = id;
        write_share(&tx, &share)?;
        tx.commit()?;
        Ok(Some(share))
    }

    /// [`update_share`](Self::update_share) for a change that depends on, or changes, what one
    /// node has been granted: `change` gets the share and that node's grant, and both are
    /// written back in the same transaction. Leaving the grant `None` removes it, setting it
    /// creates or replaces it. Returns the stored share and whatever `change` returned.
    ///
    /// This is the one place a download is counted, so that "is there room, count it, remember
    /// who" cannot be interleaved with another request for the same share.
    pub fn update_share_and_grant<T>(
        &self,
        id: Uuid,
        node_id: &str,
        change: impl FnOnce(&mut ShareRecord, &mut Option<ShareGrant>) -> T,
    ) -> Result<Option<(ShareRecord, T)>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut share) = read_share(self, &tx, id)? else {
            return Ok(None);
        };
        let key = params![id.to_string(), node_id];
        let stored = tx
            .query_row(
                &format!("{SELECT_GRANT} WHERE share_id = ?1 AND node_id = ?2"),
                key,
                grant_row,
            )
            .optional()?
            .and_then(decode_grant);
        let mut grant = stored.clone();
        let outcome = change(&mut share, &mut grant);
        share.id = id;
        write_share(&tx, &share)?;
        if grant != stored {
            match grant {
                Some(grant) => {
                    tx.execute(
                        "INSERT INTO share_grants (share_id, node_id, granted_at, lease_expires_at)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(share_id, node_id) DO UPDATE SET
                             granted_at = excluded.granted_at,
                             lease_expires_at = excluded.lease_expires_at",
                        params![
                            id.to_string(),
                            node_id,
                            grant.granted_at.to_rfc3339(),
                            grant.lease_expires_at.to_rfc3339(),
                        ],
                    )?;
                }
                None => {
                    tx.execute(
                        "DELETE FROM share_grants WHERE share_id = ?1 AND node_id = ?2",
                        key,
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(Some((share, outcome)))
    }

    /// [`update_share`](Self::update_share) for a share that is over: the change and the
    /// removal of every grant on it happen in one transaction, so no node is left holding
    /// permission for a share that no longer serves anyone.
    pub fn close_share(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut ShareRecord),
    ) -> Result<Option<ShareRecord>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut share) = read_share(self, &tx, id)? else {
            return Ok(None);
        };
        change(&mut share);
        share.id = id;
        write_share(&tx, &share)?;
        tx.execute(
            "DELETE FROM share_grants WHERE share_id = ?1",
            params![id.to_string()],
        )?;
        tx.commit()?;
        Ok(Some(share))
    }

    /// Forget an ended link: its row and whatever grants are left on it, in one transaction.
    /// Refused, with nothing changed, while the share still serves anyone (see
    /// [`ShareRemoval`]). A direct send is not a link and is never removed here: it counts as
    /// not found.
    ///
    /// Only the record goes. The caller has ended the share before (`end_share`: grants,
    /// leases and content released); this never touches the share's content or its OpenList
    /// copy.
    pub fn remove_ended_share(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<ShareRemoval, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(share) = read_share(self, &tx, id)? else {
            return Ok(ShareRemoval::NotFound);
        };
        let verdict = removal_of(&share, &read_grants(&tx, id)?, now);
        if verdict == ShareRemoval::Removed {
            delete_share_rows(&tx, &id.to_string())?;
            tx.commit()?;
        }
        Ok(verdict)
    }

    /// [`remove_ended_share`](Self::remove_ended_share) for every link that may go now and
    /// for which `in_use` (what only the caller knows: a connection still fetching it) is
    /// false. Shares that are refused stay as they are. Returns the ids of the removed ones.
    pub fn remove_ended_shares(
        &self,
        now: DateTime<Utc>,
        in_use: impl Fn(Uuid) -> bool,
    ) -> Result<Vec<Uuid>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let shares: Vec<ShareRecord> = {
            let mut stmt = tx.prepare("SELECT id, payload_json FROM shares")?;
            let rows = stmt.query_map([], json_row)?;
            self.decode_rows(TABLE, rows)?
        };
        let mut removed = Vec::new();
        for share in shares {
            if removal_of(&share, &read_grants(&tx, share.id)?, now) == ShareRemoval::Removed
                && !in_use(share.id)
            {
                delete_share_rows(&tx, &share.id.to_string())?;
                removed.push(share.id);
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn get_share_grant(
        &self,
        id: Uuid,
        node_id: &str,
    ) -> Result<Option<ShareGrant>, StorageError> {
        let conn = self.conn();
        let row = conn
            .query_row(
                &format!("{SELECT_GRANT} WHERE share_id = ?1 AND node_id = ?2"),
                params![id.to_string(), node_id],
                grant_row,
            )
            .optional()?;
        Ok(row.and_then(decode_grant))
    }

    /// Every node that has been granted `id`, oldest first.
    pub fn list_share_grants(&self, id: Uuid) -> Result<Vec<ShareGrant>, StorageError> {
        read_grants(&self.conn(), id)
    }

    /// The shares that have at least one grant: the ones the periodic sweep has to look at.
    pub fn list_granted_share_ids(&self) -> Result<Vec<Uuid>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT DISTINCT share_id FROM share_grants")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.extend(row?.parse::<Uuid>().ok());
        }
        Ok(ids)
    }

    /// Forget the grants on `id` whose lease ran out by `now`. Returns how many went.
    pub fn delete_lapsed_share_grants(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<usize, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lapsed: Vec<ShareGrant> = read_grants(&tx, id)?
            .into_iter()
            .filter(|grant| !grant.is_live(now))
            .collect();
        for grant in &lapsed {
            tx.execute(
                "DELETE FROM share_grants WHERE share_id = ?1 AND node_id = ?2",
                params![id.to_string(), grant.node_id],
            )?;
        }
        tx.commit()?;
        Ok(lapsed.len())
    }

    pub fn get_share(&self, id: Uuid) -> Result<Option<ShareRecord>, StorageError> {
        read_share(self, &self.conn(), id)
    }

    pub fn list_shares(&self) -> Result<Vec<ShareRecord>, StorageError> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT id, payload_json FROM shares ORDER BY created_at DESC")?;
        let rows = stmt.query_map([], json_row)?;
        self.decode_rows(TABLE, rows)
    }

    /// The shares in `status`, newest first. Filtered by the indexed `status` column, so the
    /// periodic rounds that look at active shares cost the same however long the history is.
    pub fn list_shares_with_status(
        &self,
        status: ShareStatus,
    ) -> Result<Vec<ShareRecord>, StorageError> {
        let conn = self.conn();
        // The column holds the status as JSON (`"active"`), as `upsert_share` writes it.
        let mut stmt = conn.prepare(
            "SELECT id, payload_json FROM shares WHERE status = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![serde_json::to_string(&status)?], json_row)?;
        let shares: Vec<ShareRecord> = self.decode_rows(TABLE, rows)?;
        // The payload is what the rest of the code reads; a row whose column disagrees with
        // it (never written that way, but cheap to rule out) is not in `status`.
        Ok(shares.into_iter().filter(|s| s.status == status).collect())
    }

    pub fn list_active_shares(&self) -> Result<Vec<ShareRecord>, StorageError> {
        self.list_shares_with_status(ShareStatus::Active)
    }

    pub fn list_expired_active_shares(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<ShareRecord>, StorageError> {
        Ok(self
            .list_active_shares()?
            .into_iter()
            .filter(|s| s.policy.is_expired(now) || s.policy.is_exhausted(s.downloads))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;
    use lightning_proto::{ShareControlScope, ShareMode, SharePolicy};

    fn share(policy: SharePolicy) -> ShareRecord {
        ShareRecord {
            id: Uuid::new_v4(),
            mode: ShareMode::P2pSeeding,
            control_scope: ShareControlScope::LightningEnforced,
            name: "a.txt".into(),
            source_paths: vec![],
            total_bytes: 1,
            file_count: 1,
            policy,
            downloads: 0,
            status: ShareStatus::Active,
            share_uri: "lightning://v2/x".into(),
            blob_hash: None,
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

    fn grant(share_id: Uuid, node: &str, lease_expires_at: DateTime<Utc>) -> ShareGrant {
        ShareGrant {
            share_id,
            node_id: node.into(),
            granted_at: Utc::now(),
            lease_expires_at,
        }
    }

    #[test]
    fn a_download_is_counted_and_its_grant_stored_in_one_step() {
        let db = StateDb::open_in_memory().unwrap();
        let record = share(SharePolicy::default());
        db.upsert_share(&record).unwrap();
        let until = Utc::now() + TimeDelta::minutes(10);

        let (stored, counted) = db
            .update_share_and_grant(record.id, "node-a", |share, slot| {
                assert!(slot.is_none());
                share.downloads += 1;
                *slot = Some(grant(share.id, "node-a", until));
                true
            })
            .unwrap()
            .unwrap();
        assert!(counted);
        assert_eq!(stored.downloads, 1);
        let kept = db.get_share_grant(record.id, "node-a").unwrap().unwrap();
        assert_eq!(kept.lease_expires_at, until);
        assert!(kept.is_live(Utc::now()));
        assert!(db.get_share_grant(record.id, "node-b").unwrap().is_none());

        // The same node again: the closure sees its grant and can leave everything alone.
        let (stored, seen) = db
            .update_share_and_grant(record.id, "node-a", |_, slot| slot.clone())
            .unwrap()
            .unwrap();
        assert_eq!(stored.downloads, 1);
        assert_eq!(seen, Some(kept.clone()));
        assert_eq!(db.list_share_grants(record.id).unwrap(), vec![kept]);

        // Clearing the slot removes the grant.
        db.update_share_and_grant(record.id, "node-a", |_, slot| *slot = None)
            .unwrap();
        assert!(db.list_share_grants(record.id).unwrap().is_empty());

        // No share, no grant: nothing is created for an id that does not exist.
        let missing = Uuid::new_v4();
        let outcome = db
            .update_share_and_grant(missing, "node-a", |_, slot| {
                *slot = Some(grant(missing, "node-a", until));
            })
            .unwrap();
        assert!(outcome.is_none());
        assert!(db.get_share_grant(missing, "node-a").unwrap().is_none());
    }

    /// Many threads, one free slot: the read, the check and the write are one transaction, so
    /// exactly one of them finds the slot free.
    #[test]
    fn concurrent_counting_never_exceeds_the_limit() {
        let db = StateDb::open_in_memory().unwrap();
        let record = share(SharePolicy {
            burn_after_read: true,
            ..Default::default()
        });
        db.upsert_share(&record).unwrap();
        let until = Utc::now() + TimeDelta::minutes(10);

        let winners: usize = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|i| {
                    let db = db.clone();
                    let id = record.id;
                    scope.spawn(move || {
                        let node = format!("node-{i}");
                        db.update_share_and_grant(id, &node, |share, slot| {
                            if share.policy.is_exhausted(share.downloads) {
                                return false;
                            }
                            share.downloads += 1;
                            *slot = Some(grant(id, &node, until));
                            true
                        })
                        .unwrap()
                        .unwrap()
                        .1
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| usize::from(h.join().unwrap()))
                .sum()
        });
        assert_eq!(winners, 1);
        assert_eq!(db.get_share(record.id).unwrap().unwrap().downloads, 1);
        assert_eq!(db.list_share_grants(record.id).unwrap().len(), 1);
    }

    #[test]
    fn closing_a_share_drops_its_grants_and_only_its_own() {
        let db = StateDb::open_in_memory().unwrap();
        let (ended, other) = (share(SharePolicy::default()), share(SharePolicy::default()));
        let until = Utc::now() + TimeDelta::minutes(10);
        for record in [&ended, &other] {
            db.upsert_share(record).unwrap();
            for node in ["node-a", "node-b"] {
                db.update_share_and_grant(record.id, node, |_, slot| {
                    *slot = Some(grant(record.id, node, until));
                })
                .unwrap();
            }
        }
        let mut granted = db.list_granted_share_ids().unwrap();
        granted.sort();
        let mut both = vec![ended.id, other.id];
        both.sort();
        assert_eq!(granted, both);

        let stored = db
            .close_share(ended.id, |share| share.status = ShareStatus::Revoked)
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, ShareStatus::Revoked);
        assert_eq!(
            db.get_share(ended.id).unwrap().unwrap().status,
            ShareStatus::Revoked
        );
        assert!(db.list_share_grants(ended.id).unwrap().is_empty());
        assert_eq!(db.list_share_grants(other.id).unwrap().len(), 2);
        assert_eq!(db.list_granted_share_ids().unwrap(), vec![other.id]);
        assert!(db.close_share(Uuid::new_v4(), |_| {}).unwrap().is_none());
    }

    #[test]
    fn only_grants_whose_lease_ran_out_are_forgotten() {
        let db = StateDb::open_in_memory().unwrap();
        let record = share(SharePolicy::default());
        db.upsert_share(&record).unwrap();
        let now = Utc::now();
        for (node, until) in [
            ("lapsed", now - TimeDelta::seconds(1)),
            ("live", now + TimeDelta::minutes(5)),
        ] {
            db.update_share_and_grant(record.id, node, |_, slot| {
                *slot = Some(grant(record.id, node, until));
            })
            .unwrap();
        }
        assert_eq!(db.delete_lapsed_share_grants(record.id, now).unwrap(), 1);
        let left = db.list_share_grants(record.id).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].node_id, "live");
    }

    #[test]
    fn listing_by_status_follows_every_way_a_share_changes() {
        let db = StateDb::open_in_memory().unwrap();
        let active = share(SharePolicy::default());
        let revoked = ShareRecord {
            status: ShareStatus::Revoked,
            ..share(SharePolicy::default())
        };
        let later = share(SharePolicy::default());
        for record in [&active, &revoked, &later] {
            db.upsert_share(record).unwrap();
        }
        let ids = |status| -> Vec<Uuid> {
            let mut ids: Vec<Uuid> = db
                .list_shares_with_status(status)
                .unwrap()
                .into_iter()
                .map(|s| s.id)
                .collect();
            ids.sort();
            ids
        };
        let mut both = vec![active.id, later.id];
        both.sort();
        assert_eq!(ids(ShareStatus::Active), both);
        assert_eq!(ids(ShareStatus::Revoked), vec![revoked.id]);

        db.update_share(later.id, |s| s.status = ShareStatus::Completed)
            .unwrap();
        db.close_share(active.id, |s| s.status = ShareStatus::Expired)
            .unwrap();
        assert!(db.list_active_shares().unwrap().is_empty());
        assert_eq!(ids(ShareStatus::Completed), vec![later.id]);
        assert_eq!(ids(ShareStatus::Expired), vec![active.id]);
    }

    /// Write a grant for `node` on `id` with the given lease end.
    fn put_grant(db: &StateDb, id: Uuid, node: &str, until: DateTime<Utc>) {
        db.update_share_and_grant(id, node, |_, slot| *slot = Some(grant(id, node, until)))
            .unwrap()
            .unwrap();
    }

    fn cleanup(state: RemoteCleanupState) -> Option<lightning_proto::CloudShareState> {
        Some(lightning_proto::CloudShareState {
            origin: None,
            public_link: true,
            cleanup: Some(lightning_proto::RemoteCleanup {
                state,
                attempts: 1,
                last_error: None,
                next_attempt_at: None,
            }),
        })
    }

    #[test]
    fn an_ended_link_is_forgotten_with_its_grants_and_nothing_else_is() {
        let db = StateDb::open_in_memory().unwrap();
        let now = Utc::now();
        let with = |status, change: &dyn Fn(&mut ShareRecord)| {
            let mut record = share(SharePolicy::default());
            record.status = status;
            change(&mut record);
            db.upsert_share(&record).unwrap();
            record
        };
        let active = with(ShareStatus::Active, &|_| {});
        let revoked = with(ShareStatus::Revoked, &|_| {});
        let expired = with(ShareStatus::Expired, &|_| {});
        // Used up, and the node that was counted may still fetch it.
        let in_use = with(ShareStatus::Completed, &|_| {});
        put_grant(&db, in_use.id, "node-a", now + TimeDelta::minutes(5));
        // Used up, and that node's time is over: only the lapsed grant is left.
        let spent = with(ShareStatus::Completed, &|_| {});
        put_grant(&db, spent.id, "node-b", now - TimeDelta::minutes(5));
        let cloud_pending = with(ShareStatus::Revoked, &|s| {
            s.cloud = cleanup(RemoteCleanupState::Pending)
        });
        let cloud_abandoned = with(ShareStatus::Revoked, &|s| {
            s.cloud = cleanup(RemoteCleanupState::Abandoned)
        });
        let direct = with(ShareStatus::Revoked, &|s| {
            s.origin = lightning_proto::ShareOrigin::DirectSend {
                peer_kind: lightning_proto::PairKind::Device,
                peer_id: Uuid::new_v4(),
            };
            s.audience_node_id = Some("node-c".into());
        });

        let remove = |id| db.remove_ended_share(id, now).unwrap();
        assert_eq!(remove(active.id), ShareRemoval::Active);
        assert_eq!(remove(in_use.id), ShareRemoval::InUse);
        assert_eq!(remove(cloud_pending.id), ShareRemoval::CleanupPending);
        assert_eq!(remove(direct.id), ShareRemoval::NotFound);
        assert_eq!(remove(Uuid::new_v4()), ShareRemoval::NotFound);
        for refused in [&active, &in_use, &cloud_pending, &direct] {
            assert!(db.get_share(refused.id).unwrap().is_some());
        }
        assert_eq!(db.list_share_grants(in_use.id).unwrap().len(), 1);

        assert_eq!(remove(spent.id), ShareRemoval::Removed);
        assert!(db.get_share(spent.id).unwrap().is_none());
        assert!(db.list_share_grants(spent.id).unwrap().is_empty());
        assert_eq!(remove(spent.id), ShareRemoval::NotFound);

        // All at once: the rest of what may go goes, the refused ones stay.
        // What the caller says is still being fetched stays too.
        let mut removed = db.remove_ended_shares(now, |id| id == expired.id).unwrap();
        removed.sort();
        let mut expected = vec![revoked.id, cloud_abandoned.id];
        expected.sort();
        assert_eq!(removed, expected);
        assert_eq!(
            db.remove_ended_shares(now, |_| false).unwrap(),
            [expired.id]
        );
        let mut left: Vec<Uuid> = db.list_shares().unwrap().iter().map(|s| s.id).collect();
        left.sort();
        let mut kept = vec![active.id, in_use.id, cloud_pending.id, direct.id];
        kept.sort();
        assert_eq!(left, kept);
        assert!(db.remove_ended_shares(now, |_| false).unwrap().is_empty());
    }
}
