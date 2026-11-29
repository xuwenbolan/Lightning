//! Putting a finished temp file or folder under its final name without replacing anything.
//!
//! Everything received is written under a temporary name first (see `safe_path::temp_sibling`)
//! and only gets its real name once it is complete. These two functions are that last step.
//! They pick a free name with `safe_path::unique_destination` and take it in a way that fails
//! instead of replacing when something else got there first, then try the next name.

use crate::received_mark::{mark_received, mark_received_tree};
use crate::safe_path::{sanitize_leaf_name, unique_destination};
use std::io;
use std::path::{Path, PathBuf};

/// How many names are tried before giving up. Each failed round means another writer took
/// the name between looking and taking it, which does not happen thousands of times.
const MAX_ROUNDS: usize = 1000;

/// Give the finished file `temp` the name `file_name` in `dir`, or the next free variant
/// (`name (2).ext`). Never replaces an existing entry and never follows a link at the final
/// path. `temp` must be on the same file system (a sibling in `dir` is). Returns the final path.
///
/// Whatever is placed here was received, so it gets the system's download mark first
/// ([`mark_received`]): it never shows under its final name without it.
pub fn place_file(temp: &Path, dir: &Path, file_name: &str) -> io::Result<PathBuf> {
    mark_received(temp);
    for _ in 0..MAX_ROUNDS {
        let dest = unique_destination(dir, &sanitize_leaf_name(file_name));
        // A hard link is the one portable operation that both refuses to replace and makes
        // the complete file appear in a single step.
        match std::fs::hard_link(temp, &dest) {
            Ok(()) => {
                // The content is in place under its final name; a temp name that lingers
                // is only clutter.
                let _ = std::fs::remove_file(temp);
                return Ok(dest);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            // No hard links here (FAT, exFAT, some network and phone storage).
            Err(_) => {}
        }
        // Reserve the name with an empty file that only this call can have created, then
        // rename over that. For an instant the name holds nothing rather than a partial file.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
        {
            Ok(_) => {
                return match std::fs::rename(temp, &dest) {
                    Ok(()) => Ok(dest),
                    Err(err) => {
                        let _ = std::fs::remove_file(&dest);
                        Err(err)
                    }
                };
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free file name found",
    ))
}

/// Give the finished folder `temp` the name `name` in `dir`, or the next free variant. An
/// existing folder is never merged into, an existing file never replaced.
/// Everything in it gets the download mark first, as with [`place_file`].
pub fn place_dir(temp: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    mark_received_tree(temp);
    for _ in 0..MAX_ROUNDS {
        let dest = unique_destination(dir, &sanitize_leaf_name(name));
        match std::fs::rename(temp, &dest) {
            Ok(()) => return Ok(dest),
            // Renaming a folder onto something that exists fails on every platform (unless
            // it is an empty folder on Unix, which loses nothing): the name was taken after
            // `unique_destination` looked.
            Err(_) if dest.symlink_metadata().is_ok() => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free folder name found",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safe_path::temp_sibling;
    use tempfile::tempdir;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_file_is_placed_next_to_an_existing_one_not_over_it() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"mine").unwrap();

        for expected in ["a (2).txt", "a (3).txt"] {
            let temp = temp_sibling(&dir.path().join("a.txt"));
            std::fs::write(&temp, b"received").unwrap();
            let placed = place_file(&temp, dir.path(), "a.txt").unwrap();
            assert_eq!(placed, dir.path().join(expected));
            assert_eq!(std::fs::read(&placed).unwrap(), b"received");
        }
        assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"mine");
        // No temp names are left behind.
        assert_eq!(names(dir.path()), ["a (2).txt", "a (3).txt", "a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_final_name_is_neither_followed_nor_replaced() {
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();
        std::os::unix::fs::symlink(&victim, dir.path().join("a.txt")).unwrap();

        let temp = temp_sibling(&dir.path().join("a.txt"));
        std::fs::write(&temp, b"received").unwrap();
        let placed = place_file(&temp, dir.path(), "a.txt").unwrap();

        assert_eq!(placed, dir.path().join("a (2).txt"));
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert!(dir
            .path()
            .join("a.txt")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn a_folder_is_never_merged_into_an_existing_one() {
        let dir = tempdir().unwrap();
        let existing = dir.path().join("photos");
        std::fs::create_dir(&existing).unwrap();
        std::fs::write(existing.join("mine.jpg"), b"mine").unwrap();

        let temp = dir.path().join(".staging");
        std::fs::create_dir(&temp).unwrap();
        std::fs::write(temp.join("mine.jpg"), b"received").unwrap();
        let placed = place_dir(&temp, dir.path(), "photos").unwrap();

        assert_eq!(placed, dir.path().join("photos (2)"));
        assert_eq!(std::fs::read(existing.join("mine.jpg")).unwrap(), b"mine");
        assert_eq!(std::fs::read(placed.join("mine.jpg")).unwrap(), b"received");
        assert_eq!(names(dir.path()), ["photos", "photos (2)"]);
    }
}
