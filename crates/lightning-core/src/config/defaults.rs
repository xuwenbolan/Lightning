//! Defaults that depend on the machine: the device name and the download folder.

use super::validate::MAX_DEVICE_NAME_CHARS;
use directories::{BaseDirs, UserDirs};
use std::path::PathBuf;
use std::sync::OnceLock;

/// The name this computer goes by, cleaned up for use as a device name. Looked up once per
/// process: `AppConfig::default()` runs for every config read.
pub(super) fn device_name() -> String {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        system_names()
            .into_iter()
            .find_map(|raw| clean_device_name(&raw))
            .unwrap_or_else(|| fallback_device_name().to_owned())
    })
    .clone()
}

/// Where received files go unless the user picks a folder: `Downloads/Lightning`. Always a
/// full path, which the settings require.
pub(super) fn download_dir() -> PathBuf {
    UserDirs::new()
        .and_then(|dirs| dirs.download_dir().map(|d| d.to_path_buf()))
        .or_else(|| BaseDirs::new().map(|dirs| dirs.home_dir().join("Downloads")))
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(std::env::temp_dir)
        .join("Lightning")
}

/// Candidates, best first. The `HOSTNAME` variable the earlier code read is a shell variable
/// that apps started from the Dock, the Start menu or zsh never see, so every Mac was called
/// "Lightning-Device".
fn system_names() -> Vec<String> {
    let mut names = friendly_names();
    names.push(gethostname::gethostname().to_string_lossy().into_owned());
    names
}

/// The name the user gave the Mac in System Settings ("Alice's MacBook Pro"); the host name
/// is a mangled form of it ("Alices-MacBook-Pro.local").
#[cfg(target_os = "macos")]
fn friendly_names() -> Vec<String> {
    std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .into_iter()
        .collect()
}

/// Always set on Windows, also for GUI apps; the host name there is the same name.
#[cfg(windows)]
fn friendly_names() -> Vec<String> {
    std::env::var("COMPUTERNAME").ok().into_iter().collect()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn friendly_names() -> Vec<String> {
    Vec::new()
}

/// A usable device name from a system name: the first label of a host name
/// (`alice-laptop.example.com` is `alice-laptop`, `Alices-MacBook-Pro.local` is
/// `Alices-MacBook-Pro`), without control characters, at most [`MAX_DEVICE_NAME_CHARS`]
/// characters. `None` for names that say nothing (`localhost`, blank).
fn clean_device_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    // A friendly name can contain dots ("J. Smith's Mac"); a host name with dots is
    // qualified, and only its first label names the machine.
    let looks_like_host = !trimmed.contains(' ')
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    let name = if looks_like_host {
        trimmed.split('.').next().unwrap_or_default()
    } else {
        trimmed
    };
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DEVICE_NAME_CHARS)
        .collect();
    let name = name.trim();
    let says_nothing = name.is_empty()
        || name.eq_ignore_ascii_case("localhost")
        || name.eq_ignore_ascii_case("localhost.localdomain");
    (!says_nothing).then(|| name.to_owned())
}

fn fallback_device_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Mac"
    } else if cfg!(windows) {
        "Windows PC"
    } else {
        "Linux PC"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_names_are_cleaned_up() {
        let clean = |raw: &str| clean_device_name(raw);
        assert_eq!(
            clean("Alices-MacBook-Pro.local\n").as_deref(),
            Some("Alices-MacBook-Pro")
        );
        assert_eq!(
            clean("alice-laptop.corp.example.com").as_deref(),
            Some("alice-laptop")
        );
        assert_eq!(clean("DESKTOP-4F2K9").as_deref(), Some("DESKTOP-4F2K9"));
        // A friendly name keeps its spaces, dots and apostrophes.
        assert_eq!(
            clean("  J. Smith's MacBook Pro \n").as_deref(),
            Some("J. Smith's MacBook Pro")
        );
        assert_eq!(clean("名字的电脑").as_deref(), Some("名字的电脑"));
        assert_eq!(clean("tab\there").as_deref(), Some("tabhere"));
        let long = clean(&"x".repeat(200)).unwrap();
        assert_eq!(long.chars().count(), MAX_DEVICE_NAME_CHARS);
        for nothing in ["", "   ", "localhost", "localhost.localdomain", ".local"] {
            assert_eq!(clean(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn the_defaults_are_usable_settings() {
        let name = device_name();
        assert!(!name.trim().is_empty());
        assert!(name.chars().count() <= MAX_DEVICE_NAME_CHARS);
        assert_ne!(name, "Lightning-Device");
        assert!(download_dir().is_absolute());
        let config = super::super::AppConfig::default();
        let issues: Vec<_> = config
            .issues()
            .into_iter()
            .filter(|i| i.field == "device_name" || i.field == "download_dir")
            .collect();
        assert!(issues.is_empty(), "{issues:?}");
    }
}
