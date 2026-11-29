use super::{json_row, StateDb};
use crate::StorageError;
use lightning_proto::TransferProgressEvent;
use rusqlite::{params, TransactionBehavior};

const TABLE: &str = "transfers";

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
}
