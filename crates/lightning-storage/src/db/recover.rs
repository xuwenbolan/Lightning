//! Opening the state database when it may be damaged.
//!
//! A database file that SQLite says is not a database or is malformed (cut short by a full
//! disk, a crash of the file system, a bad copy) used to make every start fail. The app
//! cannot repair it, but it can keep it for the user and start with an empty one: history,
//! shares and paired devices are lost, the app works again, and nothing is deleted.
//!
//! Only call this while holding the data directory for this process alone: moving the
//! file aside under another process that has it open would split the two.

use super::StateDb;
use crate::StorageError;
use chrono::Utc;
use rusqlite::ErrorCode;
use std::path::{Path, PathBuf};
use tracing::warn;

/// What [`StateDb::open_or_set_aside`] found.
#[derive(Debug)]
pub struct OpenedDb {
    pub db: StateDb,
    /// Where the damaged database was moved, when it was.
    pub set_aside: Option<PathBuf>,
}

impl StateDb {
    /// Open the database at `path`; if it is damaged, move it (and its `-wal` / `-shm`
    /// files) to `<name>.bad-<time>` and start an empty one. Errors that are not damage
    /// (permissions, a locked or full disk) are returned as they are.
    pub fn open_or_set_aside(path: impl AsRef<Path>) -> Result<OpenedDb, StorageError> {
        let path = path.as_ref();
        let damage = match StateDb::open(path) {
            Ok(db) => match db.integrity_problem() {
                Ok(None) => {
                    return Ok(OpenedDb {
                        db,
                        set_aside: None,
                    })
                }
                Ok(Some(problem)) => problem,
                Err(err) if is_damage(&err) => err.to_string(),
                Err(err) => return Err(err),
            },
            Err(err) if is_damage(&err) => err.to_string(),
            Err(err) => return Err(err),
        };
        let backup = set_aside(path)?;
        // The kind of damage only; never a row.
        warn!(
            damage = %damage.chars().take(200).collect::<String>(),
            "the state database is damaged; it was set aside and an empty one created"
        );
        Ok(OpenedDb {
            db: StateDb::open(path)?,
            set_aside: Some(backup),
        })
    }

    /// `None` when SQLite's quick check passes, otherwise its first complaint.
    fn integrity_problem(&self) -> Result<Option<String>, StorageError> {
        let conn = self.conn();
        let first: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        Ok((first != "ok").then_some(first))
    }
}

fn is_damage(err: &StorageError) -> bool {
    matches!(
        err,
        StorageError::Database(rusqlite::Error::SqliteFailure(e, _))
            if matches!(e.code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

/// Move the database and its sidecar files out of the way, keeping them together.
fn set_aside(path: &Path) -> Result<PathBuf, StorageError> {
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    // A rename replaces what is at the target: an earlier backup from the same second
    // (two damaged starts in a row) must not be overwritten.
    let backup = (1..)
        .map(|n| {
            let mut backup = path.as_os_str().to_owned();
            backup.push(format!(".bad-{stamp}"));
            if n > 1 {
                backup.push(format!("-{n}"));
            }
            PathBuf::from(backup)
        })
        .find(|candidate| std::fs::symlink_metadata(candidate).is_err())
        .expect("an unused name");
    for suffix in ["-wal", "-shm", ""] {
        let mut from = path.as_os_str().to_owned();
        from.push(suffix);
        let mut to = backup.as_os_str().to_owned();
        to.push(suffix);
        match std::fs::rename(&from, &to) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_proto::{TransferDirection, TransferProgressEvent};

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A healthy database with enough rows to span many pages.
    fn write_db(path: &Path) {
        let db = StateDb::open(path).unwrap();
        for i in 0..400 {
            let name = format!("{i}-{}", "x".repeat(200));
            db.upsert_transfer(&TransferProgressEvent::started(
                TransferDirection::Receive,
                name,
            ))
            .unwrap();
        }
        db.conn()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }

    #[test]
    fn a_healthy_database_is_opened_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        write_db(&path);
        let opened = StateDb::open_or_set_aside(&path).unwrap();
        assert!(opened.set_aside.is_none());
        assert_eq!(opened.db.list_transfers(1000).unwrap().len(), 400);
    }

    #[test]
    fn a_file_that_is_not_a_database_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        std::fs::write(
            &path,
            b"this is not an sqlite file, just text that got here",
        )
        .unwrap();

        let opened = StateDb::open_or_set_aside(&path).unwrap();
        let backup = opened.set_aside.expect("set aside");
        assert!(backup
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("lightning.db.bad-"));
        // Kept byte for byte for the user; the new one works.
        assert!(std::fs::read(&backup).unwrap().starts_with(b"this is not"));
        assert!(opened.db.list_transfers(10).unwrap().is_empty());
        opened
            .db
            .upsert_transfer(&TransferProgressEvent::started(
                TransferDirection::Send,
                "after",
            ))
            .unwrap();
    }

    #[test]
    fn a_truncated_database_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        write_db(&path);
        let len = std::fs::metadata(&path).unwrap().len();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(len / 2).unwrap();
        drop(file);

        let opened = StateDb::open_or_set_aside(&path).unwrap();
        assert!(opened.set_aside.is_some(), "a cut file must not pass");
        assert!(opened.db.list_transfers(10).unwrap().is_empty());
        let names = files(dir.path());
        assert!(
            names.iter().any(|n| n.starts_with("lightning.db.bad-")),
            "{names:?}"
        );
    }

    /// Files that open fine are never moved, however unusual: an empty file (SQLite makes
    /// it a database) and one from a newer version (its rows are skipped where unreadable).
    #[test]
    fn empty_and_newer_databases_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        std::fs::write(&path, b"").unwrap();
        let opened = StateDb::open_or_set_aside(&path).unwrap();
        assert!(opened.set_aside.is_none());
        drop(opened);

        write_db(&path);
        rusqlite::Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        let opened = StateDb::open_or_set_aside(&path).unwrap();
        assert!(opened.set_aside.is_none(), "a newer database is not damage");
        assert_eq!(opened.db.schema_version().unwrap(), 99);
        assert_eq!(opened.db.list_transfers(1000).unwrap().len(), 400);
    }

    /// Two damaged starts within a second keep both damaged files.
    #[test]
    fn a_second_set_aside_keeps_the_first_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        let mut backups = Vec::new();
        for text in [&b"first damaged file"[..], b"second damaged file"] {
            std::fs::write(&path, text).unwrap();
            backups.push(set_aside(&path).unwrap());
        }
        assert_ne!(backups[0], backups[1]);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), b"first damaged file");
        assert_eq!(std::fs::read(&backups[1]).unwrap(), b"second damaged file");
    }

    #[test]
    fn errors_that_are_not_damage_are_not_treated_as_damage() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the file should be: an i/o error, not damage.
        let path = dir.path().join("lightning.db");
        std::fs::create_dir(&path).unwrap();
        assert!(StateDb::open_or_set_aside(&path).is_err());
        assert!(path.is_dir(), "left where it was");
    }

    /// A database the user cannot write (restored from a backup read-only) may fail to
    /// open, but it is not damage: it stays where it is.
    #[cfg(unix)]
    #[test]
    fn a_read_only_database_is_not_set_aside() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lightning.db");
        write_db(&path);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        if let Ok(opened) = StateDb::open_or_set_aside(&path) {
            assert!(opened.set_aside.is_none());
        }
        assert!(path.is_file());
        assert!(
            !files(dir.path()).iter().any(|n| n.contains(".bad-")),
            "{:?}",
            files(dir.path())
        );
    }
}
