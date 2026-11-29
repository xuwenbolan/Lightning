//! Settings that belong to the desktop shell and that the core's config has no place for yet.
//!
//! The frontend reads and writes them as part of the config (`config.notifications`), so
//! nothing changes for it when the core grows a `notifications` group of its own; until then
//! they live in a small file next to `config.toml`.

use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::RwLock,
};
use tracing::warn;

const FILE_NAME: &str = "desktop.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationPrefs {
    /// Show a native notification when an inbound transfer completes.
    pub transfer_received: bool,
}

impl Default for NotificationPrefs {
    fn default() -> Self {
        Self {
            transfer_received: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopPrefs {
    pub notifications: NotificationPrefs,
    /// The user removed "Send with Lightning" from Explorer's menu (Windows). The entry is
    /// added at every start otherwise; absent in files written before 0.1.1, so an upgrade
    /// gets it too. Not part of the config the frontend sees.
    pub explorer_menu_removed: bool,
}

pub struct PrefsStore {
    path: PathBuf,
    current: RwLock<DesktopPrefs>,
}

impl PrefsStore {
    /// Read the stored preferences. A missing or unreadable file gives the defaults: these are
    /// conveniences, not worth failing startup over.
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE_NAME);
        let current = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                warn!(%err, "desktop.json is not readable; using the defaults");
                DesktopPrefs::default()
            }),
            Err(_) => DesktopPrefs::default(),
        };
        Self {
            path,
            current: RwLock::new(current),
        }
    }

    pub fn get(&self) -> DesktopPrefs {
        *self.current.read().unwrap()
    }

    /// Store `prefs`. Nothing changes in memory when the file cannot be written, so what the
    /// UI shows after a failed save is what the next launch will read.
    pub fn set(&self, prefs: DesktopPrefs) -> std::io::Result<()> {
        if prefs == self.get() {
            return Ok(());
        }
        write_atomic(&self.path, &serde_json::to_vec_pretty(&prefs)?)?;
        *self.current.write().unwrap() = prefs;
        Ok(())
    }
}

/// Write through a temporary file, so a crash mid-write leaves the old file in place.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lightning-prefs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn notifications_are_on_until_turned_off_and_the_choice_survives_a_restart() {
        let dir = scratch_dir();
        let store = PrefsStore::load(&dir);
        assert!(store.get().notifications.transfer_received);

        let mut prefs = store.get();
        prefs.notifications.transfer_received = false;
        store.set(prefs).unwrap();
        assert!(!store.get().notifications.transfer_received);

        let reopened = PrefsStore::load(&dir);
        assert!(!reopened.get().notifications.transfer_received);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_or_older_file_falls_back_to_defaults() {
        let dir = scratch_dir();
        std::fs::write(dir.join(FILE_NAME), b"{ not json").unwrap();
        assert_eq!(PrefsStore::load(&dir).get(), DesktopPrefs::default());

        // A file from a version that did not know a key yet.
        std::fs::write(dir.join(FILE_NAME), b"{\"notifications\":{}}").unwrap();
        assert_eq!(PrefsStore::load(&dir).get(), DesktopPrefs::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removing_the_explorer_menu_is_remembered_and_older_files_keep_it_on() {
        let dir = scratch_dir();
        // What 0.1.0 wrote.
        std::fs::write(
            dir.join(FILE_NAME),
            b"{\"notifications\":{\"transfer_received\":false}}",
        )
        .unwrap();
        let store = PrefsStore::load(&dir);
        assert!(!store.get().explorer_menu_removed);
        assert!(!store.get().notifications.transfer_received);

        store
            .set(DesktopPrefs {
                explorer_menu_removed: true,
                ..store.get()
            })
            .unwrap();
        let reopened = PrefsStore::load(&dir).get();
        assert!(reopened.explorer_menu_removed);
        assert!(!reopened.notifications.transfer_received);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let dir = scratch_dir();
        // The store's file path is a directory: the rename cannot succeed.
        std::fs::create_dir_all(dir.join(FILE_NAME)).unwrap();
        let store = PrefsStore::load(&dir);
        let mut prefs = store.get();
        prefs.notifications.transfer_received = false;
        assert!(store.set(prefs).is_err());
        assert!(store.get().notifications.transfer_received);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
