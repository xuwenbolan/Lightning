//! SQLite state store. One file per table; this module owns the connection, the schema and
//! the rules for reading rows back.
//!
//! Every table keeps its record as JSON in `payload_json`. Rows are decoded one at a time and
//! a row that cannot be decoded is skipped, never fatal: see `StateDb::decode_row`.

#[cfg(test)]
mod baseline_tests;
mod clipboard;
mod contacts;
mod devices;
mod offers;
mod outbox;
mod peer_addresses;
mod private;
mod recover;
mod retention;
mod route_cache;
mod shares;
mod transfers;

pub use clipboard::ClipboardRemoval;
pub use contacts::ContactUpsert;
pub use peer_addresses::PeerAddress;
pub use shares::{ShareGrant, ShareRemoval};
pub use transfers::TransferRemoval;

use crate::StorageError;
pub use recover::OpenedDb;
use rusqlite::{Connection, Row, TransactionBehavior};
use serde::de::DeserializeOwned;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tracing::{info, warn};

/// Schema migrations, oldest first. `PRAGMA user_version` records how many of them a database
/// has had applied, so the version of a migration is its position here. Only ever append: an
/// entry that has shipped is never edited, removed or reordered.
const MIGRATIONS: &[&str] = &[
    // 1: the schema of 0.1.0, which never set `user_version`. Its databases report 0 and
    // already hold all of this, so every statement has to be a no-op on them.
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
    // Which node has been counted as a download of which share, and until when it may fetch.
    r#"
    CREATE TABLE IF NOT EXISTS share_grants (
        share_id TEXT NOT NULL,
        node_id TEXT NOT NULL,
        granted_at TEXT NOT NULL,
        lease_expires_at TEXT NOT NULL,
        PRIMARY KEY (share_id, node_id)
    );
    "#,
    // People, and the rule that a node is one trusted device at most and never also a
    // contact. 0.1.0 compared node ids as plain strings, so a desktop paired twice may have
    // two rows: the first is kept.
    r#"
    DELETE FROM trusted_devices
    WHERE iroh_node_id IS NOT NULL
      AND rowid NOT IN (
          SELECT MIN(rowid) FROM trusted_devices
          WHERE iroh_node_id IS NOT NULL
          GROUP BY iroh_node_id
      );
    CREATE UNIQUE INDEX idx_devices_node ON trusted_devices(iroh_node_id);

    CREATE TABLE contacts (
        id TEXT PRIMARY KEY,
        node_id TEXT NOT NULL UNIQUE,
        state TEXT NOT NULL,
        last_activity_at TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        created_at TEXT NOT NULL
    );
    CREATE INDEX idx_contacts_state ON contacts(state, last_activity_at);

    CREATE TRIGGER contact_is_not_a_device BEFORE INSERT ON contacts
    WHEN EXISTS (SELECT 1 FROM trusted_devices WHERE iroh_node_id = NEW.node_id)
    BEGIN SELECT RAISE(ABORT, 'this node is a trusted device'); END;
    CREATE TRIGGER contact_stays_not_a_device BEFORE UPDATE OF node_id ON contacts
    WHEN EXISTS (SELECT 1 FROM trusted_devices WHERE iroh_node_id = NEW.node_id)
    BEGIN SELECT RAISE(ABORT, 'this node is a trusted device'); END;
    CREATE TRIGGER device_replaces_contact AFTER INSERT ON trusted_devices
    WHEN NEW.iroh_node_id IS NOT NULL
    BEGIN DELETE FROM contacts WHERE node_id = NEW.iroh_node_id; END;
    CREATE TRIGGER device_replaces_contact_on_update AFTER UPDATE OF iroh_node_id ON trusted_devices
    WHEN NEW.iroh_node_id IS NOT NULL
    BEGIN DELETE FROM contacts WHERE node_id = NEW.iroh_node_id; END;
    "#,
    // Direct sends: what this device offered to whom, and what was offered to it.
    r#"
    CREATE TABLE outgoing_offers (
        id TEXT PRIMARY KEY,
        share_id TEXT NOT NULL,
        node_id TEXT NOT NULL,
        state TEXT NOT NULL,
        next_attempt_at TEXT,
        updated_at TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        created_at TEXT NOT NULL
    );
    CREATE INDEX idx_outgoing_offers_due ON outgoing_offers(state, next_attempt_at);
    CREATE INDEX idx_outgoing_offers_share ON outgoing_offers(share_id);

    CREATE TABLE incoming_offers (
        id TEXT PRIMARY KEY,
        node_id TEXT NOT NULL,
        remote_offer_id TEXT,
        share_id TEXT NOT NULL,
        state TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        created_at TEXT NOT NULL
    );
    CREATE INDEX idx_incoming_offers_node ON incoming_offers(node_id, created_at);
    CREATE INDEX idx_incoming_offers_state ON incoming_offers(state, created_at);
    "#,
    // Where trusted devices were last reached (db/peer_addresses.rs).
    r#"
    CREATE TABLE peer_addresses (
        node_id TEXT PRIMARY KEY,
        payload_json TEXT NOT NULL,
        updated_at TEXT NOT NULL
    );
    "#,
    // 6 (lane B's 2): indexes for the queries that run all the time: Activity (newest transfers), the
    // share list (newest first) and the clipboard's "same content again" check.
    r#"
    CREATE INDEX IF NOT EXISTS idx_transfers_updated ON transfers(updated_at DESC);
    CREATE INDEX IF NOT EXISTS idx_shares_created ON shares(created_at DESC);
    CREATE INDEX IF NOT EXISTS idx_clipboard_hash ON clipboard_history(content_hash);
    "#,
    // 7 (lane B's 3): clipboard history in the order entries were added on this machine. `created_at` is
    // the sender's clock for items from other devices, so a peer whose clock ran ahead stayed
    // "latest" over later local copies. Existing rows keep the order they were inserted in.
    r#"
    ALTER TABLE clipboard_history ADD COLUMN seq INTEGER NOT NULL DEFAULT 0;
    UPDATE clipboard_history SET seq = rowid;
    CREATE INDEX IF NOT EXISTS idx_clipboard_seq ON clipboard_history(pinned, seq DESC);
    "#,
    // 8: the size of each clipboard entry, so that keeping the history under its byte limit
    // sums a column instead of reading every entry's text (up to 1 MiB each) on every copy.
    r#"
    ALTER TABLE clipboard_history ADD COLUMN payload_bytes INTEGER NOT NULL DEFAULT 0;
    UPDATE clipboard_history SET payload_bytes = length(CAST(payload_json AS BLOB));
    "#,
    // 9: measured proxy-or-direct choices per network (db/route_cache.rs).
    r#"
    CREATE TABLE route_cache (
        destination TEXT NOT NULL,
        network TEXT NOT NULL,
        choice TEXT NOT NULL,
        ok INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (destination, network)
    );
    CREATE INDEX idx_route_cache_expiry ON route_cache(expires_at);
    "#,
];

