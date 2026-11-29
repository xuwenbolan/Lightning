//! One service per data directory.
//!
//! The desktop app and the CLI use the same data directory by default. Two full services on
//! it fight over the blob store (the second one used to fail deep inside iroh with a
//! database lock error, after its endpoint had briefly been online with the same node key)
//! and would both sweep temp files and close "interrupted" transfers the other one is
//! running. So `LightningService::start` takes an exclusive lock on `lightning.lock` before
//! it touches anything, and holds it for the life of the service. The OS drops the lock when
//! the process ends, however it ends.

use crate::error::{AppError, ErrorCode};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;

const LOCK_FILE: &str = "lightning.lock";

/// Held while a service owns its data directory.
#[derive(Debug)]
pub(crate) struct InstanceLock {
    _file: File,
}

fn open_lock_file(data_dir: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(data_dir.join(LOCK_FILE))
}

impl InstanceLock {
    /// Take the data directory for this process, or fail with `already_running`.
    pub(crate) fn acquire(data_dir: &Path) -> anyhow::Result<Self> {
        let file = open_lock_file(data_dir)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(AppError::new(
                ErrorCode::AlreadyRunning,
                "Lightning is already running with this data directory (the desktop app or \
                 `lightning daemon`)",
            )
            .into()),
            Err(TryLockError::Error(err)) => Err(err.into()),
        }
    }
}

/// Whether a service (in this or another process) holds `data_dir` right now.
pub fn is_data_dir_in_use(data_dir: &Path) -> bool {
    let Ok(file) = open_lock_file(data_dir) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_holder_is_refused_until_the_first_lets_go() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_data_dir_in_use(dir.path()));
        let first = InstanceLock::acquire(dir.path()).unwrap();
        assert!(is_data_dir_in_use(dir.path()));
        let err = InstanceLock::acquire(dir.path()).unwrap_err();
        assert_eq!(ErrorCode::of(&err), ErrorCode::AlreadyRunning);
        drop(first);
        assert!(!is_data_dir_in_use(dir.path()));
        InstanceLock::acquire(dir.path()).unwrap();
    }
}
