//! Reading the operating system's proxy settings, and hearing when they change.
//!
//! - macOS: `SCDynamicStoreCopyProxies`, with a notification on
//!   `State:/Network/Global/Proxies`.
//! - Windows: the user's WinINET settings, else the machine's WinHTTP proxy, with
//!   `RegNotifyChangeKeyValue` on the user's `Internet Settings` key.
//! - Linux and other Unix systems: GNOME (`gsettings`) or KDE (`kioslaverc`) where that
//!   desktop runs. No notification: they are read again on network changes and on a timer.
//!
//! PAC scripts and WPAD are run by the system as well ([`evaluate_pac`]): CFNetwork on macOS,
//! WinHTTP on Windows.
//!
//! The environment variables are a separate snapshot ([`SystemProxySnapshot::from_process_env`]);
//! which of the two wins is the plan's decision.

pub mod parse;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod pac_macos;
#[cfg(windows)]
mod pac_windows;
#[cfg(all(unix, not(target_os = "macos")))]
mod unix;
#[cfg(windows)]
mod windows;

use crate::pac::{PacEntry, PacError};
use crate::snapshot::{PacSource, SystemProxySnapshot};
use tokio::sync::watch;
use url::Url;

/// The system can run PAC scripts (macOS: CFNetwork, Windows: WinHTTP). Elsewhere a PAC
/// setting is reported, not used.
pub const PAC_SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

/// Ask the system's PAC engine which proxies `url` takes under `source`. Blocking, up to
/// [`EVALUATION_TIMEOUT`](crate::pac::EVALUATION_TIMEOUT) (a hung WPAD lookup can take
/// longer: run it on a thread of its own).
pub fn evaluate_pac(source: &PacSource, url: &Url) -> Result<Vec<PacEntry>, PacError> {
    #[cfg(target_os = "macos")]
    {
        pac_macos::evaluate(source, url)
    }
    #[cfg(windows)]
    {
        pac_windows::evaluate(source, url)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (source, url);
        Err(PacError(
            "this system has no PAC engine; the automatic configuration is not used".into(),
        ))
    }
}

/// Read the operating system's proxy settings now. Blocking, and quick (on Linux it may run
/// `gsettings`, bounded to two seconds): call it from a blocking context where it matters.
pub fn read_system_proxies() -> SystemProxySnapshot {
    #[cfg(target_os = "macos")]
    {
        macos::read()
    }
    #[cfg(windows)]
    {
        windows::read()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        unix::read()
    }
    #[cfg(not(any(unix, windows)))]
    {
        SystemProxySnapshot::none()
    }
}

/// A counter that moves whenever the operating system reports a change of its proxy
/// settings. One watcher thread per process, started on first use; `None` where the system
/// has no such notification (or it could not be set up).
pub fn native_change_notifier() -> Option<watch::Receiver<u64>> {
    use std::sync::OnceLock;
    static NOTIFIER: OnceLock<Option<watch::Receiver<u64>>> = OnceLock::new();
    NOTIFIER
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            {
                macos::spawn_notifier()
            }
            #[cfg(windows)]
            {
                windows::spawn_notifier()
            }
            #[cfg(not(any(target_os = "macos", windows)))]
            {
                None
            }
        })
        .clone()
}
