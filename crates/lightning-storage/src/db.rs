use crate::StorageError;
use chrono::{DateTime, Utc};
use lightning_proto::{
    ClipboardItem, OutboxItem, ShareRecord, ShareStatus, TransferProgressEvent, TrustedDevice,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Clone)]
pub struct StateDb {
    conn: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for StateDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateDb").finish_non_exhaustive()
    }
}

impl StateDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<(), StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS trusted_devices (
                id TEXT PRIMARY KEY,
                iroh_node_id TEXT,
                bridge_token_hash TEXT,
                bridge_key_hex TEXT,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS shares (
                id TEXT PRIMARY KEY,
                status TEXT NOT NULL,
                mode TEXT NOT NULL,
                expires_at TEXT,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS transfers (
                id TEXT PRIMARY KEY,
                payload_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS clipboard_history (
                id TEXT PRIMARY KEY,
                content_hash TEXT NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS bridge_outbox (
                id TEXT PRIMARY KEY,
                target_device_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_outbox_target ON bridge_outbox(target_device_id, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_clipboard_created ON clipboard_history(pinned DESC, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_shares_status ON shares(status, created_at DESC);
            "#,
        )?;
        Ok(())
    }

    // --- Trusted Devices ---

    pub fn upsert_device(&self, device: &TrustedDevice) -> Result<(), StorageError> {
        let json = serde_json::to_string(device)?;
        let conn = self.conn.lock().expect("db lock poisoned");
        conn.execute(
            r#"
            INSERT INTO trusted_devices (id, iroh_node_id, bridge_token_hash, bridge_key_hex, payload_json, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(id) DO UPDATE SET
                iroh_node_id = excluded.iroh_node_id,
                bridge_token_hash = excluded.bridge_token_hash,
                bridge_key_hex = excluded.bridge_key_hex,
                payload_json = excluded.payload_json
            "#,
            params![
                device.id.to_string(),
                device.iroh_node_id,
                device.bridge_token_hash,
                device.bridge_key_hex,
                json,
                device.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_devices(&self) -> Result<Vec<TrustedDevice>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let mut stmt = conn.prepare(
            "SELECT payload_json, bridge_token_hash, bridge_key_hex FROM trusted_devices ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let json: String = row.get(0)?;
            let token_hash: Option<String> = row.get(1)?;
            let key_hex: Option<String> = row.get(2)?;
            Ok((json, token_hash, key_hex))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (json, token_hash, key_hex) = row?;
            let mut dev: TrustedDevice = serde_json::from_str(&json)?;
            dev.bridge_token_hash = token_hash;
            dev.bridge_key_hex = key_hex;
            out.push(dev);
        }
        Ok(out)
    }

    pub fn find_device_by_id(&self, id: Uuid) -> Result<Option<TrustedDevice>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let row: Option<(String, Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT payload_json, bridge_token_hash, bridge_key_hex FROM trusted_devices WHERE id = ?1 LIMIT 1",
                params![id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            Some((json, token_hash, key_hex)) => {
                let mut dev: TrustedDevice = serde_json::from_str(&json)?;
                dev.bridge_token_hash = token_hash;
                dev.bridge_key_hex = key_hex;
                Ok(Some(dev))
            }
            None => Ok(None),
        }
    }

    pub fn find_device_by_token(&self, token: &str) -> Result<Option<TrustedDevice>, StorageError> {
        let devices = self.list_devices()?;
        for dev in devices {
            if let Some(ref hash) = dev.bridge_token_hash {
                if lightning_crypto::verify_token(token, hash) {
                    return Ok(Some(dev));
                }
            }
        }
        Ok(None)
    }

    pub fn find_device_by_node_id(
        &self,
        node_id: &str,
    ) -> Result<Option<TrustedDevice>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let row: Option<(String, Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT payload_json, bridge_token_hash, bridge_key_hex FROM trusted_devices WHERE iroh_node_id = ?1 LIMIT 1",
                params![node_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            Some((json, token_hash, key_hex)) => {
                let mut dev: TrustedDevice = serde_json::from_str(&json)?;
                dev.bridge_token_hash = token_hash;
                dev.bridge_key_hex = key_hex;
                Ok(Some(dev))
            }
            None => Ok(None),
        }
    }

    pub fn remove_device(&self, id: Uuid) -> Result<bool, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let n = conn.execute(
            "DELETE FROM trusted_devices WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(n > 0)
    }

    // --- Shares ---

    pub fn upsert_share(&self, share: &ShareRecord) -> Result<(), StorageError> {
        let json = serde_json::to_string(share)?;
        let status = serde_json::to_string(&share.status)?;
        let mode = serde_json::to_string(&share.mode)?;
        let expires = share.policy.expires_at.map(|t| t.to_rfc3339());
        let conn = self.conn.lock().expect("db lock poisoned");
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

    pub fn get_share(&self, id: Uuid) -> Result<Option<ShareRecord>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM shares WHERE id = ?1",
                params![id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        match json {
            Some(j) => Ok(Some(serde_json::from_str(&j)?)),
            None => Ok(None),
        }
    }

    pub fn list_shares(&self) -> Result<Vec<ShareRecord>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let mut stmt = conn.prepare("SELECT payload_json FROM shares ORDER BY created_at DESC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    pub fn list_active_shares(&self) -> Result<Vec<ShareRecord>, StorageError> {
        Ok(self
            .list_shares()?
            .into_iter()
            .filter(|s| s.status == ShareStatus::Active)
            .collect())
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

    // --- Transfers ---

    pub fn upsert_transfer(&self, event: &TransferProgressEvent) -> Result<(), StorageError> {
        let json = serde_json::to_string(event)?;
        let conn = self.conn.lock().expect("db lock poisoned");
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

    pub fn list_transfers(&self, limit: usize) -> Result<Vec<TransferProgressEvent>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let mut stmt =
            conn.prepare("SELECT payload_json FROM transfers ORDER BY updated_at DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    // --- Clipboard History ---

    pub fn insert_clipboard(
        &self,
        item: &ClipboardItem,
        max_unpinned: usize,
    ) -> Result<(), StorageError> {
        let json = serde_json::to_string(item)?;
        let conn = self.conn.lock().expect("db lock poisoned");
        conn.execute(
            r#"
            INSERT INTO clipboard_history (id, content_hash, pinned, payload_json, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(id) DO UPDATE SET
                pinned = excluded.pinned,
                payload_json = excluded.payload_json
            "#,
            params![
                item.id.to_string(),
                item.content_hash,
                i32::from(item.pinned),
                json,
                item.created_at.to_rfc3339(),
            ],
        )?;
        // Copying the same content again moves it to the top instead of piling up duplicates.
        conn.execute(
            "DELETE FROM clipboard_history WHERE content_hash = ?1 AND id != ?2 AND pinned = 0",
            params![item.content_hash, item.id.to_string()],
        )?;
        // Prune oldest unpinned entries beyond cap.
        conn.execute(
            r#"
            DELETE FROM clipboard_history
            WHERE pinned = 0 AND id NOT IN (
                SELECT id FROM clipboard_history WHERE pinned = 0 ORDER BY created_at DESC LIMIT ?1
            )
            "#,
            params![max_unpinned as i64],
        )?;
        Ok(())
    }

    /// Hash of the most recently added clipboard entry (pinned or not), if any.
    pub fn latest_clipboard_hash(&self) -> Result<Option<String>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let hash = conn
            .query_row(
                "SELECT content_hash FROM clipboard_history ORDER BY created_at DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(hash)
    }

    pub fn list_clipboard(&self, limit: usize) -> Result<Vec<ClipboardItem>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM clipboard_history ORDER BY pinned DESC, created_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    pub fn set_clipboard_pinned(&self, id: Uuid, pinned: bool) -> Result<bool, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM clipboard_history WHERE id = ?1",
                params![id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(j) = json else {
            return Ok(false);
        };
        let mut item: ClipboardItem = serde_json::from_str(&j)?;
        item.pinned = pinned;
        let updated = serde_json::to_string(&item)?;
        conn.execute(
            "UPDATE clipboard_history SET pinned = ?1, payload_json = ?2 WHERE id = ?3",
            params![i32::from(pinned), updated, id.to_string()],
        )?;
        Ok(true)
    }

    pub fn delete_clipboard(&self, id: Uuid) -> Result<bool, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let n = conn.execute(
            "DELETE FROM clipboard_history WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(n > 0)
    }

    // --- Bridge Outbox (desktop -> phone) ---

    pub fn upsert_outbox(&self, item: &OutboxItem) -> Result<(), StorageError> {
        let json = serde_json::to_string(item)?;
        let conn = self.conn.lock().expect("db lock poisoned");
        conn.execute(
            r#"
            INSERT INTO bridge_outbox (id, target_device_id, payload_json, created_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(id) DO UPDATE SET
                target_device_id = excluded.target_device_id,
                payload_json = excluded.payload_json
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

    /// Queued items, newest first; only those for `target` when given.
    pub fn list_outbox(&self, target: Option<Uuid>) -> Result<Vec<OutboxItem>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let rows: Vec<String> = match target {
            Some(id) => {
                let mut stmt = conn.prepare(
                    "SELECT payload_json FROM bridge_outbox WHERE target_device_id = ?1 ORDER BY created_at DESC",
                )?;
                let rows = stmt.query_map(params![id.to_string()], |r| r.get::<_, String>(0))?;
                rows.collect::<Result<_, _>>()?
            }
            None => {
                let mut stmt = conn
                    .prepare("SELECT payload_json FROM bridge_outbox ORDER BY created_at DESC")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<Result<_, _>>()?
            }
        };
        rows.iter()
            .map(|json| serde_json::from_str(json).map_err(StorageError::from))
            .collect()
    }

    pub fn get_outbox(&self, id: Uuid) -> Result<Option<OutboxItem>, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM bridge_outbox WHERE id = ?1",
                params![id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        json.map(|j| serde_json::from_str(&j).map_err(StorageError::from))
            .transpose()
    }

    pub fn delete_outbox(&self, id: Uuid) -> Result<bool, StorageError> {
        let conn = self.conn.lock().expect("db lock poisoned");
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
    use lightning_proto::{
        ClipboardKind, DevicePlatform, ShareControlScope, ShareMode, SharePolicy,
    };

    #[test]
    fn device_and_token_lookup() {
        let db = StateDb::open_in_memory().unwrap();
        let token = lightning_crypto::generate_pairing_token();
        let dev = TrustedDevice {
            id: Uuid::new_v4(),
            name: "My iPhone".into(),
            platform: DevicePlatform::Ios,
            iroh_node_id: None,
            bridge_token_hash: Some(lightning_crypto::hash_token(&token)),
            bridge_key_hex: Some(hex::encode(lightning_crypto::derive_device_key(&token))),
            auto_accept_files: true,
            sync_clipboard: true,
            last_seen_at: None,
            created_at: Utc::now(),
        };
        db.upsert_device(&dev).unwrap();

        let found = db.find_device_by_token(&token).unwrap().expect("found");
        assert_eq!(found.name, "My iPhone");
        assert!(db.find_device_by_token("bad").unwrap().is_none());
    }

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
        db.upsert_outbox(&a).unwrap();
        db.upsert_outbox(&item(phone_b, "b.txt")).unwrap();

        assert_eq!(db.list_outbox(None).unwrap().len(), 2);
        let only_a = db.list_outbox(Some(phone_a)).unwrap();
        assert_eq!(only_a, vec![a.clone()]);

        let mut updated = a.clone();
        updated.downloads = 1;
        db.upsert_outbox(&updated).unwrap();
        assert_eq!(db.get_outbox(a.id).unwrap().unwrap().downloads, 1);

        assert!(db.delete_outbox(a.id).unwrap());
        assert!(db.get_outbox(a.id).unwrap().is_none());
        assert!(!db.delete_outbox(a.id).unwrap());
    }

    #[test]
    fn share_lifecycle_and_clipboard_pruning() {
        let db = StateDb::open_in_memory().unwrap();
        let share = ShareRecord {
            id: Uuid::new_v4(),
            mode: ShareMode::P2pSeeding,
            control_scope: ShareControlScope::LightningEnforced,
            name: "demo.txt".into(),
            source_paths: vec!["/tmp/demo.txt".into()],
            total_bytes: 128,
            file_count: 1,
            policy: SharePolicy {
                burn_after_read: true,
                ..Default::default()
            },
            downloads: 1,
            status: ShareStatus::Active,
            share_uri: "lightning://v2/test".into(),
            blob_hash: None,
            remote_path: None,
            encryption: None,
            created_at: Utc::now(),
        };
        db.upsert_share(&share).unwrap();
        let expired = db.list_expired_active_shares(Utc::now()).unwrap();
        assert_eq!(expired.len(), 1);

        // Insert 5 clipboard items with max_unpinned = 3, pin one
        let mut pinned_id = None;
        for i in 0..5 {
            let id = Uuid::new_v4();
            if i == 0 {
                pinned_id = Some(id);
            }
            let item = ClipboardItem {
                id,
                kind: ClipboardKind::Text,
                content_hash: format!("hash-{i}"),
                text: Some(format!("text-{i}")),
                image_b64: None,
                file_name: None,
                size_bytes: 6,
                source_device_id: "dev".into(),
                source_device_name: "Win11".into(),
                pinned: i == 0,
                created_at: Utc::now() + chrono::Duration::seconds(i as i64),
            };
            db.insert_clipboard(&item, 3).unwrap();
        }
        let items = db.list_clipboard(10).unwrap();
        assert_eq!(items.len(), 4); // 1 pinned + 3 newest unpinned
        assert_eq!(items[0].id, pinned_id.unwrap());
    }
}
