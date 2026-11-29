use super::{json_row, StateDb};
use crate::StorageError;
use lightning_proto::TransferProgressEvent;
use rusqlite::{params, OptionalExtension, TransactionBehavior};

const TABLE: &str = "transfers";

/// What [`StateDb::remove_finished_transfer`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferRemoval {
    Removed,
    /// There is no such transfer (any more), or its row cannot be read.
    NotFound,
    /// The transfer is still running: it has to be cancelled first.
    NotFinished,
}

impl StateDb {
    pub fn upsert_transfer(&self, event: &TransferProgressEvent) -> Result<(), StorageError> {
        let json = serde_json::to_string(event)?;
        let conn = self.conn();
        conn.execute(
            r#"
            INSERT INTO transfers (id, payload_json, updated_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(id) DO UPDATE SET
                payload_json = excluded.payload_json,
                updated_at = excluded.updated_at
            "#,
            params![
                event.task_id.to_string(),
                json,
                event.updated_at.to_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// Apply `change` to every transfer that is not in a terminal state and store the result.
    /// Returns how many rows were changed. `change` runs with the database locked: it may
    /// only edit the value it is given.
    pub fn update_unfinished_transfers(
        &self,
        mut change: impl FnMut(&mut TransferProgressEvent),
    ) -> Result<usize, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let unfinished: Vec<TransferProgressEvent> = {
            let mut stmt = tx.prepare("SELECT id, payload_json FROM transfers")?;
            let rows = stmt.query_map([], json_row)?;
            self.decode_rows::<TransferProgressEvent>(TABLE, rows)?
                .into_iter()
                .filter(|transfer| !transfer.state.is_terminal())
                .collect()
        };
        for mut transfer in unfinished.iter().cloned() {
            let id = transfer.task_id;
            change(&mut transfer);
            tx.execute(
                "UPDATE transfers SET payload_json = ?2, updated_at = ?3 WHERE id = ?1",
                params![
                    id.to_string(),
                    serde_json::to_string(&transfer)?,
                    transfer.updated_at.to_rfc3339(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(unfinished.len())
    }

    /// Forget a transfer. Returns whether there was one.
    pub fn remove_transfer(&self, task_id: uuid::Uuid) -> Result<bool, StorageError> {
        let removed = self.conn().execute(
            "DELETE FROM transfers WHERE id = ?1",
            params![task_id.to_string()],
        )?;
        Ok(removed > 0)
    }

    /// Forget a transfer the user no longer wants listed, if it has ended. A running one is
    /// left alone: its owner would write the row again with its next state.
    pub fn remove_finished_transfer(
        &self,
        task_id: uuid::Uuid,
    ) -> Result<TransferRemoval, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = task_id.to_string();
        let json: Option<String> = tx
            .query_row(
                "SELECT payload_json FROM transfers WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(transfer) =
            json.and_then(|json| self.decode_row::<TransferProgressEvent>(TABLE, &id, &json))
        else {
            return Ok(TransferRemoval::NotFound);
        };
        if !transfer.state.is_terminal() {
            return Ok(TransferRemoval::NotFinished);
        }
        tx.execute("DELETE FROM transfers WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(TransferRemoval::Removed)
    }

    /// Forget every transfer that has ended. Running ones, and rows this version cannot
    /// read, stay. Returns how many rows were deleted.
    pub fn remove_finished_transfers(&self) -> Result<usize, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let doomed: Vec<String> = {
            let mut stmt = tx.prepare("SELECT id, payload_json FROM transfers")?;
            let rows = stmt.query_map([], json_row)?;
            let mut doomed = Vec::new();
            for row in rows {
                let (id, json) = row?;
                let finished = self
                    .decode_row::<TransferProgressEvent>(TABLE, &id, &json)
                    .is_some_and(|transfer| transfer.state.is_terminal());
                if finished {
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

    pub fn list_transfers(&self, limit: usize) -> Result<Vec<TransferProgressEvent>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT id, payload_json FROM transfers ORDER BY updated_at DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], json_row)?;
        self.decode_rows(TABLE, rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_proto::{TransferDirection, TransferState};

    #[test]
    fn only_unfinished_transfers_are_swept() {
        let db = StateDb::open_in_memory().unwrap();
        let running = TransferProgressEvent::started(TransferDirection::Receive, "running.bin");
        let mut paused = TransferProgressEvent::started(TransferDirection::Send, "paused.bin");
        paused.state = TransferState::Paused;
        let done =
            TransferProgressEvent::started(TransferDirection::Receive, "done.bin").completed(10);
        let failed = TransferProgressEvent::started(TransferDirection::Receive, "failed.bin")
            .failed("wrong_password", "invalid password");
        for transfer in [&running, &paused, &done, &failed] {
            db.upsert_transfer(transfer).unwrap();
        }

        let swept = db
            .update_unfinished_transfers(|t| *t = t.clone().failed("interrupted", "interrupted"))
            .unwrap();
        assert_eq!(swept, 2);

        let state_of = |name: &str| {
            let all = db.list_transfers(10).unwrap();
            let row = all.into_iter().find(|t| t.name == name).unwrap();
            (row.state, row.error_code)
        };
        let interrupted = (TransferState::Failed, Some("interrupted".to_string()));
        assert_eq!(state_of("running.bin"), interrupted);
        assert_eq!(state_of("paused.bin"), interrupted);
        assert_eq!(state_of("done.bin"), (TransferState::Completed, None));
        // An earlier failure keeps its own reason.
        assert_eq!(
            state_of("failed.bin"),
            (TransferState::Failed, Some("wrong_password".to_string()))
        );

        // Nothing left to sweep the second time.
        assert_eq!(db.update_unfinished_transfers(|_| ()).unwrap(), 0);

        assert!(db.remove_transfer(done.task_id).unwrap());
        assert!(!db.remove_transfer(done.task_id).unwrap());
        assert!(db
            .list_transfers(10)
            .unwrap()
            .iter()
            .all(|t| t.task_id != done.task_id));
    }

    #[test]
    fn only_finished_transfers_are_removed_by_hand() {
        let db = StateDb::open_in_memory().unwrap();
        let running = TransferProgressEvent::started(TransferDirection::Receive, "running.bin");
        let mut queued = TransferProgressEvent::started(TransferDirection::Send, "queued.bin");
        queued.state = TransferState::Queued;
        let done =
            TransferProgressEvent::started(TransferDirection::Receive, "done.bin").completed(10);
        let failed = TransferProgressEvent::started(TransferDirection::Send, "failed.bin")
            .failed("timeout", "timed out");
        let cancelled =
            TransferProgressEvent::started(TransferDirection::Receive, "cancelled.bin").cancelled();
        for transfer in [&running, &queued, &done, &failed, &cancelled] {
            db.upsert_transfer(transfer).unwrap();
        }

        assert_eq!(
            db.remove_finished_transfer(running.task_id).unwrap(),
            TransferRemoval::NotFinished
        );
        assert_eq!(
            db.remove_finished_transfer(done.task_id).unwrap(),
            TransferRemoval::Removed
        );
        assert_eq!(
            db.remove_finished_transfer(done.task_id).unwrap(),
            TransferRemoval::NotFound
        );
        assert_eq!(
            db.remove_finished_transfer(uuid::Uuid::new_v4()).unwrap(),
            TransferRemoval::NotFound
        );

        // The failed and the cancelled one go; the running and the queued one stay.
        assert_eq!(db.remove_finished_transfers().unwrap(), 2);
        let mut left: Vec<String> = db
            .list_transfers(10)
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        left.sort();
        assert_eq!(left, ["queued.bin", "running.bin"]);
        assert_eq!(db.remove_finished_transfers().unwrap(), 0);
    }
}
