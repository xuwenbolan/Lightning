//! A database exactly as 0.1.0 left it must open and show every row.
//!
//! `BASELINE_SCHEMA` and the insert statements are frozen copies of what 0.1.0 ran, and the
//! payloads are the frozen rows under `lightning-proto/tests/fixtures/baseline`. Do not update
//! them when the schema changes: the point is that the migrations cope with the old shape.

use super::*;
use lightning_proto::{ShareStatus, TransferState};
use rusqlite::params;
use uuid::Uuid;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../lightning-proto/tests/fixtures/baseline/",
            $name
        ))
        .trim()
    };
}

const BASELINE_SCHEMA: &str = r#"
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
"#;

const DESKTOP: &str = "10000000-0000-4000-8000-000000000001";
const DESKTOP_NODE: &str = "7f3a9c1d5e2b4a6f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f7";
const PHONE: &str = "10000000-0000-4000-8000-000000000002";
const P2P_SHARE: &str = "10000000-0000-4000-8000-000000000003";
const ARCHIVE_SHARE: &str = "10000000-0000-4000-8000-000000000004";
const CLIP: &str = "10000000-0000-4000-8000-000000000008";
const OUTBOX: &str = "10000000-0000-4000-8000-00000000000a";

/// Write a database file the way 0.1.0 did: its schema, its column values, `user_version` 0.
pub(super) fn write_baseline_db(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.execute_batch(BASELINE_SCHEMA).unwrap();

    let device = "INSERT INTO trusted_devices \
        (id, iroh_node_id, bridge_token_hash, bridge_key_hex, payload_json, created_at) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
    conn.execute(
        device,
        params![
            DESKTOP,
            DESKTOP_NODE,
            None::<String>,
            None::<String>,
            fixture!("trusted_device_desktop.json"),
            "2026-11-01T10:00:00+00:00",
        ],
    )
    .unwrap();
    conn.execute(
        device,
        params![
            PHONE,
            None::<String>,
            "token-hash",
            "00ff",
            fixture!("trusted_device_phone.json"),
            "2026-11-02T10:00:00+00:00",
        ],
    )
    .unwrap();

    // 0.1.0 stored `status` and `mode` JSON-encoded, quotes included.
    let share = "INSERT INTO shares (id, status, mode, expires_at, payload_json, created_at) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
    conn.execute(
        share,
        params![
            P2P_SHARE,
            "\"active\"",
            "\"p2p_seeding\"",
            "2026-12-01T00:00:00+00:00",
            fixture!("share_record_p2p.json"),
            "2026-11-10T12:00:00+00:00",
        ],
    )
    .unwrap();
    conn.execute(
        share,
        params![
            ARCHIVE_SHARE,
            "\"expired\"",
            "\"open_list_archive\"",
            None::<String>,
            fixture!("share_record_openlist.json"),
            "2026-11-11T12:00:00+00:00",
        ],
    )
    .unwrap();

    let transfer = "INSERT INTO transfers (id, payload_json, updated_at) VALUES (?1, ?2, ?3)";
    for (id, json, updated_at) in [
        (
            "10000000-0000-4000-8000-000000000005",
            fixture!("transfer_completed.json"),
            "2026-11-12T09:00:00+00:00",
        ),
        (
            "10000000-0000-4000-8000-000000000006",
            fixture!("transfer_failed.json"),
            "2026-11-12T09:05:00+00:00",
        ),
        (
            "10000000-0000-4000-8000-000000000007",
            fixture!("transfer_connecting.json"),
            "2026-11-12T09:06:00+00:00",
        ),
    ] {
        conn.execute(transfer, params![id, json, updated_at])
            .unwrap();
    }

    conn.execute(
        "INSERT INTO clipboard_history (id, content_hash, pinned, payload_json, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            CLIP,
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
            1,
            fixture!("clipboard_item.json"),
            "2026-11-13T07:00:00+00:00",
        ],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO bridge_outbox (id, target_device_id, payload_json, created_at) \
         VALUES (?1, ?2, ?3, ?4)",
        params![
            OUTBOX,
            PHONE,
            fixture!("outbox_item.json"),
            "2026-11-14T06:00:00+00:00",
        ],
    )
    .unwrap();

    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 0, "0.1.0 never set user_version");
}

fn uuid(s: &str) -> Uuid {
    s.parse().unwrap()
}

