//! Bridge outbox: files queued on the desktop for a phone to download.

use super::{json_row, StateDb};
use crate::StorageError;
use lightning_proto::OutboxItem;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

const TABLE: &str = "bridge_outbox";

impl StateDb {
    /// Queue a new item. Later changes go through [`update_outbox`](Self::update_outbox),
    /// which cannot bring a removed item back.
    pub fn insert_outbox(&self, item: &OutboxItem) -> Result<(), StorageError> {
        let json = serde_json::to_string(item)?;
        let conn = self.conn();
        conn.execute(
            r#"
            INSERT INTO bridge_outbox (id, target_device_id, payload_json, created_at)
            VALUES (?1, ?2, ?3, ?4)
            "#,
            params![
                item.id.to_string(),
                item.target_device_id.to_string(),
                json,
                item.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    /// Change a queued item: read the current row, apply `change`, write it back, all in one
    /// transaction. Returns the row as stored, or `None` if the item is no longer queued.
    /// `change` runs with the database locked: it may only edit the value it is given.
    pub fn update_outbox(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut OutboxItem),
    ) -> Result<Option<OutboxItem>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                "SELECT id, payload_json FROM bridge_outbox WHERE id = ?1",
                params![id.to_string()],
                json_row,
            )
            .optional()?;
        let Some(mut item) =
            row.and_then(|(id, json)| self.decode_row::<OutboxItem>(TABLE, &id, &json))
        else {
            return Ok(None);
        };
        change(&mut item);
        item.id = id;
        tx.execute(
            "UPDATE bridge_outbox SET target_device_id = ?2, payload_json = ?3 WHERE id = ?1",
            params![
                id.to_string(),
                item.target_device_id.to_string(),
                serde_json::to_string(&item)?,
            ],
        )?;
        tx.commit()?;
        Ok(Some(item))
    }

    /// Queued items, newest first; only those for `target` when given.
    pub fn list_outbox(&self, target: Option<Uuid>) -> Result<Vec<OutboxItem>, StorageError> {
        let conn = self.conn();
        match target {
            Some(id) => {
                let mut stmt = conn.prepare(
                    "SELECT id, payload_json FROM bridge_outbox WHERE target_device_id = ?1 ORDER BY created_at DESC",
                )?;
                let rows = stmt.query_map(params![id.to_string()], json_row)?;
                self.decode_rows(TABLE, rows)
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT id, payload_json FROM bridge_outbox ORDER BY created_at DESC",
                )?;
                let rows = stmt.query_map([], json_row)?;
                self.decode_rows(TABLE, rows)
            }
        }
    }

    pub fn get_outbox(&self, id: Uuid) -> Result<Option<OutboxItem>, StorageError> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT id, payload_json FROM bridge_outbox WHERE id = ?1",
                params![id.to_string()],
                json_row,
            )
            .optional()?;
        Ok(row.and_then(|(id, json)| self.decode_row(TABLE, &id, &json)))
    }

    pub fn delete_outbox(&self, id: Uuid) -> Result<bool, StorageError> {
        let conn = self.conn();
        let n = conn.execute(
            "DELETE FROM bridge_outbox WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn outbox_is_scoped_per_device() {
        let db = StateDb::open_in_memory().unwrap();
        let phone_a = Uuid::new_v4();
        let phone_b = Uuid::new_v4();
        let item = |target: Uuid, name: &str| OutboxItem {
            id: Uuid::new_v4(),
            target_device_id: target,
            name: name.into(),
            size_bytes: 3,
            path: "/tmp/x".into(),
            is_temp_archive: false,
            downloads: 0,
            last_downloaded_at: None,
            created_at: Utc::now(),
        };
        let a = item(phone_a, "a.txt");
        db.insert_outbox(&a).unwrap();
        db.insert_outbox(&item(phone_b, "b.txt")).unwrap();

        assert_eq!(db.list_outbox(None).unwrap().len(), 2);
        let only_a = db.list_outbox(Some(phone_a)).unwrap();
        assert_eq!(only_a, vec![a.clone()]);

        let stored = db.update_outbox(a.id, |item| item.downloads += 1).unwrap();
        assert_eq!(stored.unwrap().downloads, 1);
        assert_eq!(db.get_outbox(a.id).unwrap().unwrap().downloads, 1);

        assert!(db.delete_outbox(a.id).unwrap());
        assert!(db.get_outbox(a.id).unwrap().is_none());
        assert!(!db.delete_outbox(a.id).unwrap());
    }

    #[test]
    fn counting_a_download_cannot_bring_back_a_removed_item() {
        let db = StateDb::open_in_memory().unwrap();
        let item = OutboxItem {
            id: Uuid::new_v4(),
            target_device_id: Uuid::new_v4(),
            name: "a.txt".into(),
            size_bytes: 3,
            path: "/tmp/x".into(),
            is_temp_archive: false,
            downloads: 0,
            last_downloaded_at: None,
            created_at: Utc::now(),
        };
        db.insert_outbox(&item).unwrap();

        // The phone starts a download while the user removes the item on the desktop.
        assert!(db.delete_outbox(item.id).unwrap());
        let stored = db.update_outbox(item.id, |i| i.downloads += 1).unwrap();
        assert!(stored.is_none());
        assert!(db.list_outbox(None).unwrap().is_empty());
    }
}
