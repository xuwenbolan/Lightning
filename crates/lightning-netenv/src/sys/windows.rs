//! Windows: the WinINET settings of the user (what Settings > Network > Proxy and the proxy
//! apps write), else the machine-wide WinHTTP proxy.

use super::parse::{
    snapshot_from_winhttp, snapshot_from_wininet, wininet_auto_detect, WinInetValues,
};
use crate::snapshot::SystemProxySnapshot;
use tokio::sync::watch;
use tracing::debug;
use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegNotifyChangeKeyValue, HKEY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
};

const INTERNET_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
const MACHINE_CONNECTIONS: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Internet Settings\Connections";

pub(super) fn read() -> SystemProxySnapshot {
    let user = read_wininet();
    if user.is_active() || user.pac.is_some() {
        return user;
    }
    read_winhttp()
}

fn read_wininet() -> SystemProxySnapshot {
    let Ok(key) = CURRENT_USER.open(INTERNET_SETTINGS) else {
        return SystemProxySnapshot::none();
    };
    let auto_detect = key
        .open("Connections")
        .and_then(|connections| connections.get_value("DefaultConnectionSettings"))
        .map(|blob| wininet_auto_detect(&blob))
        .unwrap_or(false);
    let values = WinInetValues {
        proxy_enable: key.get_u32("ProxyEnable").is_ok_and(|v| v != 0),
        proxy_server: key.get_string("ProxyServer").ok(),
        proxy_override: key.get_string("ProxyOverride").ok(),
        auto_config_url: key.get_string("AutoConfigURL").ok(),
        auto_detect,
    };
    snapshot_from_wininet(&values)
}

fn read_winhttp() -> SystemProxySnapshot {
    LOCAL_MACHINE
        .open(MACHINE_CONNECTIONS)
        .and_then(|key| key.get_value("WinHttpSettings"))
        .map(|blob| snapshot_from_winhttp(&blob))
        .unwrap_or_default()
}

/// A thread that waits for changes under the user's `Internet Settings` key.
pub(super) fn spawn_notifier() -> Option<watch::Receiver<u64>> {
    let (tx, rx) = watch::channel(0u64);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();
    let spawned = std::thread::Builder::new()
        .name("lightning-proxy-watch".into())
        .spawn(move || {
            // Opened here: the key handle stays on this thread.
            let Ok(key) = CURRENT_USER.open(INTERNET_SETTINGS) else {
                let _ = ready_tx.send(false);
                return;
            };
            let _ = ready_tx.send(true);
            loop {
                // SAFETY: `key` is an open registry key for the whole call; no event handle
                // is passed, so the call blocks until something under the key changes.
                let status = unsafe {
                    RegNotifyChangeKeyValue(
                        key.as_raw() as HKEY,
                        1,
                        REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME,
                        std::ptr::null_mut(),
                        0,
                    )
                };
                if status != ERROR_SUCCESS {
                    debug!(status, "stopped watching the proxy settings");
                    return;
                }
                tx.send_modify(|count| *count = count.wrapping_add(1));
            }
        });
    if spawned.is_err() {
        return None;
    }
    match ready_rx.recv() {
        Ok(true) => Some(rx),
        _ => None,
    }
}
