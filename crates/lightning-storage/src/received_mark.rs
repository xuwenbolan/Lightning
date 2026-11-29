//! The mark the operating system puts on files that came from elsewhere (SP-10).
//!
//! A browser marks what it downloads, and the system then asks before opening it: macOS
//! Gatekeeper looks for the `com.apple.quarantine` attribute, Windows SmartScreen and Office
//! for a `Zone.Identifier` stream. Files Lightning receives come from other machines just the
//! same (a link from a stranger, a push from a paired device), so they carry the same mark.
//! Without it a received program would open without any of those checks.
//!
//! Every receive path marks what it wrote while it is still under its temporary name (the
//! P2P export's staging folder, `place_file` / `place_dir`, bridge uploads), so nothing ever
//! appears under its final name unmarked. Hard links share the mark (it belongs to the file,
//! not to the name).
//!
//! Best effort: a file system that cannot hold the mark (FAT and exFAT on Windows, some
//! network shares) does not make the receive fail. Elsewhere (Linux) there is no such mark
//! and this does nothing.

use std::path::Path;

/// The value of `com.apple.quarantine`: flags (0081: downloaded, not yet opened), the time
/// in hex seconds, the agent that downloaded it.
#[cfg(any(target_os = "macos", test))]
fn quarantine_value(now_secs: u64) -> String {
    format!("0081;{now_secs:08x};Lightning;")
}

/// What `Zone.Identifier` says: zone 3, the internet. A paired device on the same Wi-Fi is
/// no more trustworthy about what it sends than a website.
#[cfg(any(windows, test))]
const ZONE_IDENTIFIER: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

/// Mark one received file or folder. Symbolic links are left alone. Never fails; what could
/// not be marked is logged.
pub fn mark_received(path: &Path) {
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if let Err(err) = os::mark(path, meta.is_dir()) {
        tracing::debug!(%err, "could not mark a received file as downloaded");
    }
}

/// [`mark_received`] for `root` and everything below it (not following links).
pub fn mark_received_tree(root: &Path) {
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        match entry {
            Ok(entry) => mark_received(entry.path()),
            Err(err) => tracing::debug!(%err, "could not look into a received folder"),
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const NAME: &[u8] = b"com.apple.quarantine\0";

    /// Folders are marked too: an app is a folder (`Name.app`), and Gatekeeper looks at it.
    pub(super) fn mark(path: &Path, _is_dir: bool) -> io::Result<()> {
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let value = super::quarantine_value(now);
        // SAFETY: both strings are NUL-terminated and live across the call; `value` is passed
        // with its length and is only read.
        let rc = unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                NAME.as_ptr().cast(),
                value.as_ptr().cast(),
                value.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(windows)]
mod os {
    use std::ffi::OsString;
    use std::io;
    use std::path::Path;

    /// Files only: the zone of a folder is not what anything checks.
    pub(super) fn mark(path: &Path, is_dir: bool) -> io::Result<()> {
        if is_dir {
            return Ok(());
        }
        let mut stream = OsString::from(path.as_os_str());
        stream.push(":Zone.Identifier");
        std::fs::write(stream, super::ZONE_IDENTIFIER)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod os {
    use std::io;
    use std::path::Path;

    pub(super) fn mark(_path: &Path, _is_dir: bool) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn the_marks_say_what_the_systems_look_for() {
        assert_eq!(quarantine_value(0x6500_0000), "0081;65000000;Lightning;");
        assert!(ZONE_IDENTIFIER.starts_with("[ZoneTransfer]\r\n"));
        assert!(ZONE_IDENTIFIER.contains("ZoneId=3"));
    }

    /// Marking leaves the content alone, also where there is no mark to set, and a folder
    /// that is gone or a link is no error.
    #[test]
    fn marking_never_changes_or_breaks_anything() {
        let dir = tempdir().unwrap();
        let sub = dir.path().join("photos");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("a.jpg"), b"jpeg").unwrap();
        std::fs::write(dir.path().join("run.sh"), b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hosts", dir.path().join("link")).unwrap();

        mark_received_tree(dir.path());
        mark_received(&dir.path().join("missing"));

        assert_eq!(std::fs::read(sub.join("a.jpg")).unwrap(), b"jpeg");
        assert_eq!(
            std::fs::read(dir.path().join("run.sh")).unwrap(),
            b"#!/bin/sh\n"
        );
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        #[cfg(unix)]
        assert_eq!(names, ["link", "photos", "run.sh"]);
        #[cfg(not(unix))]
        assert_eq!(names, ["photos", "run.sh"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_received_file_and_folder_are_quarantined() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let dir = tempdir().unwrap();
        let app = dir.path().join("Tool.app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join("tool"), b"x").unwrap();
        mark_received_tree(&app);
        for path in [app.clone(), app.join("tool")] {
            let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
            let mut buf = [0u8; 128];
            // SAFETY: NUL-terminated strings, a buffer of the size given.
            let len = unsafe {
                libc::getxattr(
                    c_path.as_ptr(),
                    c"com.apple.quarantine".as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    0,
                    0,
                )
            };
            assert!(len > 0, "{} is not marked", path.display());
            let value = std::str::from_utf8(&buf[..len as usize]).unwrap();
            assert!(value.starts_with("0081;") && value.ends_with(";Lightning;"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_received_file_carries_its_zone() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("setup.exe");
        std::fs::write(&file, b"MZ").unwrap();
        mark_received(&file);
        let mut stream = file.clone().into_os_string();
        stream.push(":Zone.Identifier");
        let zone = std::fs::read_to_string(stream).unwrap();
        assert!(zone.contains("ZoneId=3"));
        assert_eq!(std::fs::read(&file).unwrap(), b"MZ");
    }
}
