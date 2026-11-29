//! The database file is created readable by its owner only.
//!
//! It holds clipboard history, share links with their keys and the phones' signing keys.
//! SQLite gives the `-wal` and `-shm` files it creates the mode of the database file, so
//! the file must exist with the right mode BEFORE it is opened; changing it afterwards
//! leaves a window and misses sidecar files created later.

use std::path::Path;

pub(super) fn create_owner_only(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
        // Files from earlier versions, which used the default mode. Not through a link.
        for suffix in ["", "-wal", "-shm"] {
            let mut file = path.as_os_str().to_owned();
            file.push(suffix);
            let file = Path::new(&file);
            if let Ok(meta) = std::fs::symlink_metadata(file) {
                if meta.is_file() && meta.permissions().mode() & 0o077 != 0 {
                    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use crate::StateDb;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &std::path::Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_database_and_its_sidecars_are_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        let db = StateDb::open(&path).unwrap();
        db.list_shares().unwrap();
        assert_eq!(mode(&path), 0o600);
        for sidecar in ["lightning.db-wal", "lightning.db-shm"] {
            let sidecar = dir.path().join(sidecar);
            if sidecar.exists() {
                assert_eq!(mode(&sidecar), 0o600, "{}", sidecar.display());
            }
        }
        drop(db);

        // A database from an earlier version is tightened when it is opened.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _db = StateDb::open(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
    }
}
