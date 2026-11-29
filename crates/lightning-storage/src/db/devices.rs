use super::StateDb;
use crate::StorageError;
use lightning_proto::TrustedDevice;
use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};
use uuid::Uuid;

const TABLE: &str = "trusted_devices";

/// The bridge credentials are kept out of `payload_json` (the struct skips them when
/// serializing), so every read takes them from their own columns.
const DEVICE_COLUMNS: &str = "id, payload_json, bridge_token_hash, bridge_key_hex";

type DeviceRow = (String, String, Option<String>, Option<String>);

fn device_row(row: &Row<'_>) -> rusqlite::Result<DeviceRow> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

impl StateDb {
    fn decode_device(&self, (id, json, token_hash, key_hex): DeviceRow) -> Option<TrustedDevice> {
        let mut dev: TrustedDevice = self.decode_row(TABLE, &id, &json)?;
        dev.bridge_token_hash = token_hash;
        dev.bridge_key_hex = key_hex;
        Some(dev)
    }

    /// Store a newly paired device. There is deliberately no upsert for devices: every later
    /// change goes through [`update_device`](Self::update_device), which cannot bring a
    /// removed device back.
    pub fn insert_device(&self, device: &TrustedDevice) -> Result<(), StorageError> {
        let json = serde_json::to_string(device)?;
        let conn = self.conn();
        conn.execute(
            r#"
            INSERT INTO trusted_devices (id, iroh_node_id, bridge_token_hash, bridge_key_hex, payload_json, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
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

    /// Change a stored device: read the current row, apply `change`, write it back, all in
    /// one transaction. Returns the row as stored, or `None` if the device does not exist.
    ///
    /// It never inserts and always starts from the current row, so a caller that looked the
    /// device up earlier (a presence round waits seconds for pings) can neither undo a
    /// removal nor overwrite a toggle that changed in the meantime.
    ///
    /// `change` runs with the database locked: it may only edit the value it is given.
    pub fn update_device(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut TrustedDevice),
    ) -> Result<Option<TrustedDevice>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                &format!("SELECT {DEVICE_COLUMNS} FROM trusted_devices WHERE id = ?1"),
                params![id.to_string()],
                device_row,
            )
            .optional()?;
        let Some(mut device) = row.and_then(|row| self.decode_device(row)) else {
            return Ok(None);
        };
        change(&mut device);
        // The key is not the closure's to change.
        device.id = id;
        let json = serde_json::to_string(&device)?;
        tx.execute(
            r#"
            UPDATE trusted_devices
            SET iroh_node_id = ?2, bridge_token_hash = ?3, bridge_key_hex = ?4, payload_json = ?5
            WHERE id = ?1
            "#,
            params![
                id.to_string(),
                device.iroh_node_id,
                device.bridge_token_hash,
                device.bridge_key_hex,
                json,
            ],
        )?;
        tx.commit()?;
        Ok(Some(device))
    }

    pub fn list_devices(&self) -> Result<Vec<TrustedDevice>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {DEVICE_COLUMNS} FROM trusted_devices ORDER BY created_at DESC"
        ))?;
        let rows = stmt.query_map([], device_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.extend(self.decode_device(row?));
        }
        Ok(out)
    }

    pub fn find_device_by_id(&self, id: Uuid) -> Result<Option<TrustedDevice>, StorageError> {
        let conn = self.conn();
        let row = conn
            .query_row(
                &format!("SELECT {DEVICE_COLUMNS} FROM trusted_devices WHERE id = ?1 LIMIT 1"),
                params![id.to_string()],
                device_row,
            )
            .optional()?;
        Ok(row.and_then(|row| self.decode_device(row)))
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
        let conn = self.conn();
        let row = conn
            .query_row(
                &format!(
                    "SELECT {DEVICE_COLUMNS} FROM trusted_devices WHERE iroh_node_id = ?1 LIMIT 1"
                ),
                params![node_id],
                device_row,
            )
            .optional()?;
        Ok(row.and_then(|row| self.decode_device(row)))
    }

    pub fn remove_device(&self, id: Uuid) -> Result<bool, StorageError> {
        let conn = self.conn();
        let n = conn.execute(
            "DELETE FROM trusted_devices WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lightning_proto::DevicePlatform;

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
        db.insert_device(&dev).unwrap();

        let found = db.find_device_by_token(&token).unwrap().expect("found");
        assert_eq!(found.name, "My iPhone");
        assert!(db.find_device_by_token("bad").unwrap().is_none());
    }

    fn desktop(name: &str, node_id: &str) -> TrustedDevice {
        TrustedDevice {
            id: Uuid::new_v4(),
            name: name.into(),
            platform: DevicePlatform::MacOs,
            iroh_node_id: Some(node_id.into()),
            bridge_token_hash: None,
            bridge_key_hex: None,
            auto_accept_files: true,
            sync_clipboard: true,
            last_seen_at: None,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn update_device_returns_the_stored_row_and_keeps_the_columns_in_step() {
        let db = StateDb::open_in_memory().unwrap();
        let token = lightning_crypto::generate_pairing_token();
        let mut phone = desktop("Phone", "unused");
        phone.iroh_node_id = None;
        phone.bridge_token_hash = Some(lightning_crypto::hash_token(&token));
        phone.bridge_key_hex = Some("00ff".into());
        db.insert_device(&phone).unwrap();

        let now = Utc::now();
        let stored = db
            .update_device(phone.id, |d| {
                d.last_seen_at = Some(now);
                d.sync_clipboard = false;
            })
            .unwrap()
            .expect("device exists");
        assert_eq!(stored.last_seen_at, Some(now));
        assert!(!stored.sync_clipboard);
        // The credentials are not in the JSON; an update must not lose them.
        assert_eq!(stored.bridge_key_hex.as_deref(), Some("00ff"));
        let found = db.find_device_by_token(&token).unwrap().expect("found");
        assert_eq!(found, stored);

        // Changing the node id moves the lookup column with it.
        let pc = desktop("PC", "node-a");
        db.insert_device(&pc).unwrap();
        db.update_device(pc.id, |d| d.iroh_node_id = Some("node-b".into()))
            .unwrap();
        assert!(db.find_device_by_node_id("node-a").unwrap().is_none());
        assert_eq!(
            db.find_device_by_node_id("node-b").unwrap().unwrap().id,
            pc.id
        );
    }

    #[test]
    fn a_stale_snapshot_can_neither_revive_a_removed_device_nor_revert_its_options() {
        let db = StateDb::open_in_memory().unwrap();
        let kept = desktop("Kept", "node-kept");
        let removed = desktop("Removed", "node-removed");
        db.insert_device(&kept).unwrap();
        db.insert_device(&removed).unwrap();

        // A presence round takes its snapshot, then waits on pings ...
        let snapshot = db.list_devices().unwrap();
        // ... while the user switches one device's options off and removes the other.
        db.update_device(kept.id, |d| {
            d.auto_accept_files = false;
            d.sync_clipboard = false;
        })
        .unwrap();
        assert!(db.remove_device(removed.id).unwrap());

        // The round finishes and records who answered.
        let now = Utc::now();
        for device in &snapshot {
            let stored = db
                .update_device(device.id, |d| d.last_seen_at = Some(now))
                .unwrap();
            assert_eq!(stored.is_some(), device.id == kept.id);
        }

        let devices = db.list_devices().unwrap();
        assert_eq!(devices.len(), 1, "the removed device stayed removed");
        assert_eq!(devices[0].id, kept.id);
        assert_eq!(devices[0].last_seen_at, Some(now));
        assert!(!devices[0].auto_accept_files && !devices[0].sync_clipboard);
        assert!(db.find_device_by_node_id("node-removed").unwrap().is_none());
    }

    #[test]
    fn update_device_cannot_change_the_id() {
        let db = StateDb::open_in_memory().unwrap();
        let dev = desktop("PC", "node");
        db.insert_device(&dev).unwrap();
        let stored = db
            .update_device(dev.id, |d| d.id = Uuid::new_v4())
            .unwrap()
            .unwrap();
        assert_eq!(stored.id, dev.id);
        assert_eq!(db.list_devices().unwrap().len(), 1);
    }
}
