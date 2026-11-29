use super::{json_row, StateDb};
use crate::StorageError;
use lightning_proto::ClipboardItem;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

const TABLE: &str = "clipboard_history";

/// What the unpinned history may hold in total (stored JSON, so a little more than the text).
/// The count limit is a setting; this keeps a few large copies from growing the database
/// to gigabytes when that setting is high. Pinned entries are the user's and are never pruned.
pub const MAX_CLIPBOARD_HISTORY_BYTES: u64 = 32 * 1024 * 1024;

/// Newest first, in the order entries were added on this machine (see migration 3). `rowid`
/// breaks ties between rows written by a version that did not set `seq`.
const NEWEST_FIRST: &str = "seq DESC, rowid DESC";

impl StateDb {
    /// Add an entry as the newest one, drop older unpinned entries with the same content, and
    /// prune the unpinned history to `max_unpinned` entries and [`MAX_CLIPBOARD_HISTORY_BYTES`].
    pub fn insert_clipboard(
        &self,
        item: &ClipboardItem,
        max_unpinned: usize,
    ) -> Result<(), StorageError> {
        let json = serde_json::to_string(item)?;
        let mut conn = self.conn();
        // One transaction: a crash or a failed prune cannot leave the new entry next to its
        // duplicate, or the history over its limit.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            r#"
            INSERT INTO clipboard_history
                (id, content_hash, pinned, payload_json, created_at, seq, payload_bytes)
            VALUES (?1, ?2, ?3, ?4, ?5,
                    (SELECT COALESCE(MAX(seq), 0) + 1 FROM clipboard_history), ?6)
            ON CONFLICT(id) DO UPDATE SET
                pinned = excluded.pinned,
                payload_json = excluded.payload_json,
                seq = excluded.seq,
                payload_bytes = excluded.payload_bytes
            "#,
            params![
                item.id.to_string(),
                item.content_hash,
                i32::from(item.pinned),
                json,
                item.created_at.to_rfc3339(),
                i64::try_from(json.len()).unwrap_or(i64::MAX),
            ],
        )?;
        // Copying the same content again moves it to the top instead of piling up duplicates.
        tx.execute(
            "DELETE FROM clipboard_history WHERE content_hash = ?1 AND id != ?2 AND pinned = 0",
            params![item.content_hash, item.id.to_string()],
        )?;
        prune(&tx, max_unpinned)?;
        tx.commit()?;
        Ok(())
    }

    /// Apply the history limits now (after the setting was lowered). Returns how many entries
    /// were removed.
    pub fn prune_clipboard(&self, max_unpinned: usize) -> Result<usize, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = prune(&tx, max_unpinned)?;
        tx.commit()?;
        Ok(removed)
    }

    /// Hash of the most recently added clipboard entry (pinned or not), if any.
    pub fn latest_clipboard_hash(&self) -> Result<Option<String>, StorageError> {
        let conn = self.conn();
        let hash = conn
            .query_row(
                &format!(
                    "SELECT content_hash FROM clipboard_history ORDER BY {NEWEST_FIRST} LIMIT 1"
                ),
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(hash)
    }

    /// The most recently added entry, pinned or not: the latest copy, not the top of the
    /// history list (which shows pinned entries first).
    pub fn latest_clipboard(&self) -> Result<Option<ClipboardItem>, StorageError> {
        let conn = self.conn();
        let row = conn
            .query_row(
                &format!(
                    "SELECT id, payload_json FROM clipboard_history ORDER BY {NEWEST_FIRST} LIMIT 1"
                ),
                [],
                json_row,
            )
            .optional()?;
        Ok(row.and_then(|(id, json)| self.decode_row(TABLE, &id, &json)))
    }

    /// Up to `limit` entries, pinned ones first, then newest first.
    pub fn list_clipboard(&self, limit: usize) -> Result<Vec<ClipboardItem>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, payload_json FROM clipboard_history \
             ORDER BY pinned DESC, {NEWEST_FIRST} LIMIT ?1"
        ))?;
        let rows = stmt.query_map(params![sql_limit(limit)], json_row)?;
        self.decode_rows(TABLE, rows)
    }

    /// The whole history as the setting allows it: every pinned entry, then the newest
    /// `max_unpinned` unpinned ones. Rows beyond the limit that are still stored (the setting
    /// was just lowered) are not shown.
    pub fn list_clipboard_history(
        &self,
        max_unpinned: usize,
    ) -> Result<Vec<ClipboardItem>, StorageError> {
        let conn = self.conn();
        let mut items = {
            let mut stmt = conn.prepare(&format!(
                "SELECT id, payload_json FROM clipboard_history WHERE pinned != 0 \
                 ORDER BY {NEWEST_FIRST}"
            ))?;
            let rows = stmt.query_map([], json_row)?;
            self.decode_rows(TABLE, rows)?
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT id, payload_json FROM clipboard_history WHERE pinned = 0 \
             ORDER BY {NEWEST_FIRST} LIMIT ?1"
        ))?;
        let rows = stmt.query_map(params![sql_limit(max_unpinned)], json_row)?;
        items.extend(self.decode_rows::<ClipboardItem>(TABLE, rows)?);
        Ok(items)
    }

    pub fn set_clipboard_pinned(&self, id: Uuid, pinned: bool) -> Result<bool, StorageError> {
        let mut conn = self.conn();
        // Read and write in one transaction, so a concurrent change to the row is not lost.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                "SELECT id, payload_json FROM clipboard_history WHERE id = ?1",
                params![id.to_string()],
                json_row,
            )
            .optional()?;
        let Some(mut item) =
            row.and_then(|(id, json)| self.decode_row::<ClipboardItem>(TABLE, &id, &json))
        else {
            return Ok(false);
        };
        item.pinned = pinned;
        let updated = serde_json::to_string(&item)?;
        tx.execute(
            "UPDATE clipboard_history SET pinned = ?1, payload_json = ?2, payload_bytes = ?3 \
             WHERE id = ?4",
            params![
                i32::from(pinned),
                updated,
                i64::try_from(updated.len()).unwrap_or(i64::MAX),
                id.to_string()
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn delete_clipboard(&self, id: Uuid) -> Result<ClipboardRemoval, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let latest = latest_id(&tx)?;
        let n = tx.execute(
            "DELETE FROM clipboard_history WHERE id = ?1",
            params![id.to_string()],
        )?;
        tx.commit()?;
        let id_text = id.to_string();
        Ok(ClipboardRemoval {
            removed: if n > 0 { vec![id] } else { Vec::new() },
            latest_removed: n > 0 && latest.as_deref() == Some(id_text.as_str()),
        })
    }

    /// Delete every entry that is not pinned, in one transaction. Pinned entries stay.
    /// Returns the ids of the deleted entries, and whether the latest entry was one of them
    /// (read in the same transaction, so a copy recorded meanwhile cannot be mistaken for it).
    pub fn clear_clipboard_history(&self) -> Result<ClipboardRemoval, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let latest = latest_id(&tx)?;
        let ids: Vec<String> = {
            let mut stmt = tx.prepare("SELECT id FROM clipboard_history WHERE pinned = 0")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<_, _>>()?
        };
        tx.execute("DELETE FROM clipboard_history WHERE pinned = 0", [])?;
        tx.commit()?;
        let latest_removed = latest.is_some_and(|latest| ids.contains(&latest));
        // An id this version cannot read is gone all the same; it is just not reported.
        Ok(ClipboardRemoval {
            removed: ids.iter().filter_map(|id| id.parse().ok()).collect(),
            latest_removed,
        })
    }
}

