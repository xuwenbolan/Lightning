//! Where trusted devices were last reached, so that they can be found again without asking
//! a lookup service on the internet. Hints only: a peer is always authenticated by its node
//! id when it is dialled, whatever address it is found at.

use super::{json_row, StateDb};
use crate::StorageError;
use chrono::{DateTime, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};

const TABLE: &str = "peer_addresses";

/// The addresses a peer was reached at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAddress {
    #[serde(default)]
    pub relay_url: Option<String>,
    /// Socket addresses (`192.168.1.20:41000`, `[fd00::20]:41001`).
    #[serde(default)]
    pub direct: Vec<String>,
    pub seen_at: DateTime<Utc>,
}

impl StateDb {
    pub fn upsert_peer_address(
        &self,
        node_id: &str,
        address: &PeerAddress,
    ) -> Result<(), StorageError> {
        let json = serde_json::to_string(address)?;
        self.conn().execute(
            r#"
            INSERT INTO peer_addresses (node_id, payload_json, updated_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(node_id) DO UPDATE SET
                payload_json = excluded.payload_json,
                updated_at = excluded.updated_at
            "#,
            params![node_id, json, address.seen_at.to_rfc3339()],
        )?;
        Ok(())
    }

    /// Every remembered address, by node id.
    pub fn list_peer_addresses(&self) -> Result<Vec<(String, PeerAddress)>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT node_id, payload_json FROM peer_addresses")?;
        let rows = stmt.query_map([], json_row)?;
        let mut out = Vec::new();
        for row in rows {
            let (node_id, json) = row?;
            if let Some(address) = self.decode_row(TABLE, &node_id, &json) {
                out.push((node_id, address));
            }
        }
        Ok(out)
    }

    /// Forget the addresses of every node not in `keep`. Returns how many were forgotten.
    pub fn retain_peer_addresses(&self, keep: &[String]) -> Result<usize, StorageError> {
        let mut forgotten = 0;
        for (node_id, _) in self.list_peer_addresses()? {
            if !keep.contains(&node_id) {
                forgotten += self.conn().execute(
                    "DELETE FROM peer_addresses WHERE node_id = ?1",
                    params![node_id],
                )?;
            }
        }
        Ok(forgotten)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(direct: &[&str]) -> PeerAddress {
        PeerAddress {
            relay_url: Some("https://euc1-1.relay.n0.iroh.link./".into()),
            direct: direct.iter().map(|s| s.to_string()).collect(),
            seen_at: Utc::now(),
        }
    }

    #[test]
    fn addresses_are_replaced_listed_and_forgotten() {
        let db = StateDb::open_in_memory().unwrap();
        db.upsert_peer_address("a", &at(&["192.168.1.2:1"]))
            .unwrap();
        db.upsert_peer_address("b", &at(&["192.168.1.3:1"]))
            .unwrap();
        let newer = at(&["192.168.1.9:2", "[fd00::9]:2"]);
        db.upsert_peer_address("a", &newer).unwrap();

        let mut all = db.list_peer_addresses().unwrap();
        all.sort_by(|x, y| x.0.cmp(&y.0));
        assert_eq!(all.len(), 2);
        assert_eq!(all[0], ("a".to_string(), newer));

        assert_eq!(db.retain_peer_addresses(&["a".to_string()]).unwrap(), 1);
        let left: Vec<_> = db
            .list_peer_addresses()
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(left, ["a"]);
    }
}
