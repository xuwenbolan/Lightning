//! People the user knows: one row per contact, keyed by id and unique by node id.
//!
//! A node id is a trusted device or a contact, never both. The schema enforces it (see the
//! migration that creates this table): a contact row for a node that is a device cannot be
//! written, and pairing a node as a device deletes its contact row in the same statement.

use super::{json_row, StateDb};
use crate::StorageError;
use chrono::{DateTime, Utc};
use lightning_proto::{Contact, ContactState};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

const TABLE: &str = "contacts";

/// What [`StateDb::upsert_contact_by_node`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContactUpsert {
    /// The node is a trusted device, so it is not a contact. Nothing was written.
    IsDevice,
    /// There was no contact and none was to be created.
    Skipped,
    /// There is a contact and nothing about it changed.
    Unchanged(Contact),
    /// The contact as it is now stored, new or changed.
    Written(Contact),
}

/// The time the pruning of idle suggestions goes by.
fn last_activity(contact: &Contact) -> DateTime<Utc> {
    contact.last_transfer_at.unwrap_or(contact.created_at)
}

fn insert(conn: &Connection, contact: &Contact) -> Result<(), StorageError> {
    conn.execute(
        r#"
        INSERT INTO contacts (id, node_id, state, last_activity_at, payload_json, created_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        "#,
        params![
            contact.id.to_string(),
            contact.node_id,
            contact.state.as_str(),
            last_activity(contact).to_rfc3339(),
            serde_json::to_string(contact)?,
            contact.created_at.to_rfc3339(),
        ],
    )?;
    Ok(())
}

fn write(conn: &Connection, contact: &Contact) -> Result<(), StorageError> {
    conn.execute(
        "UPDATE contacts SET state = ?2, last_activity_at = ?3, payload_json = ?4 WHERE id = ?1",
        params![
            contact.id.to_string(),
            contact.state.as_str(),
            last_activity(contact).to_rfc3339(),
            serde_json::to_string(contact)?,
        ],
    )?;
    Ok(())
}

fn is_device(conn: &Connection, node_id: &str) -> Result<bool, StorageError> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM trusted_devices WHERE iroh_node_id = ?1 LIMIT 1",
            params![node_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

impl StateDb {
    fn read_contact(
        &self,
        conn: &Connection,
        column: &str,
        key: &str,
    ) -> Result<Option<Contact>, StorageError> {
        let row = conn
            .query_row(
                &format!("SELECT id, payload_json FROM contacts WHERE {column} = ?1"),
                params![key],
                json_row,
            )
            .optional()?;
        Ok(row.and_then(|(id, json)| self.decode_row(TABLE, &id, &json)))
    }

    /// Store a new contact. Fails if the node already is a contact or a trusted device.
    pub fn insert_contact(&self, contact: &Contact) -> Result<(), StorageError> {
        insert(&self.conn(), contact)
    }

    /// Change a stored contact: read the current row, apply `change`, write it back, all in
    /// one transaction. Returns the row as stored, or `None` if there is no such contact.
    /// The id and node id are not `change`'s to change. It runs with the database locked: it
    /// may only edit the value it is given.
    pub fn update_contact(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut Contact),
    ) -> Result<Option<Contact>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut contact) = self.read_contact(&tx, "id", &id.to_string())? else {
            return Ok(None);
        };
        let node_id = contact.node_id.clone();
        change(&mut contact);
        contact.id = id;
        contact.node_id = node_id;
        write(&tx, &contact)?;
        tx.commit()?;
        Ok(Some(contact))
    }

    /// The contact for `node_id`, created or changed in one transaction: `merge` edits an
    /// existing one and says whether it changed anything; `create` makes one when there is
    /// none, or declines. A node that is a trusted device is left alone either way.
    pub fn upsert_contact_by_node(
        &self,
        node_id: &str,
        create: impl FnOnce() -> Option<Contact>,
        merge: impl FnOnce(&mut Contact) -> bool,
    ) -> Result<ContactUpsert, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if is_device(&tx, node_id)? {
            return Ok(ContactUpsert::IsDevice);
        }
        let outcome = match self.read_contact(&tx, "node_id", node_id)? {
            Some(mut contact) => {
                let (id, node) = (contact.id, contact.node_id.clone());
                if !merge(&mut contact) {
                    return Ok(ContactUpsert::Unchanged(contact));
                }
                contact.id = id;
                contact.node_id = node;
                write(&tx, &contact)?;
                contact
            }
            None => {
                let Some(mut contact) = create() else {
                    return Ok(ContactUpsert::Skipped);
                };
                contact.node_id = node_id.to_owned();
                insert(&tx, &contact)?;
                contact
            }
        };
        tx.commit()?;
        Ok(ContactUpsert::Written(outcome))
    }

    pub fn get_contact(&self, id: Uuid) -> Result<Option<Contact>, StorageError> {
        self.read_contact(&self.conn(), "id", &id.to_string())
    }

    pub fn find_contact_by_node_id(&self, node_id: &str) -> Result<Option<Contact>, StorageError> {
        self.read_contact(&self.conn(), "node_id", node_id)
    }

    /// Every contact, the most recently active first.
    pub fn list_contacts(&self) -> Result<Vec<Contact>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, payload_json FROM contacts ORDER BY last_activity_at DESC, created_at DESC",
        )?;
        let rows = stmt.query_map([], json_row)?;
        self.decode_rows(TABLE, rows)
    }

    pub fn remove_contact(&self, id: Uuid) -> Result<bool, StorageError> {
        let n = self.conn().execute(
            "DELETE FROM contacts WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(n > 0)
    }

    /// Forget suggestions nobody acted on: those idle since before `idle_before`, then the
    /// least recently active beyond the `keep` newest. Accepted and blocked contacts are never
    /// pruned. Returns how many went.
    pub fn prune_suggested_contacts(
        &self,
        idle_before: DateTime<Utc>,
        keep: usize,
    ) -> Result<usize, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let suggested = ContactState::Suggested.as_str();
        let mut pruned = tx.execute(
            "DELETE FROM contacts WHERE state = ?1 AND last_activity_at < ?2",
            params![suggested, idle_before.to_rfc3339()],
        )?;
        pruned += tx.execute(
            r#"
            DELETE FROM contacts WHERE id IN (
                SELECT id FROM contacts WHERE state = ?1
                ORDER BY last_activity_at DESC, created_at DESC
                LIMIT -1 OFFSET ?2
            )
            "#,
            params![suggested, i64::try_from(keep).unwrap_or(i64::MAX)],
        )?;
        tx.commit()?;
        Ok(pruned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;
    use lightning_proto::{ContactOrigin, DevicePlatform, TrustedDevice};

    fn contact(node_id: &str, state: ContactState) -> Contact {
        Contact {
            id: Uuid::new_v4(),
            node_id: node_id.into(),
            name: format!("person {node_id}"),
            asserted_name: None,
            platform: DevicePlatform::Linux,
            state,
            origin: ContactOrigin::ReceivedFrom,
            auto_accept: false,
            created_at: Utc::now(),
            last_transfer_at: None,
            last_seen_at: None,
        }
    }

    fn desktop(node_id: &str) -> TrustedDevice {
        TrustedDevice {
            id: Uuid::new_v4(),
            name: "Mac".into(),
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
    fn a_node_is_a_device_or_a_contact_never_both() {
        let db = StateDb::open_in_memory().unwrap();
        db.insert_device(&desktop("node-mac")).unwrap();

        // A device cannot be made a contact, by any path.
        assert!(db
            .insert_contact(&contact("node-mac", ContactState::Accepted))
            .is_err());
        let upsert = db
            .upsert_contact_by_node(
                "node-mac",
                || Some(contact("node-mac", ContactState::Suggested)),
                |_| true,
            )
            .unwrap();
        assert_eq!(upsert, ContactUpsert::IsDevice);
        assert!(db.find_contact_by_node_id("node-mac").unwrap().is_none());

        // Two contacts for one node cannot exist either.
        let anna = contact("node-anna", ContactState::Suggested);
        db.insert_contact(&anna).unwrap();
        assert!(db
            .insert_contact(&contact("node-anna", ContactState::Accepted))
            .is_err());

        // Pairing a contact's node as a device takes the contact row with it.
        db.insert_device(&desktop("node-anna")).unwrap();
        assert!(db.get_contact(anna.id).unwrap().is_none());
        // And so does moving a device onto a contact's node.
        let bob = contact("node-bob", ContactState::Accepted);
        db.insert_contact(&bob).unwrap();
        let pc = desktop("node-pc");
        db.insert_device(&pc).unwrap();
        db.update_device(pc.id, |d| d.iroh_node_id = Some("node-bob".into()))
            .unwrap();
        assert!(db.get_contact(bob.id).unwrap().is_none());

        // A node is one device at most.
        assert!(db.insert_device(&desktop("node-mac")).is_err());
        // Phones have no node id, and there can be any number of them.
        for _ in 0..2 {
            let mut phone = desktop("unused");
            phone.iroh_node_id = None;
            db.insert_device(&phone).unwrap();
        }
    }

    /// 0.1.0 could store one desktop twice. Such a database must still open, keeping the
    /// first row, or the unique index could never be created and the app never start.
    #[test]
    fn a_desktop_stored_twice_by_0_1_0_is_kept_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        super::super::baseline_tests::write_baseline_db(&path);
        let first = Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT id, iroh_node_id FROM trusted_devices WHERE iroh_node_id IS NOT NULL",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .unwrap();
        let (first_id, node) = first;
        let mut twin = desktop(&node);
        twin.name = "Mac again".into();
        Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT INTO trusted_devices (id, iroh_node_id, payload_json, created_at) \
                 VALUES (?1, ?2, ?3, '2026-11-20T00:00:00+00:00')",
                params![
                    twin.id.to_string(),
                    node,
                    serde_json::to_string(&twin).unwrap()
                ],
            )
            .unwrap();

        let db = StateDb::open(&path).unwrap();
        let found = db.find_device_by_node_id(&node).unwrap().unwrap();
        assert_eq!(found.id.to_string(), first_id);
        let desktops = db
            .list_devices()
            .unwrap()
            .into_iter()
            .filter(|d| d.iroh_node_id.is_some())
            .count();
        assert_eq!(desktops, 1);
        assert!(db.insert_device(&desktop(&node)).is_err());
    }

    #[test]
    fn upsert_creates_merges_or_declines_in_one_step() {
        let db = StateDb::open_in_memory().unwrap();
        let skipped = db
            .upsert_contact_by_node("node-a", || None, |_| unreachable!())
            .unwrap();
        assert_eq!(skipped, ContactUpsert::Skipped);
        assert!(db.list_contacts().unwrap().is_empty());

        let ContactUpsert::Written(created) = db
            .upsert_contact_by_node(
                "node-a",
                // The node id is the key's, whatever the closure says.
                || Some(contact("other", ContactState::Suggested)),
                |_| unreachable!(),
            )
            .unwrap()
        else {
            panic!("created");
        };
        assert_eq!(created.node_id, "node-a");

        let unchanged = db
            .upsert_contact_by_node("node-a", || unreachable!(), |_| false)
            .unwrap();
        assert_eq!(unchanged, ContactUpsert::Unchanged(created.clone()));

        let ContactUpsert::Written(merged) = db
            .upsert_contact_by_node(
                "node-a",
                || unreachable!(),
                |c| {
                    c.state = ContactState::Accepted;
                    c.node_id = "hijacked".into();
                    true
                },
            )
            .unwrap()
        else {
            panic!("merged");
        };
        assert_eq!(merged.id, created.id);
        assert_eq!(merged.node_id, "node-a");
        assert_eq!(db.get_contact(created.id).unwrap(), Some(merged));

        // `update_contact` keeps the keys too, and never inserts.
        let stored = db
            .update_contact(created.id, |c| {
                c.name = "Anna".into();
                c.node_id = "hijacked".into();
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            (stored.name.as_str(), stored.node_id.as_str()),
            ("Anna", "node-a")
        );
        assert!(db.remove_contact(created.id).unwrap());
        assert!(db.update_contact(created.id, |_| {}).unwrap().is_none());
        assert!(db.find_contact_by_node_id("node-a").unwrap().is_none());
    }

    #[test]
    fn only_idle_or_surplus_suggestions_are_pruned() {
        let db = StateDb::open_in_memory().unwrap();
        let now = Utc::now();
        let aged = |node: &str, state, days: i64| {
            let mut c = contact(node, state);
            c.created_at = now - TimeDelta::days(days);
            db.insert_contact(&c).unwrap();
            c
        };
        let old_suggestion = aged("old", ContactState::Suggested, 120);
        let old_friend = aged("friend", ContactState::Accepted, 400);
        let old_block = aged("blocked", ContactState::Blocked, 400);
        // Old, but a recent transfer keeps it.
        let mut active = aged("active", ContactState::Suggested, 120);
        active = db
            .update_contact(active.id, |c| c.last_transfer_at = Some(now))
            .unwrap()
            .unwrap();
        let recent: Vec<_> = (0..4)
            .map(|i| aged(&format!("recent-{i}"), ContactState::Suggested, i))
            .collect();

        let pruned = db
            .prune_suggested_contacts(now - TimeDelta::days(90), 3)
            .unwrap();
        // The idle one, then the oldest two of the five suggestions left over the three kept.
        assert_eq!(pruned, 3);
        let left: Vec<Uuid> = db.list_contacts().unwrap().iter().map(|c| c.id).collect();
        assert!(!left.contains(&old_suggestion.id));
        for kept in [
            old_friend.id,
            old_block.id,
            active.id,
            recent[0].id,
            recent[1].id,
        ] {
            assert!(left.contains(&kept));
        }
        assert!(!left.contains(&recent[2].id) && !left.contains(&recent[3].id));
    }
}