/// What a deletion from the clipboard history removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipboardRemoval {
    /// The ids of the deleted entries.
    pub removed: Vec<Uuid>,
    /// Whether the latest entry (pinned or not, see [`StateDb::latest_clipboard`]) was among
    /// them, as it was when they were deleted.
    pub latest_removed: bool,
}

/// The id of the most recently added entry, as stored.
fn latest_id(conn: &Connection) -> Result<Option<String>, StorageError> {
    Ok(conn
        .query_row(
            &format!("SELECT id FROM clipboard_history ORDER BY {NEWEST_FIRST} LIMIT 1"),
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
}

/// Drop unpinned entries beyond `max_unpinned` and beyond [`MAX_CLIPBOARD_HISTORY_BYTES`],
/// oldest first. The newest entry always stays.
fn prune(conn: &Connection, max_unpinned: usize) -> Result<usize, StorageError> {
    let by_count = conn.execute(
        &format!(
            "DELETE FROM clipboard_history WHERE pinned = 0 AND id NOT IN ( \
                 SELECT id FROM clipboard_history WHERE pinned = 0 \
                 ORDER BY {NEWEST_FIRST} LIMIT ?1)"
        ),
        params![sql_limit(max_unpinned.max(1))],
    )?;
    let by_size = conn.execute(
        &format!(
            "DELETE FROM clipboard_history WHERE id IN ( \
                 SELECT id FROM ( \
                     SELECT id, \
                         SUM(payload_bytes) \
                             OVER (ORDER BY {NEWEST_FIRST} ROWS UNBOUNDED PRECEDING) AS total, \
                         ROW_NUMBER() OVER (ORDER BY {NEWEST_FIRST}) AS n \
                     FROM clipboard_history WHERE pinned = 0) \
                 WHERE total > ?1 AND n > 1)"
        ),
        params![i64::try_from(MAX_CLIPBOARD_HISTORY_BYTES).unwrap_or(i64::MAX)],
    )?;
    Ok(by_count + by_size)
}

fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lightning_proto::ClipboardKind;

    fn item(text: &str) -> ClipboardItem {
        ClipboardItem {
            id: Uuid::new_v4(),
            kind: ClipboardKind::Text,
            content_hash: format!("hash-{text}"),
            text: Some(text.into()),
            image_b64: None,
            file_name: None,
            size_bytes: text.len() as u64,
            source_device_id: "dev".into(),
            source_device_name: "Desk".into(),
            pinned: false,
            created_at: Utc::now(),
        }
    }

    /// The insert, the de-duplication and the pruning are one write: when a later step
    /// fails, the new entry is not left behind next to its duplicate.
    #[test]
    fn a_failed_insert_leaves_the_history_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        let db = StateDb::open(&path).unwrap();
        let first = item("same");
        db.insert_clipboard(&first, 10).unwrap();

        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER no_delete BEFORE DELETE ON clipboard_history \
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();
        let again = ClipboardItem {
            id: Uuid::new_v4(),
            ..item("same")
        };
        assert!(db.insert_clipboard(&again, 10).is_err());

        let ids: Vec<_> = db
            .list_clipboard(10)
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(ids, [first.id]);
    }

    fn texts(items: &[ClipboardItem]) -> Vec<&str> {
        items.iter().filter_map(|i| i.text.as_deref()).collect()
    }

    /// The latest copy is the one added last, not the newest pinned entry and not the one
    /// with the latest (possibly another device's) clock.
    #[test]
    fn latest_is_the_last_added_entry_not_a_pinned_or_clock_skewed_one() {
        let db = StateDb::open_in_memory().unwrap();
        let pinned = ClipboardItem {
            pinned: true,
            ..item("old pinned snippet")
        };
        db.insert_clipboard(&pinned, 10).unwrap();
        // From a peer whose clock is an hour ahead.
        let ahead = ClipboardItem {
            created_at: Utc::now() + chrono::Duration::hours(1),
            ..item("from a fast clock")
        };
        db.insert_clipboard(&ahead, 10).unwrap();
        let newest = item("newest copy");
        db.insert_clipboard(&newest, 10).unwrap();

        assert_eq!(db.latest_clipboard().unwrap().unwrap().id, newest.id);
        assert_eq!(
            db.latest_clipboard_hash().unwrap().as_deref(),
            Some(newest.content_hash.as_str())
        );
        // The list still shows pinned entries first, then newest first by insertion.
        assert_eq!(
            texts(&db.list_clipboard(10).unwrap()),
            ["old pinned snippet", "newest copy", "from a fast clock"]
        );
        // Pruning goes by insertion order too: the fast clock does not protect its entry.
        db.insert_clipboard(&item("one more"), 2).unwrap();
        assert_eq!(
            texts(&db.list_clipboard(10).unwrap()),
            ["old pinned snippet", "one more", "newest copy"]
        );
    }

    #[test]
    fn the_unpinned_history_is_capped_in_bytes() {
        let db = StateDb::open_in_memory().unwrap();
        let big = "x".repeat(1024 * 1024);
        let per_item = serde_json::to_string(&item(&big)).unwrap().len() as u64;
        let fits = (MAX_CLIPBOARD_HISTORY_BYTES / per_item) as usize;
        let pinned = ClipboardItem {
            pinned: true,
            ..item(&format!("pinned {big}"))
        };
        db.insert_clipboard(&pinned, 5000).unwrap();
        for i in 0..fits + 3 {
            db.insert_clipboard(&item(&format!("{i} {big}")), 5000)
                .unwrap();
        }
        let items = db.list_clipboard(5000).unwrap();
        // Pinned entries are never pruned; the unpinned ones stop at the byte limit.
        assert!(items[0].pinned);
        let unpinned: Vec<_> = items.iter().filter(|i| !i.pinned).collect();
        let stored: u64 = unpinned
            .iter()
            .map(|i| serde_json::to_string(i).unwrap().len() as u64)
            .sum();
        assert!(stored <= MAX_CLIPBOARD_HISTORY_BYTES);
        assert!(
            unpinned.len() + 1 >= fits,
            "only what was over the limit went"
        );
        // The oldest went, the newest stayed.
        let newest = format!("{} ", fits + 2);
        assert!(unpinned[0].text.as_deref().unwrap().starts_with(&newest));
        assert!(!unpinned
            .iter()
            .any(|i| i.text.as_deref().unwrap().starts_with("0 ")));
        // The newest entry stays even when it alone is over the limit.
        let db = StateDb::open_in_memory().unwrap();
        let huge = item(&"y".repeat(MAX_CLIPBOARD_HISTORY_BYTES as usize + 1));
        db.insert_clipboard(&huge, 10).unwrap();
        assert_eq!(db.latest_clipboard().unwrap().unwrap().id, huge.id);
    }

    #[test]
    fn the_history_listing_follows_the_count_setting() {
        let db = StateDb::open_in_memory().unwrap();
        for i in 0..6 {
            let entry = ClipboardItem {
                pinned: i % 3 == 0,
                ..item(&format!("t{i}"))
            };
            db.insert_clipboard(&entry, 100).unwrap();
        }
        // Lowered from 100 to 2: the listing follows at once, the rows go at the next prune.
        assert_eq!(
            texts(&db.list_clipboard_history(2).unwrap()),
            ["t3", "t0", "t5", "t4"]
        );
        assert_eq!(db.prune_clipboard(2).unwrap(), 2);
        assert_eq!(db.list_clipboard(100).unwrap().len(), 4);
        // More than 100 entries are listed when the setting allows them.
        for i in 0..150 {
            db.insert_clipboard(&item(&format!("n{i}")), 500).unwrap();
        }
        assert_eq!(db.list_clipboard_history(500).unwrap().len(), 152 + 2);
    }

    /// A database from before migration 3 keeps its order: rows are ranked by when they were
    /// inserted, not by their (sender's) timestamps.
    #[test]
    fn migration_3_keeps_the_insertion_order_of_existing_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        {
            let mut conn = rusqlite::Connection::open(&path).unwrap();
            super::super::migrate(&mut conn, &super::super::MIGRATIONS[..2]).unwrap();
            for (text, minutes) in [("first", 30), ("second", 0)] {
                let entry = ClipboardItem {
                    created_at: Utc::now() + chrono::Duration::minutes(minutes),
                    ..item(text)
                };
                conn.execute(
                    "INSERT INTO clipboard_history (id, content_hash, pinned, payload_json, \
                     created_at) VALUES (?1, ?2, 0, ?3, ?4)",
                    params![
                        entry.id.to_string(),
                        entry.content_hash,
                        serde_json::to_string(&entry).unwrap(),
                        entry.created_at.to_rfc3339()
                    ],
                )
                .unwrap();
            }
        }
        let db = StateDb::open(&path).unwrap();
        assert_eq!(
            db.latest_clipboard().unwrap().unwrap().text.as_deref(),
            Some("second")
        );
        db.insert_clipboard(&item("third"), 10).unwrap();
        assert_eq!(
            texts(&db.list_clipboard(10).unwrap()),
            ["third", "second", "first"]
        );
    }

    #[test]
    fn clearing_the_history_keeps_the_pinned_entries() {
        let db = StateDb::open_in_memory().unwrap();
        let old = item("old");
        let kept = item("kept");
        let newest = item("newest");
        for entry in [&old, &kept, &newest] {
            db.insert_clipboard(entry, 10).unwrap();
        }
        assert!(db.set_clipboard_pinned(kept.id, true).unwrap());

        let cleared = db.clear_clipboard_history().unwrap();
        assert!(cleared.latest_removed);
        let mut cleared = cleared.removed;
        cleared.sort();
        let mut expected = vec![old.id, newest.id];
        expected.sort();
        assert_eq!(cleared, expected);
        let left: Vec<Uuid> = db
            .list_clipboard(10)
            .unwrap()
            .iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(left, [kept.id]);
        // The pinned entry is the latest one now.
        assert_eq!(
            db.latest_clipboard_hash().unwrap().as_deref(),
            Some("hash-kept")
        );
        assert_eq!(
            db.clear_clipboard_history().unwrap(),
            ClipboardRemoval::default()
        );

        // Copying what was cleared adds it again, as the newest entry.
        let again = item("newest");
        db.insert_clipboard(&again, 10).unwrap();
        assert_eq!(
            db.latest_clipboard_hash().unwrap().as_deref(),
            Some("hash-newest")
        );
    }

    #[test]
    fn a_deletion_says_whether_it_took_the_latest_entry() {
        let db = StateDb::open_in_memory().unwrap();
        let pinned_latest = item("pinned");
        let older = item("older");
        db.insert_clipboard(&older, 10).unwrap();
        db.insert_clipboard(&pinned_latest, 10).unwrap();
        assert!(db.set_clipboard_pinned(pinned_latest.id, true).unwrap());

        // The latest entry is pinned: clearing the rest does not take it.
        let cleared = db.clear_clipboard_history().unwrap();
        assert_eq!(cleared.removed, [older.id]);
        assert!(!cleared.latest_removed);

        let newest = item("newest");
        db.insert_clipboard(&newest, 10).unwrap();
        let not_latest = db.delete_clipboard(pinned_latest.id).unwrap();
        assert_eq!(not_latest.removed, [pinned_latest.id]);
        assert!(!not_latest.latest_removed);
        let latest = db.delete_clipboard(newest.id).unwrap();
        assert_eq!(latest.removed, [newest.id]);
        assert!(latest.latest_removed);
        assert_eq!(
            db.delete_clipboard(newest.id).unwrap(),
            ClipboardRemoval::default()
        );
    }
}
