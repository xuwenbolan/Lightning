//! Linux and other Unix desktops: GNOME's or KDE's proxy settings, where that desktop runs.
//! Proxy settings in the environment are read separately (see the plan).

use super::parse::{snapshot_from_gsettings, snapshot_from_kioslaverc};
use crate::snapshot::SystemProxySnapshot;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The longest a `gsettings` call may take.
const GSETTINGS_TIMEOUT: Duration = Duration::from_secs(2);

/// Desktops that keep their proxy settings in `org.gnome.system.proxy`.
const GNOME_LIKE: &[&str] = &[
    "gnome",
    "unity",
    "cinnamon",
    "budgie",
    "pantheon",
    "x-cinnamon",
];

pub(super) fn read() -> SystemProxySnapshot {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let desktops: Vec<&str> = desktop.split(':').collect();
    if desktops.contains(&"kde") {
        if let Some(content) = kioslaverc_path().and_then(|path| std::fs::read_to_string(path).ok())
        {
            return snapshot_from_kioslaverc(&content);
        }
    }
    if desktops.iter().any(|d| GNOME_LIKE.contains(d)) {
        if let Some(output) = gsettings_proxy() {
            return snapshot_from_gsettings(&output);
        }
    }
    SystemProxySnapshot::none()
}

fn kioslaverc_path() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("kioslaverc"))
}

/// `gsettings list-recursively org.gnome.system.proxy`, or `None` when it is not there, fails
/// or takes too long.
fn gsettings_proxy() -> Option<String> {
    let mut child = Command::new("gsettings")
        .args(["list-recursively", "org.gnome.system.proxy"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if started.elapsed() > GSETTINGS_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut output = String::new();
    // A few hundred bytes; the pipe never fills before the process ends.
    child
        .stdout
        .take()?
        .take(64 * 1024)
        .read_to_string(&mut output)
        .ok()?;
    Some(output)
}
