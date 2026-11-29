//! Direct sends: the offers this device made (`outgoing_offers`) and the ones it received
//! (`incoming_offers`). The columns next to `payload_json` are copies of fields of the record,
//! kept for the queries that run often (what is due, how many are pending), and are written
//! together with it.

use super::{json_row, StateDb};
use crate::StorageError;
use chrono::{DateTime, Utc};
use lightning_proto::{IncomingOffer, IncomingState, OutgoingOffer, OutgoingState};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

const OUTGOING: &str = "outgoing_offers";
const INCOMING: &str = "incoming_offers";

const OUTGOING_FINAL: &str = "('delivered', 'refused', 'cancelled', 'expired')";
const INCOMING_FINAL: &str = "('cancelled', 'expired', 'completed')";

fn insert_outgoing(conn: &Connection, offer: &OutgoingOffer) -> Result<(), StorageError> {
    conn.execute(
        r#"
        INSERT INTO outgoing_offers
            (id, share_id, node_id, state, next_attempt_at, updated_at, payload_json, created_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        "#,
        params![
            offer.id.to_string(),
            offer.share_id.to_string(),
            offer.node_id,
            offer.state.as_str(),
            offer.next_attempt_at.map(|t| t.to_rfc3339()),
            offer.updated_at.to_rfc3339(),
            serde_json::to_string(offer)?,
            offer.created_at.to_rfc3339(),
        ],
    )?;
    Ok(())
}

fn write_outgoing(conn: &Connection, offer: &OutgoingOffer) -> Result<(), StorageError> {
    conn.execute(
        "UPDATE outgoing_offers SET state = ?2, next_attempt_at = ?3, updated_at = ?4, \
         payload_json = ?5 WHERE id = ?1",
        params![
            offer.id.to_string(),
            offer.state.as_str(),
            offer.next_attempt_at.map(|t| t.to_rfc3339()),
            offer.updated_at.to_rfc3339(),
            serde_json::to_string(offer)?,
        ],
    )?;
    Ok(())
}

fn write_incoming(conn: &Connection, offer: &IncomingOffer) -> Result<(), StorageError> {
    conn.execute(
        "UPDATE incoming_offers SET state = ?2, updated_at = ?3, payload_json = ?4 WHERE id = ?1",
        params![
            offer.id.to_string(),
            offer.state.as_str(),
            offer.updated_at.to_rfc3339(),
            serde_json::to_string(offer)?,
        ],
    )?;
    Ok(())
}

fn insert_incoming(conn: &Connection, offer: &IncomingOffer) -> Result<(), StorageError> {
    conn.execute(
        r#"
        INSERT INTO incoming_offers
            (id, node_id, remote_offer_id, share_id, state, updated_at, payload_json, created_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        "#,
        params![
            offer.id.to_string(),
            offer.node_id,
            offer.remote_offer_id.map(|id| id.to_string()),
            offer.share_id.to_string(),
            offer.state.as_str(),
            offer.updated_at.to_rfc3339(),
            serde_json::to_string(offer)?,
            offer.created_at.to_rfc3339(),
        ],
    )?;
    Ok(())
}

impl StateDb {
    fn query_offers<T: serde::de::DeserializeOwned>(
        &self,
        table: &'static str,
        sql: &str,
        args: impl rusqlite::Params,
    ) -> Result<Vec<T>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(args, json_row)?;
        self.decode_rows(table, rows)
    }

    fn read_outgoing(
        &self,
        conn: &Connection,
        id: Uuid,
    ) -> Result<Option<OutgoingOffer>, StorageError> {
        let row = conn
            .query_row(
                "SELECT id, payload_json FROM outgoing_offers WHERE id = ?1",
                params![id.to_string()],
                json_row,
            )
            .optional()?;
        Ok(row.and_then(|(id, json)| self.decode_row(OUTGOING, &id, &json)))
    }

    fn read_incoming(
        &self,
        conn: &Connection,
        id: Uuid,
    ) -> Result<Option<IncomingOffer>, StorageError> {
        let row = conn
            .query_row(
                "SELECT id, payload_json FROM incoming_offers WHERE id = ?1",
                params![id.to_string()],
                json_row,
            )
            .optional()?;
        Ok(row.and_then(|(id, json)| self.decode_row(INCOMING, &id, &json)))
    }

    pub fn insert_outgoing_offer(&self, offer: &OutgoingOffer) -> Result<(), StorageError> {
        insert_outgoing(&self.conn(), offer)
    }

    /// Change a stored offer in one transaction: `change` gets the current row and says
    /// whether it changed it. Returns the row as stored now, `None` when there is none. The
    /// ids and the node are not `change`'s to change.
    pub fn update_outgoing_offer(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut OutgoingOffer) -> bool,
    ) -> Result<Option<OutgoingOffer>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut offer) = self.read_outgoing(&tx, id)? else {
            return Ok(None);
        };
        let (share_id, node_id) = (offer.share_id, offer.node_id.clone());
        if change(&mut offer) {
            offer.id = id;
            offer.share_id = share_id;
            offer.node_id = node_id;
            write_outgoing(&tx, &offer)?;
            tx.commit()?;
        }
        Ok(Some(offer))
    }

    pub fn get_outgoing_offer(&self, id: Uuid) -> Result<Option<OutgoingOffer>, StorageError> {
        self.read_outgoing(&self.conn(), id)
    }

    /// The offer that carries `share_id`, if the share is a direct send.
    pub fn find_outgoing_offer_for_share(
        &self,
        share_id: Uuid,
    ) -> Result<Option<OutgoingOffer>, StorageError> {
        Ok(self
            .query_offers(
                OUTGOING,
                "SELECT id, payload_json FROM outgoing_offers WHERE share_id = ?1 LIMIT 1",
                params![share_id.to_string()],
            )?
            .pop())
    }

    /// Every offer made, the newest first.
    pub fn list_outgoing_offers(&self) -> Result<Vec<OutgoingOffer>, StorageError> {
        self.query_offers(
            OUTGOING,
            "SELECT id, payload_json FROM outgoing_offers ORDER BY created_at DESC",
            [],
        )
    }

    /// Offers that are not over yet, the oldest first.
    pub fn list_open_outgoing_offers(&self) -> Result<Vec<OutgoingOffer>, StorageError> {
        self.query_offers(
            OUTGOING,
            &format!(
                "SELECT id, payload_json FROM outgoing_offers WHERE state NOT IN {OUTGOING_FINAL} \
                 ORDER BY created_at"
            ),
            [],
        )
    }

    /// Queued offers whose next attempt is due at `now`, the longest waiting first.
    pub fn list_due_outgoing_offers(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<OutgoingOffer>, StorageError> {
        self.query_offers(
            OUTGOING,
            "SELECT id, payload_json FROM outgoing_offers \
             WHERE state = ?1 AND (next_attempt_at IS NULL OR next_attempt_at <= ?2) \
             ORDER BY next_attempt_at",
            params![OutgoingState::Queued.as_str(), now.to_rfc3339()],
        )
    }

    /// Forget offers that ended before `before`. Returns how many went.
    pub fn delete_final_outgoing_offers_before(
        &self,
        before: DateTime<Utc>,
    ) -> Result<usize, StorageError> {
        Ok(self.conn().execute(
            &format!(
                "DELETE FROM outgoing_offers WHERE state IN {OUTGOING_FINAL} AND updated_at < ?1"
            ),
            params![before.to_rfc3339()],
        )?)
    }

    pub fn insert_incoming_offer(&self, offer: &IncomingOffer) -> Result<(), StorageError> {
        insert_incoming(&self.conn(), offer)
    }

    /// [`update_outgoing_offer`](Self::update_outgoing_offer) for a received offer.
    pub fn update_incoming_offer(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut IncomingOffer) -> bool,
    ) -> Result<Option<IncomingOffer>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut offer) = self.read_incoming(&tx, id)? else {
            return Ok(None);
        };
        let (node_id, remote, share_id) =
            (offer.node_id.clone(), offer.remote_offer_id, offer.share_id);
        if change(&mut offer) {
            offer.id = id;
            offer.node_id = node_id;
            offer.remote_offer_id = remote;
            offer.share_id = share_id;
            write_incoming(&tx, &offer)?;
            tx.commit()?;
        }
        Ok(Some(offer))
    }

    pub fn get_incoming_offer(&self, id: Uuid) -> Result<Option<IncomingOffer>, StorageError> {
        self.read_incoming(&self.conn(), id)
    }

    /// The offer `node` made under its own id `remote_offer_id`, or for `share_id`: a
    /// sender asking again finds the request it made before.
    pub fn find_incoming_offer(
        &self,
        node: &str,
        remote_offer_id: Option<Uuid>,
        share_id: Uuid,
    ) -> Result<Option<IncomingOffer>, StorageError> {
        Ok(self
            .query_offers(
                INCOMING,
                "SELECT id, payload_json FROM incoming_offers \
                 WHERE node_id = ?1 AND (remote_offer_id = ?2 OR share_id = ?3) \
                 ORDER BY created_at DESC LIMIT 1",
                params![
                    node,
                    remote_offer_id.map(|id| id.to_string()),
                    share_id.to_string()
                ],
            )?
            .pop())
    }

    /// Every offer received, the newest first.
    pub fn list_incoming_offers(&self) -> Result<Vec<IncomingOffer>, StorageError> {
        self.query_offers(
            INCOMING,
            "SELECT id, payload_json FROM incoming_offers ORDER BY created_at DESC",
            [],
        )
    }

    pub fn list_incoming_offers_in(
        &self,
        state: IncomingState,
    ) -> Result<Vec<IncomingOffer>, StorageError> {
        self.query_offers(
            INCOMING,
            "SELECT id, payload_json FROM incoming_offers WHERE state = ?1 ORDER BY created_at",
            params![state.as_str()],
        )
    }

    /// The last `limit` offers from `node`, the newest first.
    pub fn recent_incoming_offers_from(
        &self,
        node: &str,
        limit: usize,
    ) -> Result<Vec<IncomingOffer>, StorageError> {
        self.query_offers(
            INCOMING,
            "SELECT id, payload_json FROM incoming_offers WHERE node_id = ?1 \
             ORDER BY created_at DESC LIMIT ?2",
            params![node, i64::try_from(limit).unwrap_or(i64::MAX)],
        )
    }

    /// How many offers `node` made since `since`, whatever became of them.
    pub fn count_incoming_offers_since(
        &self,
        node: &str,
        since: DateTime<Utc>,
    ) -> Result<usize, StorageError> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM incoming_offers WHERE node_id = ?1 AND created_at >= ?2",
            params![node, since.to_rfc3339()],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// How many received offers are in one of `states`, from `node` or from anyone.
    pub fn count_incoming_offers_in(
        &self,
        states: &[IncomingState],
        node: Option<&str>,
    ) -> Result<usize, StorageError> {
        let list = states
            .iter()
            .map(|state| format!("'{}'", state.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let n: i64 = self.conn().query_row(
            &format!(
                "SELECT COUNT(*) FROM incoming_offers \
                 WHERE state IN ({list}) AND (?1 IS NULL OR node_id = ?1)"
            ),
            params![node],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// Forget received offers that ended before `before`. Returns how many went.
    pub fn delete_final_incoming_offers_before(
        &self,
        before: DateTime<Utc>,
    ) -> Result<usize, StorageError> {
        Ok(self.conn().execute(
            &format!(
                "DELETE FROM incoming_offers WHERE state IN {INCOMING_FINAL} AND updated_at < ?1"
            ),
            params![before.to_rfc3339()],
        )?)
    }

    /// Drop the open requests from `node` (it was just blocked). Returns how many went.
    pub fn delete_open_incoming_offers_from(&self, node: &str) -> Result<usize, StorageError> {
        Ok(self.conn().execute(
            "DELETE FROM incoming_offers WHERE node_id = ?1 AND state IN ('pending', 'ignored', 'failed')",
            params![node],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;
    use lightning_proto::{OfferSummary, PairKind};

    fn outgoing(state: OutgoingState) -> OutgoingOffer {
        let now = Utc::now();
        OutgoingOffer {
            id: Uuid::new_v4(),
            share_id: Uuid::new_v4(),
            peer_kind: PairKind::Person,
            peer_id: Uuid::new_v4(),
            node_id: "node".into(),
            peer_name: "Anna".into(),
            name: "a.pdf".into(),
            total_bytes: 3,
            file_count: 1,
            local_path: None,
            state,
            attempts: 0,
            next_attempt_at: Some(now),
            error_code: None,
            created_at: now,
            updated_at: now,
            expires_at: now + TimeDelta::hours(24),
        }
    }

    fn incoming(node: &str, state: IncomingState) -> IncomingOffer {
        let now = Utc::now();
        IncomingOffer {
            id: Uuid::new_v4(),
            remote_offer_id: Some(Uuid::new_v4()),
            node_id: node.into(),
            peer_kind: PairKind::Person,
            peer_id: Uuid::new_v4(),
            shown_name: "Anna".into(),
            not_in_people: false,
            name_conflict: false,
            share_id: Uuid::new_v4(),
            ticket_uri: "lightning://v2/x".into(),
            summary: OfferSummary::default(),
            auto_accepted: false,
            state,
            ignored_at: None,
            error_code: None,
            local_path: None,
            created_at: now,
            updated_at: now,
            expires_at: now + TimeDelta::hours(24),
        }
    }

    #[test]
    fn outgoing_offers_are_found_by_share_and_by_when_they_are_due() {
        let db = StateDb::open_in_memory().unwrap();
        let queued = outgoing(OutgoingState::Queued);
        let mut later = outgoing(OutgoingState::Queued);
        later.next_attempt_at = Some(Utc::now() + TimeDelta::minutes(5));
        let waiting = outgoing(OutgoingState::Waiting);
        for offer in [&queued, &later, &waiting] {
            db.insert_outgoing_offer(offer).unwrap();
        }
        assert!(db.insert_outgoing_offer(&queued).is_err());

        let due = db.list_due_outgoing_offers(Utc::now()).unwrap();
        assert_eq!(
            due.iter().map(|o| o.id).collect::<Vec<_>>(),
            vec![queued.id]
        );
        assert_eq!(
            db.find_outgoing_offer_for_share(waiting.share_id)
                .unwrap()
                .unwrap()
                .id,
            waiting.id
        );
        assert_eq!(db.list_open_outgoing_offers().unwrap().len(), 3);

        // A change that declines writes nothing; one that accepts keeps the ids.
        let unchanged = db
            .update_outgoing_offer(queued.id, |offer| {
                offer.state = OutgoingState::Delivered;
                false
            })
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.state, OutgoingState::Delivered);
        assert_eq!(
            db.get_outgoing_offer(queued.id).unwrap().unwrap().state,
            OutgoingState::Queued
        );
        let done = db
            .update_outgoing_offer(queued.id, |offer| {
                offer.state = OutgoingState::Delivered;
                offer.share_id = Uuid::nil();
                true
            })
            .unwrap()
            .unwrap();
        assert_eq!(done.share_id, queued.share_id);
        assert!(db.list_due_outgoing_offers(Utc::now()).unwrap().is_empty());
        assert_eq!(db.list_open_outgoing_offers().unwrap().len(), 2);
        assert!(db
            .update_outgoing_offer(Uuid::new_v4(), |_| true)
            .unwrap()
            .is_none());

        assert_eq!(
            db.delete_final_outgoing_offers_before(Utc::now() + TimeDelta::seconds(1))
                .unwrap(),
            1
        );
        assert_eq!(db.list_outgoing_offers().unwrap().len(), 2);
    }

    #[test]
    fn incoming_offers_are_counted_per_sender_and_state() {
        let db = StateDb::open_in_memory().unwrap();
        let anna = incoming("anna", IncomingState::Pending);
        let anna_ignored = incoming("anna", IncomingState::Ignored);
        let bob = incoming("bob", IncomingState::Pending);
        for offer in [&anna, &anna_ignored, &bob] {
            db.insert_incoming_offer(offer).unwrap();
        }
        let pending = [IncomingState::Pending];
        assert_eq!(db.count_incoming_offers_in(&pending, None).unwrap(), 2);
        assert_eq!(
            db.count_incoming_offers_in(&pending, Some("anna")).unwrap(),
            1
        );
        assert_eq!(
            db.count_incoming_offers_in(
                &[IncomingState::Pending, IncomingState::Ignored],
                Some("anna")
            )
            .unwrap(),
            2
        );
        let hour_ago = Utc::now() - TimeDelta::hours(1);
        assert_eq!(db.count_incoming_offers_since("anna", hour_ago).unwrap(), 2);
        assert_eq!(db.recent_incoming_offers_from("anna", 1).unwrap().len(), 1);

        // Found again by the sender's id or by the share, only for the same sender.
        let found = db
            .find_incoming_offer("anna", anna.remote_offer_id, Uuid::new_v4())
            .unwrap()
            .unwrap();
        assert_eq!(found.id, anna.id);
        assert_eq!(
            db.find_incoming_offer("anna", None, anna_ignored.share_id)
                .unwrap()
                .unwrap()
                .id,
            anna_ignored.id
        );
        assert!(db
            .find_incoming_offer("bob", anna.remote_offer_id, anna.share_id)
            .unwrap()
            .is_none());

        assert_eq!(db.delete_open_incoming_offers_from("anna").unwrap(), 2);
        assert_eq!(db.list_incoming_offers().unwrap().len(), 1);
        db.update_incoming_offer(bob.id, |offer| {
            offer.state = IncomingState::Completed;
            true
        })
        .unwrap();
        assert_eq!(
            db.list_incoming_offers_in(IncomingState::Completed)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            db.delete_final_incoming_offers_before(Utc::now() + TimeDelta::seconds(1))
                .unwrap(),
            1
        );
    }
}