#[derive(Clone)]
pub struct StateDb {
    conn: Arc<Mutex<Connection>>,
    /// Undecodable rows already reported, so each is logged once rather than on every listing.
    reported: Arc<Mutex<HashSet<(&'static str, String)>>>,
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
        private::create_owner_only(path.as_ref())?;
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Durable at every checkpoint and safe against corruption on a crash in WAL mode;
        // FULL would fsync on every commit, and clipboard history commits on every copy.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // Deleted clipboard text and share links are overwritten, not left in free pages.
        conn.pragma_update(None, "secure_delete", "ON")?;
        Self::with_connection(conn)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::with_connection(Connection::open_in_memory()?)
    }

    fn with_connection(mut conn: Connection) -> Result<Self, StorageError> {
        migrate(&mut conn, MIGRATIONS)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            reported: Arc::default(),
        })
    }

    /// How many schema migrations this database has had applied.
    pub fn schema_version(&self) -> Result<u32, StorageError> {
        Ok(self
            .conn()
            .pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic while the lock was held leaves SQLite consistent (an open transaction rolls
        // back when it is dropped), so the connection is still good. Refusing it would turn one
        // panic into a dead database for the rest of the process.
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Decode one stored record. A row that does not decode (written by a newer version, or
    /// damaged) is reported once and treated as absent: one bad row must not empty a whole
    /// list, stop TTL cleanup or drop every trusted device at startup.
    fn decode_row<T: DeserializeOwned>(
        &self,
        table: &'static str,
        id: &str,
        json: &str,
    ) -> Option<T> {
        match serde_json::from_str(json) {
            Ok(value) => Some(value),
            Err(err) => {
                let first_time = self
                    .reported
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert((table, id.to_owned()));
                if first_time {
                    // Only where and what kind: serde's message can quote the stored value.
                    warn!(
                        table,
                        id,
                        kind = ?err.classify(),
                        column = err.column(),
                        "skipping a stored row that cannot be decoded"
                    );
                }
                None
            }
        }
    }

    /// Decode every row of a `SELECT id, payload_json ...` query, skipping undecodable ones.
    fn decode_rows<T: DeserializeOwned>(
        &self,
        table: &'static str,
        rows: impl Iterator<Item = rusqlite::Result<JsonRow>>,
    ) -> Result<Vec<T>, StorageError> {
        let mut out = Vec::new();
        for row in rows {
            let (id, json) = row?;
            out.extend(self.decode_row(table, &id, &json));
        }
        Ok(out)
    }
}

/// `(id, payload_json)`: the id is only there to name the row when it cannot be decoded.
type JsonRow = (String, String);

fn json_row(row: &Row<'_>) -> rusqlite::Result<JsonRow> {
    Ok((row.get(0)?, row.get(1)?))
}

/// How many migrations the database says it has had.
fn applied_migrations(conn: &Connection) -> Result<usize, StorageError> {
    let recorded: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    Ok(usize::try_from(recorded).unwrap_or(0))
}

/// Bring a database up to the latest schema: run every migration it has not had yet, each in
/// its own transaction together with the `user_version` bump, so a failure leaves the database
/// exactly at the last version that fully applied.
fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<(), StorageError> {
    let applied = applied_migrations(conn)?;
    if applied > migrations.len() {
        // Last opened by a newer build. Its tables are a superset of ours and rows we cannot
        // read are skipped, which beats refusing to start after a downgrade.
        warn!(
            database = applied,
            supported = migrations.len(),
            "state database was written by a newer version"
        );
    }
    // The usual case, and it must not take the write lock: `lightning status` opens the
    // database of a running desktop app.
    if applied >= migrations.len() {
        return Ok(());
    }
    loop {
        // Two processes can open the same out-of-date database at once (the app and the CLI
        // right after an update). The write lock makes the second wait for the first, and the
        // version is read again under it: what the first has applied is not applied twice.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let applied = applied_migrations(&tx)?;
        let Some(sql) = migrations.get(applied) else {
            return Ok(());
        };
        let version = applied + 1;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version as i64)?;
        tx.commit()?;
        info!(version, "applied state database migration");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lightning_proto::{
        ClipboardItem, ClipboardKind, ShareControlScope, ShareMode, SharePolicy, ShareRecord,
        ShareStatus,
    };
    use uuid::Uuid;

    #[cfg(unix)]
    #[test]
    fn the_database_file_is_owner_only_also_when_an_older_version_made_it_readable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        drop(StateDb::open(&path).unwrap());
        assert_eq!(mode(&path), 0o600);

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let db = StateDb::open(&path).unwrap();
        db.list_devices().unwrap();
        assert_eq!(mode(&path), 0o600);
        let wal = dir.path().join("lightning.db-wal");
        if wal.exists() {
            assert_eq!(mode(&wal), 0o600);
        }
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
            origin: Default::default(),
            audience_node_id: None,
            skipped_entries: 0,
            storage_id: None,
            cloud: None,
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

    fn user_version(conn: &Connection) -> i64 {
        conn.pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap()
    }

    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            > 0
    }

    #[test]
    fn a_fresh_database_is_at_the_latest_schema_version() {
        let db = StateDb::open_in_memory().unwrap();
        assert_eq!(db.schema_version().unwrap() as usize, MIGRATIONS.len());
    }

    #[test]
    fn migrations_apply_in_order_exactly_once() {
        let mut conn = Connection::open_in_memory().unwrap();
        let v1 = "CREATE TABLE notes (id TEXT PRIMARY KEY);";
        // Not idempotent on purpose: running it twice would fail.
        let v2 = "ALTER TABLE notes ADD COLUMN body TEXT; INSERT INTO notes VALUES ('a', 'x');";

        migrate(&mut conn, &[v1]).unwrap();
        assert_eq!(user_version(&conn), 1);

        migrate(&mut conn, &[v1, v2]).unwrap();
        assert_eq!(user_version(&conn), 2);

        migrate(&mut conn, &[v1, v2]).unwrap();
        assert_eq!(user_version(&conn), 2);
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn a_failing_migration_changes_nothing() {
        let mut conn = Connection::open_in_memory().unwrap();
        let v1 = "CREATE TABLE notes (id TEXT PRIMARY KEY);";
        let broken = "CREATE TABLE extra (id TEXT); INSERT INTO no_such_table VALUES (1);";

        assert!(migrate(&mut conn, &[v1, broken]).is_err());
        // The first one stuck; the broken one left neither its table nor a version bump.
        assert_eq!(user_version(&conn), 1);
        assert!(table_exists(&conn, "notes"));
        assert!(!table_exists(&conn, "extra"));
    }

    /// The desktop app and the CLI can both open the database right after an update. The one
    /// that comes second read the old version before the first one committed.
    #[test]
    fn a_migration_another_process_is_applying_is_not_applied_twice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        let open = || {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn
        };
        let v1 = "CREATE TABLE notes (id TEXT PRIMARY KEY);";
        // Not idempotent: a second run fails with "duplicate column name".
        let v2 = "ALTER TABLE notes ADD COLUMN body TEXT;";
        migrate(&mut open(), &[v1]).unwrap();

        // The other process is half way through the new migration ...
        let other = open();
        other
            .execute_batch(&format!("BEGIN IMMEDIATE; {v2} PRAGMA user_version = 2;"))
            .unwrap();
        // ... when this one starts, sees version 1 and has to wait for the write lock.
        let mut ours = open();
        let waiting = std::thread::spawn(move || {
            let outcome = migrate(&mut ours, &[v1, v2]);
            (outcome, ours)
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !waiting.is_finished(),
            "the second opener must be waiting on the first for this test to mean anything"
        );
        other.execute_batch("COMMIT").unwrap();

        let (outcome, ours) = waiting.join().unwrap();
        outcome.expect("the migration the other process applied is skipped, not repeated");
        assert_eq!(user_version(&ours), 2);
    }

    #[test]
    fn a_database_from_a_newer_version_still_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        baseline_tests::write_baseline_db(&path);
        let newer = MIGRATIONS.len() as i64 + 5;
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", newer)
            .unwrap();

        let db = StateDb::open(&path).unwrap();
        // Left as the newer build recorded it, so that build does not redo its migrations.
        assert_eq!(i64::from(db.schema_version().unwrap()), newer);
        assert_eq!(db.list_shares().unwrap().len(), 2);
    }

    #[test]
    fn a_panic_while_holding_the_connection_does_not_kill_the_database() {
        let db = StateDb::open_in_memory().unwrap();
        let held = db.clone();
        let panicked = std::thread::spawn(move || {
            let _conn = held.conn();
            panic!("simulated panic with the database lock held");
        })
        .join();
        assert!(panicked.is_err());

        assert!(db.list_shares().unwrap().is_empty());
        assert!(db.list_devices().unwrap().is_empty());
    }
}
