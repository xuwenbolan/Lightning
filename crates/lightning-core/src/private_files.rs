//! Keeping the data directory private to the user who runs the app.
//!
//! It holds the node's secret key (anyone with it can pose as this desktop to every device
//! that trusts it), the bridge's TLS key and phone keys, the OpenList password, clipboard
//! history and share links. Earlier versions created all of it with the default mode, so
//! under a umask of 002 or 022 the files were readable by other local users wherever the
//! home directory is traversable, and by anything that copies the directory around.
//!
//! On Unix the directory and everything secret in it are made owner-only (0700 / 0600),
//! also on existing installs, every time the app starts. macOS keeps it under `~/Library`,
//! which is 0700 already, and gets the same treatment as Linux anyway. On Windows the
//! directory gets a protected DACL for the user and SYSTEM that everything in it inherits,
//! instead of the profile's ACL (see `windows_acl.rs`); the same walk as on Unix then puts
//! anything that still grants access to others back to inheriting it.
//!
//! None of this stops the app: a failure is logged and shown in the diagnostics bundle
//! ([`protection`]).

use std::path::Path;
use std::sync::Mutex;

/// How well the data directory is protected, as of the last start in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
// Each platform constructs only its own outcomes.
#[allow(dead_code)]
pub(crate) enum Protection {
    /// No service has started yet.
    NotChecked,
    /// Unix: file modes, best effort (a failure is logged).
    UnixModes,
    /// Windows: the owner-only DACL was already in place.
    OwnerOnly,
    /// Windows: it was put in place, or something in the directory was repaired, this start.
    Repaired,
    /// Windows: setting it failed (a file system without ACLs, access denied).
    Failed,
}

static PROTECTION: Mutex<Protection> = Mutex::new(Protection::NotChecked);

/// For the diagnostics bundle.
pub(crate) fn protection() -> Protection {
    *PROTECTION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keep the worst outcome of this start: failed over repaired over owner-only.
#[cfg_attr(not(windows), allow(dead_code))]
fn record(outcome: Protection) {
    let mut current = PROTECTION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let rank = |p: Protection| match p {
        Protection::NotChecked | Protection::UnixModes => 0,
        Protection::OwnerOnly => 1,
        Protection::Repaired => 2,
        Protection::Failed => 3,
    };
    if rank(outcome) > rank(*current) {
        *current = outcome;
    }
}

/// Files in the data directory that hold secrets or personal data.
const PRIVATE_FILES: &[&str] = &[
    "config.toml",
    "lightning.db",
    "lightning.db-wal",
    "lightning.db-shm",
    "node.key",
];
/// Folders whose contents are all private.
const PRIVATE_DIRS: &[&str] = &["tls", "logs", "tmp", "outbox", "blobs"];

/// Create the data directory owner-only, and make what is already in it owner-only.
pub(crate) fn secure_data_dir(data_dir: &Path) -> std::io::Result<()> {
    create_private_dir(data_dir)?;
    // Windows: the directory's own DACL is set here; checking it again as a child would only
    // try to undo a failure by resetting it to the profile's ACL.
    #[cfg(windows)]
    secure_root_acl(data_dir);
    #[cfg(not(windows))]
    {
        *PROTECTION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Protection::UnixModes;
        restrict_dir(data_dir);
    }
    for name in PRIVATE_FILES {
        restrict_file(&data_dir.join(name));
    }
    if let Ok(entries) = std::fs::read_dir(data_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            // Backups of a damaged config or database hold the same secrets.
            if name.to_str().is_some_and(|n| n.contains(".bad-")) {
                restrict_file(&entry.path());
            }
        }
    }
    for dir in PRIVATE_DIRS {
        let dir = data_dir.join(dir);
        if !dir.is_dir() {
            continue;
        }
        restrict_dir(&dir);
        // The blob store is large and only its folder matters: nobody can reach the files
        // in a folder they cannot enter.
        if dir.ends_with("blobs") {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_file()) {
                    restrict_file(&entry.path());
                }
            }
        }
    }
    Ok(())
}

