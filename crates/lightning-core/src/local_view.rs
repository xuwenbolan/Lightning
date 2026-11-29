//! Looking at a data directory without starting a service.
//!
//! The CLI's read-only commands (`status`, `shares`, `devices`, `history`) must work while
//! the desktop app runs on the same directory, and must not change anything it relies on.
//! A [`LocalView`] reads the settings without repairing or completing the file, opens the
//! state database (SQLite in WAL mode lets a second process read while the app writes) and
//! derives the node id from the key file without creating one. No network, no blob store,
//! no lock.

use crate::config::AppConfig;
use lightning_net::SecretKey;
use lightning_proto::{
    Contact, IncomingOffer, OutgoingOffer, ShareRecord, TransferProgressEvent, TrustedDevice,
};
use lightning_storage::StateDb;
use std::path::{Path, PathBuf};

pub struct LocalView {
    data_dir: PathBuf,
    config: AppConfig,
    /// `None` when the data directory has no database yet: nothing has happened there.
    db: Option<StateDb>,
}

impl LocalView {
    pub fn open(data_dir: &Path) -> anyhow::Result<Self> {
        let db_path = data_dir.join("lightning.db");
        let db = if db_path.is_file() {
            Some(StateDb::open(&db_path)?)
        } else {
            None
        };
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            config: AppConfig::peek(data_dir),
            db,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// Whether the desktop app or a `lightning daemon` is running on this directory.
    pub fn is_in_use(&self) -> bool {
        crate::instance::is_data_dir_in_use(&self.data_dir)
    }

    /// This desktop's node id, if it has a key yet.
    pub fn node_id(&self) -> Option<String> {
        let bytes: [u8; 32] = std::fs::read(self.data_dir.join("node.key"))
            .ok()?
            .try_into()
            .ok()?;
        Some(SecretKey::from_bytes(&bytes).public().to_string())
    }

    pub fn list_shares(&self) -> anyhow::Result<Vec<ShareRecord>> {
        Ok(match &self.db {
            Some(db) => db.list_shares()?,
            None => Vec::new(),
        })
    }

    pub fn list_devices(&self) -> anyhow::Result<Vec<TrustedDevice>> {
        Ok(match &self.db {
            Some(db) => db.list_devices()?,
            None => Vec::new(),
        })
    }

    pub fn list_transfers(&self, limit: usize) -> anyhow::Result<Vec<TransferProgressEvent>> {
        Ok(match &self.db {
            Some(db) => db.list_transfers(limit)?,
            None => Vec::new(),
        })
    }

    /// People: suggestions, accepted and blocked contacts.
    pub fn list_contacts(&self) -> anyhow::Result<Vec<Contact>> {
        Ok(match &self.db {
            Some(db) => db.list_contacts()?,
            None => Vec::new(),
        })
    }

    /// Requests other devices and people made to this one.
    pub fn list_incoming_offers(&self) -> anyhow::Result<Vec<IncomingOffer>> {
        Ok(match &self.db {
            Some(db) => db.list_incoming_offers()?,
            None => Vec::new(),
        })
    }

    /// Direct sends this device made.
    pub fn list_outgoing_offers(&self) -> anyhow::Result<Vec<OutgoingOffer>> {
        Ok(match &self.db {
            Some(db) => db.list_outgoing_offers()?,
            None => Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_or_missing_data_dir_is_viewed_without_creating_anything() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("nothing-here");
        let view = LocalView::open(&missing).unwrap();
        assert!(view.list_shares().unwrap().is_empty());
        assert_eq!(view.node_id(), None);
        assert!(!view.is_in_use());
        assert!(!missing.join("config.toml").exists());
        assert!(!missing.join("lightning.db").exists());
    }

    #[test]
    fn the_node_id_is_the_one_the_key_gives() {
        let dir = tempfile::tempdir().unwrap();
        let key = lightning_net::load_or_create_secret_key(&dir.path().join("node.key")).unwrap();
        let view = LocalView::open(dir.path()).unwrap();
        assert_eq!(view.node_id(), Some(key.public().to_string()));
    }
}
