//! Lightning's secret store: passwords and tokens kept out of the settings file.
//!
//! One generic store, addressed by key name ([`SecretKey`], `lightning/<area>/<name>`, such
//! as `lightning/proxy/127.0.0.1:7890` or `lightning/storage/<id>`):
//!
//! - macOS: the login keychain (generic passwords; the item's name is the key);
//! - Windows: Credential Manager (generic credentials; the target name is the key);
//! - elsewhere (Linux, which is not a release target): a JSON file only this user can read
//!   (mode 0600) in the app's data directory. [`SecretStore::fallback_in_use`] says so, for
//!   Settings to tell the user.
//!
//! Every call is blocking and may wait for the user (macOS can ask whether Lightning may use
//! a keychain item): call it from a blocking context. Values come back in [`Zeroizing`]
//! strings that are wiped from memory when dropped. Nothing here ever logs a value.

mod file;
mod key;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

pub use key::{KeyError, SecretKey};
pub use zeroize::Zeroizing;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// The longest value any store takes, in bytes (Windows allows 2560 per credential).
pub const MAX_SECRET_LEN: usize = 2048;

/// The file the fallback store keeps its secrets in, inside the directory it is given.
pub const FALLBACK_FILE_NAME: &str = "secrets.json";

/// Where secrets are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretBackend {
    /// The macOS login keychain.
    Keychain,
    /// Windows Credential Manager.
    CredentialManager,
    /// A file readable only by this user: the fallback where the system has no store.
    File,
    /// In memory only, gone when the process ends (tests, and services that are not attached
    /// to this machine).
    Memory,
}

/// A secret could not be read, written or deleted.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The system's store refused or failed (it is locked, the user declined, or it is not
    /// there). The message names the cause, never a value.
    #[error("the secret store is not available: {0}")]
    Unavailable(String),
    /// The value is longer than [`MAX_SECRET_LEN`].
    #[error("the secret is too long ({len} bytes; at most {max})")]
    TooLong { len: usize, max: usize },
    /// The fallback file could not be read or written.
    #[error("the secret file could not be used: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, SecretError>;

/// What a store does with one key's value.
trait Backend: Send + Sync {
    fn get(&self, key: &SecretKey) -> Result<Option<Zeroizing<String>>>;
    fn set(&self, key: &SecretKey, value: &str) -> Result<()>;
    /// Whether there was a value to delete.
    fn delete(&self, key: &SecretKey) -> Result<bool>;
}

/// The secret store. Cheap to clone; clones share the store.
#[derive(Clone)]
pub struct SecretStore {
    backend: Arc<dyn Backend>,
    kind: SecretBackend,
}

impl std::fmt::Debug for SecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretStore")
            .field("backend", &self.kind)
            .finish_non_exhaustive()
    }
}

impl SecretStore {
    /// This machine's store: the keychain on macOS, Credential Manager on Windows, and
    /// elsewhere the file [`FALLBACK_FILE_NAME`] in `fallback_dir`.
    pub fn system(fallback_dir: &Path) -> Self {
        #[cfg(target_os = "macos")]
        {
            let _ = fallback_dir;
            Self::with(macos::Keychain, SecretBackend::Keychain)
        }
        #[cfg(windows)]
        {
            let _ = fallback_dir;
            Self::with(windows::CredentialManager, SecretBackend::CredentialManager)
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            Self::file(fallback_dir.join(FALLBACK_FILE_NAME))
        }
    }