/// Make the data directory's secret files owner-only again after something outside this
/// crate created them with the default mode (the node key, the bridge's TLS key).
pub(crate) fn restrict_after_start(data_dir: &Path) {
    restrict_file(&data_dir.join("node.key"));
    let tls = data_dir.join("tls");
    if tls.is_dir() {
        restrict_dir(&tls);
        if let Ok(entries) = std::fs::read_dir(&tls) {
            for entry in entries.flatten() {
                restrict_file(&entry.path());
            }
        }
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// 0700 for a directory that is readable or enterable by others. Best effort.
pub(crate) fn restrict_dir(dir: &Path) {
    restrict(dir, 0o700);
}

/// 0600 for a file that is readable or writable by others. Best effort.
pub(crate) fn restrict_file(file: &Path) {
    restrict(file, 0o600);
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    // Not through a link: a link planted in the data directory must not make us change the
    // mode of whatever it points to.
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || meta.permissions().mode() & 0o077 == 0 {
        return;
    }
    if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
        tracing::warn!(%err, "could not make a file in the data directory private");
    }
}

/// The owner-only DACL on the data directory itself; what is in it inherits it.
#[cfg(windows)]
fn secure_root_acl(data_dir: &Path) {
    // A fresh outcome for this start.
    *PROTECTION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Protection::NotChecked;
    match crate::windows_acl::secure_dir(data_dir) {
        Ok(false) => record(Protection::OwnerOnly),
        Ok(true) => {
            tracing::info!("made the data directory private to this user (Windows ACL)");
            record(Protection::Repaired);
        }
        Err(err) => {
            // The error is the system's message, without the path (it names the user).
            tracing::warn!(%err, "could not make the data directory private to this user");
            record(Protection::Failed);
        }
    }
}

/// Windows: something in the data directory that grants access to anyone but the user and
/// SYSTEM goes back to inheriting the directory's DACL. The mode is a Unix notion.
#[cfg(windows)]
fn restrict(path: &Path, _mode: u32) {
    // Where the directory itself could not be made private (a file system without ACLs),
    // its contents cannot be either; one warning is enough.
    if protection() == Protection::Failed {
        return;
    }
    // Not through a link, as on Unix.
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    match crate::windows_acl::repair_child(path) {
        Ok(false) => {}
        Ok(true) => record(Protection::Repaired),
        Err(err) => {
            tracing::warn!(%err, "could not make a file in the data directory private");
            record(Protection::Failed);
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn restrict(_path: &Path, _mode: u32) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// A data directory as earlier versions left it under umask 002.
    #[test]
    fn an_existing_data_dir_is_made_owner_only() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("lightning");
        for dir in ["", "tls", "logs", "blobs", "tmp"] {
            std::fs::create_dir_all(data.join(dir)).unwrap();
            std::fs::set_permissions(data.join(dir), std::fs::Permissions::from_mode(0o775))
                .unwrap();
        }
        let files = [
            "config.toml",
            "config.toml.bad-20261129-101500",
            "lightning.db",
            "lightning.db-wal",
            "node.key",
            "tls/bridge_key.der",
            "tls/bridge_cert.der",
            "logs/lightning.log.2026-11-29",
            "tmp/x.zip",
        ];
        for file in files {
            std::fs::write(data.join(file), b"secret").unwrap();
            std::fs::set_permissions(data.join(file), std::fs::Permissions::from_mode(0o664))
                .unwrap();
        }
        // Something the user keeps elsewhere, linked into the data dir, is left alone.
        let outside = root.path().join("outside.txt");
        std::fs::write(&outside, b"mine").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&outside, data.join("lightning.db-shm")).unwrap();

        secure_data_dir(&data).unwrap();

        for dir in ["", "tls", "logs", "blobs", "tmp"] {
            assert_eq!(mode(&data.join(dir)), 0o700, "{dir}");
        }
        for file in files {
            assert_eq!(mode(&data.join(file)), 0o600, "{file}");
        }
        assert_eq!(mode(&outside), 0o644);
    }

    #[test]
    fn a_new_data_dir_is_created_owner_only() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("a/b/lightning");
        secure_data_dir(&data).unwrap();
        assert_eq!(mode(&data), 0o700);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::windows_acl::{grant_everyone_read, read_dacl_of};

    /// Only the user and SYSTEM can get in, whether by inheritance or not.
    fn assert_private(path: &Path) {
        let dacl = read_dacl_of(path).unwrap();
        assert!(dacl.only_user_and_system(), "{}: {dacl:?}", path.display());
    }

    /// A data directory as 0.1.0 left it (the inherited ACL), plus a file a tool opened up.
    #[test]
    fn an_existing_data_dir_is_made_owner_only() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("lightning");
        for dir in ["", "tls", "logs", "blobs", "tmp"] {
            std::fs::create_dir_all(data.join(dir)).unwrap();
        }
        let files = [
            "config.toml",
            "config.toml.bad-20261129-101500",
            "lightning.db",
            "lightning.db-wal",
            "node.key",
            "tls/bridge_key.der",
            "logs/lightning.log.2026-11-29",
            "tmp/x.zip",
            "blobs/data.bin",
        ];
        for file in files {
            std::fs::write(data.join(file), b"secret").unwrap();
        }
        grant_everyone_read(&data.join("node.key")).unwrap();
        grant_everyone_read(&data.join("tls")).unwrap();

        secure_data_dir(&data).unwrap();

        let dacl = read_dacl_of(&data).unwrap();
        assert!(dacl.protected, "{dacl:?}");
        for dir in ["", "tls", "logs", "blobs", "tmp"] {
            assert_private(&data.join(dir));
        }
        for file in files {
            assert_private(&data.join(file));
        }
        assert_ne!(protection(), Protection::Failed);
        // A second start finds nothing to do.
        secure_data_dir(&data).unwrap();
        assert_private(&data.join("node.key"));
    }

    #[test]
    fn a_new_data_dir_is_created_owner_only() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("a/b/lightning");
        secure_data_dir(&data).unwrap();
        assert!(read_dacl_of(&data).unwrap().protected);
        std::fs::write(data.join("lightning.db"), b"x").unwrap();
        assert_private(&data.join("lightning.db"));
        // The folders above it are the user's and are left alone.
        assert!(!read_dacl_of(&root.path().join("a")).unwrap().protected);
    }
}
