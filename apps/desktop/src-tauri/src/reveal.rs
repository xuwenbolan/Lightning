//! "Show in Finder / Explorer" and "Open" for files the app sent or received.
//!
//! The webview only ever names a transfer or a share; the path comes from the record (see
//! `files`). Opening is deliberately narrow: a received file comes from someone else, and one
//! click in Lightning must not be enough to run it. Only well-known document and media types
//! go to their default application; anything else is shown in the file manager, where the
//! system's own safeguards apply to whatever the user does next.

use crate::error::{internal, AppError, CmdResult, ErrorCode};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// What `open_transfer` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Opened {
    /// Handed to the default application (or, for a folder, to the file manager).
    Opened,
    /// Not a type that is opened directly: selected in the file manager instead.
    Revealed,
}

/// Types that carry content for a viewer or editor and no instructions for the system.
/// Lower case, without the dot. Everything not listed is revealed, not opened: programs,
/// scripts, installers, disk images, shortcuts, app bundles, and types nobody has heard of.
const OPENABLE_EXTENSIONS: &[&str] = &[
    // Images
    "avif", "bmp", "gif", "heic", "heif", "ico", "jpeg", "jpg", "png", "psd", "raw", "tif", "tiff",
    "webp", // Audio
    "aac", "aiff", "flac", "m4a", "mp3", "ogg", "opus", "wav", "wma", // Video
    "avi", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "webm", "wmv",
    // Documents. Not the legacy Office formats (.doc, .xls, .ppt) nor .rtf: they can carry
    // macros or embedded OLE objects, and a received file has no mark-of-the-web yet, so Office
    // would open it outside Protected View.
    "csv", "docx", "epub", "key", "log", "md", "numbers", "odp", "ods", "odt", "pages", "pdf",
    "pptx", "txt", "xlsx",
    // Archives: the default handler unpacks or lists them, it does not run their content.
    "7z", "gz", "rar", "tar", "zip",
];

/// Whether `path` may be handed to its default application.
fn is_openable(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    // A link is opened as whatever it points at, which the name says nothing about.
    if meta.file_type().is_symlink() {
        return false;
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);
    if meta.is_dir() {
        // A folder opens in the file manager, unless the system treats it as a document or
        // program of its own (`Something.app`, `.pkg`, `.workflow`, ...): any extension at
        // all is taken as a sign of that.
        return extension.is_none();
    }
    extension.is_some_and(|ext| OPENABLE_EXTENSIONS.contains(&ext.as_str()))
}

/// The path as recorded, provided something is still there.
fn existing(path: PathBuf) -> CmdResult<PathBuf> {
    if std::fs::symlink_metadata(&path).is_ok() {
        Ok(path)
    } else {
        Err(gone(&path))
    }
}

fn gone(path: &Path) -> AppError {
    AppError::new(
        ErrorCode::FileNotFound,
        format!(
            "the file is no longer at {} (moved or deleted)",
            path.display()
        ),
    )
}

fn opener(err: impl std::fmt::Display) -> AppError {
    internal(err.to_string())
}

/// Select `path` in the file manager.
pub fn reveal(path: PathBuf) -> CmdResult<()> {
    let path = existing(path)?;
    tauri_plugin_opener::reveal_item_in_dir(&path).map_err(opener)
}

/// Select every one of `paths` that still exists.
pub fn reveal_all(paths: Vec<PathBuf>) -> CmdResult<()> {
    let present: Vec<PathBuf> = paths
        .iter()
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .cloned()
        .collect();
    if present.is_empty() {
        return Err(match paths.first() {
            Some(first) => gone(first),
            None => AppError::new(ErrorCode::FileNotFound, "the share has no local files"),
        });
    }
    tauri_plugin_opener::reveal_items_in_dir(&present).map_err(opener)
}

/// Open `path` with its default application if it is safe to; otherwise reveal it.
pub fn open(path: PathBuf) -> CmdResult<Opened> {
    let path = existing(path)?;
    if is_openable(&path) {
        tauri_plugin_opener::open_path(&path, None::<&str>).map_err(opener)?;
        Ok(Opened::Opened)
    } else {
        tauri_plugin_opener::reveal_item_in_dir(&path).map_err(opener)?;
        Ok(Opened::Revealed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lightning-reveal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"x").unwrap();
        path
    }

    #[test]
    fn documents_and_media_open_directly() {
        let dir = scratch_dir();
        for name in [
            "photo.JPG",
            "clip.mp4",
            "report.pdf",
            "notes.txt",
            "bundle.zip",
        ] {
            assert!(is_openable(&file(&dir, name)), "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn anything_that_could_run_is_only_revealed() {
        let dir = scratch_dir();
        let runnable = [
            "setup.exe",
            "install.msi",
            "run.bat",
            "run.cmd",
            "script.ps1",
            "script.vbs",
            "page.hta",
            "tool.jar",
            "saver.scr",
            "shortcut.lnk",
            "link.url",
            "double.click.command",
            "script.sh",
            "script.py",
            "installer.pkg",
            "image.dmg",
            "automation.workflow",
            "app.desktop",
            "page.html",
            "vector.svg",
            // Office formats that can carry macros or OLE objects.
            "letter.doc",
            "sheet.xls",
            "slides.ppt",
            "macro.docm",
            "note.rtf",
            // A document name in front does not make it one.
            "invoice.pdf.exe",
            // Neither does having no extension, or one nobody knows.
            "README",
            "data.xyz",
        ];
        for name in runnable {
            assert!(!is_openable(&file(&dir, name)), "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_plain_folder_opens_but_a_bundle_does_not() {
        let dir = scratch_dir();
        let folder = dir.join("Holiday photos");
        let bundle = dir.join("Totally Safe.app");
        // A folder that only looks like a document is treated as a bundle too.
        let disguised = dir.join("Report.pdf");
        for path in [&folder, &bundle, &disguised] {
            std::fs::create_dir_all(path).unwrap();
        }
        assert!(is_openable(&folder));
        assert!(!is_openable(&bundle));
        assert!(!is_openable(&disguised));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_never_opened() {
        let dir = scratch_dir();
        let target = file(&dir, "tool.sh");
        let link = dir.join("photo.jpg");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(!is_openable(&link));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_is_gone_is_reported_not_opened() {
        let dir = scratch_dir();
        let gone = dir.join("gone.pdf");
        assert!(!is_openable(&gone));
        let err = existing(gone.clone()).unwrap_err();
        assert_eq!(err.code, ErrorCode::FileNotFound);
        assert!(err.message.contains("gone.pdf"));
        assert!(open(gone.clone()).is_err());
        assert!(reveal(gone.clone()).is_err());
        assert!(reveal_all(vec![gone]).is_err());
        assert!(reveal_all(vec![]).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_result_is_what_the_frontend_expects() {
        assert_eq!(serde_json::to_value(Opened::Opened).unwrap(), "opened");
        assert_eq!(serde_json::to_value(Opened::Revealed).unwrap(), "revealed");
    }
}