    /// Secrets in the file at `path`, readable only by this user (created when first
    /// written).
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self::with(file::FileStore::new(path.into()), SecretBackend::File)
    }

    /// Secrets in memory, for this process only.
    pub fn memory() -> Self {
        Self::with(MemoryStore::default(), SecretBackend::Memory)
    }

    fn with(backend: impl Backend + 'static, kind: SecretBackend) -> Self {
        Self {
            backend: Arc::new(backend),
            kind,
        }
    }

    /// Where this store keeps its secrets.
    pub fn backend(&self) -> SecretBackend {
        self.kind
    }

    /// The store is the private file, not the system's keychain: Settings says so.
    pub fn fallback_in_use(&self) -> bool {
        self.kind == SecretBackend::File
    }

    /// The value saved under `key`, if any.
    pub fn get(&self, key: &SecretKey) -> Result<Option<Zeroizing<String>>> {
        self.backend.get(key)
    }

    /// Save `value` under `key`, replacing what was there.
    pub fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        if value.len() > MAX_SECRET_LEN {
            return Err(SecretError::TooLong {
                len: value.len(),
                max: MAX_SECRET_LEN,
            });
        }
        self.backend.set(key, value)
    }

    /// Remove the value under `key`. Whether there was one.
    pub fn delete(&self, key: &SecretKey) -> Result<bool> {
        self.backend.delete(key)
    }
}

#[derive(Default)]
struct MemoryStore {
    values: Mutex<HashMap<String, Zeroizing<String>>>,
}

impl Backend for MemoryStore {
    fn get(&self, key: &SecretKey) -> Result<Option<Zeroizing<String>>> {
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(values.get(key.as_str()).cloned())
    }

    fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        values.insert(key.as_str().to_owned(), Zeroizing::new(value.to_owned()));
        Ok(())
    }

    fn delete(&self, key: &SecretKey) -> Result<bool> {
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(values.remove(key.as_str()).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(store: &SecretStore) {
        let proxy = SecretKey::proxy("Proxy.Example.com", 3128).unwrap();
        let storage = SecretKey::storage("3f2a").unwrap();
        assert!(store.get(&proxy).unwrap().is_none());
        assert!(!store.delete(&proxy).unwrap());

        store.set(&proxy, "pa ss\"wörd").unwrap();
        store.set(&storage, "token").unwrap();
        assert_eq!(store.get(&proxy).unwrap().unwrap().as_str(), "pa ss\"wörd");
        store.set(&proxy, "second").unwrap();
        assert_eq!(store.get(&proxy).unwrap().unwrap().as_str(), "second");

        assert!(store.delete(&proxy).unwrap());
        assert!(store.get(&proxy).unwrap().is_none());
        assert_eq!(store.get(&storage).unwrap().unwrap().as_str(), "token");

        let long = "x".repeat(MAX_SECRET_LEN + 1);
        assert!(matches!(
            store.set(&storage, &long),
            Err(SecretError::TooLong { .. })
        ));
        assert_eq!(store.get(&storage).unwrap().unwrap().as_str(), "token");
    }

    #[test]
    fn memory_store_keeps_values_per_key() {
        let store = SecretStore::memory();
        assert_eq!(store.backend(), SecretBackend::Memory);
        assert!(!store.fallback_in_use());
        exercise(&store);
    }

    #[test]
    fn file_store_keeps_values_across_instances() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(FALLBACK_FILE_NAME);
        let store = SecretStore::file(&path);
        assert!(store.fallback_in_use());
        exercise(&store);
        let again = SecretStore::file(&path);
        let storage = SecretKey::storage("3f2a").unwrap();
        assert_eq!(again.get(&storage).unwrap().unwrap().as_str(), "token");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("second"), "a deleted value stays deleted");
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn the_system_store_falls_back_to_a_file_here() {
        let dir = tempfile::tempdir().unwrap();
        let store = SecretStore::system(dir.path());
        assert_eq!(store.backend(), SecretBackend::File);
        assert!(store.fallback_in_use());
        let key = SecretKey::new("lightning/test/a").unwrap();
        store.set(&key, "v").unwrap();
        assert!(dir.path().join(FALLBACK_FILE_NAME).exists());
    }

    #[test]
    fn debug_output_never_shows_values() {
        let store = SecretStore::memory();
        let key = SecretKey::new("lightning/test/a").unwrap();
        store.set(&key, "hunter2").unwrap();
        assert!(!format!("{store:?}").contains("hunter2"));
    }
}