#[test]
fn a_0_1_0_database_opens_with_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lightning.db");
    write_baseline_db(&path);

    let db = StateDb::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap() as usize, MIGRATIONS.len());

    let devices = db.list_devices().unwrap();
    assert_eq!(devices.len(), 2);
    let phone = db.find_device_by_id(uuid(PHONE)).unwrap().unwrap();
    assert_eq!(phone.name, "Realme Neo8");
    // The credentials come from their columns, not from the JSON.
    assert_eq!(phone.bridge_token_hash.as_deref(), Some("token-hash"));
    assert_eq!(phone.bridge_key_hex.as_deref(), Some("00ff"));
    let desktop = db.find_device_by_node_id(DESKTOP_NODE).unwrap().unwrap();
    assert_eq!(desktop.id, uuid(DESKTOP));

    let shares = db.list_shares().unwrap();
    assert_eq!(shares.len(), 2);
    assert_eq!(db.list_active_shares().unwrap().len(), 1);
    let archive = db.get_share(uuid(ARCHIVE_SHARE)).unwrap().unwrap();
    assert_eq!(archive.status, ShareStatus::Expired);
    assert!(db.get_share(uuid(P2P_SHARE)).unwrap().is_some());

    let transfers = db.list_transfers(10).unwrap();
    assert_eq!(transfers.len(), 3);
    assert_eq!(transfers[0].state, TransferState::Connecting);

    let clips = db.list_clipboard(10).unwrap();
    assert_eq!(clips.len(), 1);
    assert!(clips[0].pinned);
    // Migration 8 sized the existing entry, which the byte limit goes by.
    let (sized, actual): (i64, i64) = db
        .conn()
        .query_row(
            "SELECT payload_bytes, length(CAST(payload_json AS BLOB)) FROM clipboard_history",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(sized > 0);
    assert_eq!(sized, actual);

    let outbox = db.list_outbox(Some(uuid(PHONE))).unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(db.get_outbox(uuid(OUTBOX)).unwrap().unwrap().downloads, 2);

    // Opening again is a no-op: nothing left to migrate, nothing lost.
    drop(db);
    let db = StateDb::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap() as usize, MIGRATIONS.len());
    assert_eq!(db.list_shares().unwrap().len(), 2);
}

#[test]
fn an_undecodable_row_is_skipped_and_the_rest_still_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lightning.db");
    write_baseline_db(&path);
    let bad = Uuid::from_u128(0xbad);
    {
        // One row per table that this version cannot read: truncated JSON, a status from the
        // future, a required field missing, not JSON at all, the wrong JSON type.
        let conn = Connection::open(&path).unwrap();
        let id = bad.to_string();
        conn.execute(
            "INSERT INTO trusted_devices (id, iroh_node_id, payload_json, created_at) \
             VALUES (?1, 'bad-node', '{\"id\":', '2026-11-20T00:00:00+00:00')",
            params![id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO shares (id, status, mode, payload_json, created_at) \
             VALUES (?1, '\"archived\"', '\"p2p_instant\"', ?2, '2026-11-20T00:00:00+00:00')",
            params![
                id,
                fixture!("share_record_p2p.json").replace("\"active\"", "\"archived\"")
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO transfers (id, payload_json, updated_at) \
             VALUES (?1, '{\"name\":\"no id\"}', '2026-11-20T00:00:00+00:00')",
            params![id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO clipboard_history (id, content_hash, pinned, payload_json, created_at) \
             VALUES (?1, 'h', 0, 'not json', '2026-11-20T00:00:00+00:00')",
            params![id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO bridge_outbox (id, target_device_id, payload_json, created_at) \
             VALUES (?1, ?2, '[]', '2026-11-20T00:00:00+00:00')",
            params![id, PHONE],
        )
        .unwrap();
    }

    let db = StateDb::open(&path).unwrap();

    assert_eq!(db.list_devices().unwrap().len(), 2);
    assert_eq!(db.list_shares().unwrap().len(), 2);
    assert_eq!(db.list_active_shares().unwrap().len(), 1);
    assert_eq!(db.list_transfers(10).unwrap().len(), 3);
    assert_eq!(db.list_clipboard(10).unwrap().len(), 1);
    assert_eq!(db.list_outbox(None).unwrap().len(), 1);
    assert_eq!(db.list_outbox(Some(uuid(PHONE))).unwrap().len(), 1);

    // Asked for directly, the bad row reads as absent rather than as an error.
    assert!(db.find_device_by_id(bad).unwrap().is_none());
    assert!(db.find_device_by_node_id("bad-node").unwrap().is_none());
    assert!(db.get_share(bad).unwrap().is_none());
    assert!(db.get_outbox(bad).unwrap().is_none());
    assert!(!db.set_clipboard_pinned(bad, true).unwrap());

    // Token lookup walks every device; the bad row must not break phone sign-in.
    assert!(db.find_device_by_token("no such token").unwrap().is_none());
}
