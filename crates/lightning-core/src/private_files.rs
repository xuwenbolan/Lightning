//! Keeping the data directory private to the user who runs the app.
//!
//! It holds the node's secret key (anyone with it can pose as this desktop to every device
//! that trusts it), the bridge's TLS key and phone keys, the OpenList password, clipboard
//! history and share links. Earlier versions created all of it with the default mode, so
//! under a umask of 002 or 022 the files were readable by other local users wherever the
//! home directory is traversable, and by anything that copies the directory around.
//!
//! On Unix the directory and everything secret in it are made owner-only (0700 / 0600),
//! also on existing installs, every time the app starts. On Windows the data directory is
//! under `%APPDATA%`, which inherits the user profile's ACL (the user, SYSTEM and
//! Administrators); nothing is changed there. macOS keeps it under `~/Library`, which is
//! 0700 already, and gets the same treatment as Linux anyway.

use std::path::Path;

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
    restrict_dir(data_dir);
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

#[cfg(not(unix))]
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
