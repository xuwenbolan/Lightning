//! The fallback store: a JSON file only this user can read.
//!
//! `{"version":1,"secrets":{"lightning/proxy/h:1":"…"}}`, written to a sibling file and
//! renamed over the old one, so a crash leaves either the old or the new content.

use crate::{Backend, Result, SecretError, SecretKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use zeroize::{Zeroize, Zeroizing};

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Contents {
    version: u32,
    secrets: BTreeMap<String, String>,
}

impl Drop for Contents {
    fn drop(&mut self) {
        for value in self.secrets.values_mut() {
            value.zeroize();
        }
    }
}

pub(crate) struct FileStore {
    path: PathBuf,
    /// Read-modify-write of the file, one at a time in this process.
    lock: Mutex<()>,
}

impl FileStore {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn read(&self) -> Result<Contents> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Contents {
                    version: VERSION,
                    secrets: BTreeMap::new(),
                })
            }
            Err(err) => return Err(err.into()),
        };
        restrict(&self.path)?;
        let contents: Contents = serde_json::from_slice(&bytes).map_err(|err| {
            SecretError::Unavailable(format!("the secret file is damaged: {err}"))
        })?;
        if contents.version != VERSION {
            return Err(SecretError::Unavailable(format!(
                "the secret file has version {}, this version reads {VERSION}",
                contents.version
            )));
        }
        Ok(contents)
    }

    fn write(&self, contents: &Contents) -> Result<()> {
        let dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir)?;
        let bytes = Zeroizing::new(
            serde_json::to_vec(contents).map_err(|err| SecretError::Io(err.into()))?,
        );
        let mut tmp_name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        tmp_name.push(".tmp");
        let tmp = dir.join(tmp_name);
        {
            let mut file = private_file(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

impl Backend for FileStore {
    fn get(&self, key: &SecretKey) -> Result<Option<Zeroizing<String>>> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let contents = self.read()?;
        Ok(contents
            .secrets
            .get(key.as_str())
            .map(|v| Zeroizing::new(v.clone())))
    }

    fn set(&self, key: &SecretKey, value: &str) -> Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut contents = self.read()?;
        if let Some(mut old) = contents
            .secrets
            .insert(key.as_str().to_owned(), value.to_owned())
        {
            old.zeroize();
        }
        self.write(&contents)
    }

    fn delete(&self, key: &SecretKey) -> Result<bool> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut contents = self.read()?;
        match contents.secrets.remove(key.as_str()) {
            Some(mut old) => {
                old.zeroize();
                self.write(&contents)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

/// A new file (replacing one left behind) that only this user can read and write.
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    // `mode` applies only when the file is created: a leftover keeps its permissions.
    restrict(path)?;
    Ok(file)
}

/// Make sure only this user can read the file.
fn restrict(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode();
        if mode & 0o077 != 0 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let store = FileStore::new(path.clone());
        let key = SecretKey::new("lightning/test/a").unwrap();
        store.set(&key, "v").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // A file someone made readable is closed again when read.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(store.get(&key).unwrap().unwrap().as_str(), "v");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_damaged_file_is_reported_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        std::fs::write(&path, b"{not json").unwrap();
        let store = FileStore::new(path.clone());
        let key = SecretKey::new("lightning/test/a").unwrap();
        assert!(matches!(store.get(&key), Err(SecretError::Unavailable(_))));
        assert!(store.set(&key, "v").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
    }
}
