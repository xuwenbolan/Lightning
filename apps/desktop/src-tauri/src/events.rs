//! Events the Rust shell sends to the webviews, and the relay for core events.
//!
//! Every window's default `listen()` receives every event, including ones addressed to a
//! single window, so window-specific payloads carry the window label.

use serde::Serialize;
use tokio::sync::broadcast::{self, error::RecvError};
use tracing::warn;

/// A core `AppEvent`.
pub const CORE_EVENT: &str = "lightning://event";
/// Core events were dropped; the frontend must refetch what events normally keep fresh.
pub const RESYNC: &str = "lightning://resync";
/// The saved config (and the native state derived from it) changed. No payload: the config
/// holds the OpenList password, so windows refetch it instead.
pub const CONFIG_CHANGED: &str = "lightning://config-changed";
/// Rust showed and focused a window.
pub const WINDOW_SHOWN: &str = "lightning://window-shown";
/// Rust hid a window.
pub const WINDOW_HIDDEN: &str = "lightning://window-hidden";
/// Paths are waiting for Quick Send (`take_quick_send_paths`).
pub const QUICK_SEND_PATHS: &str = "lightning://quick-send-paths";
/// The updater's state changed; the payload is the whole `UpdateStatus`.
pub const UPDATE_STATUS: &str = "lightning://update-status";
/// A version became ready to install; the payload is the version. Older than
/// `UPDATE_STATUS` and implied by it, kept for listeners written against it.
pub const UPDATE_READY: &str = "lightning://update-ready";
/// The main window should switch to a page (a notification was clicked).
pub const NAVIGATE: &str = "lightning://navigate";
/// The trusted devices changed (added, removed, options changed, a phone paired). No payload:
/// windows refetch `list_devices`. The core has no event of its own for these.
pub const DEVICES_CHANGED: &str = "lightning://devices-changed";
/// Clipboard entries were pinned, unpinned or deleted. No payload: windows refetch
/// `list_clipboard`. New entries arrive as the core's `clipboard_received`.
pub const CLIPBOARD_CHANGED: &str = "lightning://clipboard-changed";

/// Tell every window that the device list changed.
pub fn devices_changed(app: &tauri::AppHandle) {
    use tauri::Emitter;
    let _ = app.emit(DEVICES_CHANGED, ());
}

/// Tell every window that clipboard entries changed.
pub fn clipboard_changed(app: &tauri::AppHandle) {
    use tauri::Emitter;
    let _ = app.emit(CLIPBOARD_CHANGED, ());
}

/// Whether a core event means the device list changed, so the windows hear it the same way as
/// a change made through a command.
pub fn changes_devices(event: &lightning_core::AppEvent) -> bool {
    use lightning_core::{AppEvent, PhonePairingOutcome};
    match event {
        AppEvent::InviteAccepted { peer, .. } => {
            matches!(peer, lightning_proto::PairedPeer::Device(_))
        }
        AppEvent::PhonePairing { outcome, .. } => {
            matches!(outcome, PhonePairingOutcome::Paired { .. })
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WindowPayload<'a> {
    pub label: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Resync {
    pub skipped: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Relayed<T> {
    Event(T),
    Resync(Resync),
}

/// Relay everything from `rx` to `sink` until the sending side is gone.
///
/// A burst larger than the channel makes `recv` report the number of dropped events once and
/// then carry on with the oldest one still buffered. That must not end the relay (the UI would
/// stay frozen until restart); the sink is told to resynchronise instead.
pub async fn relay<T: Clone>(mut rx: broadcast::Receiver<T>, mut sink: impl FnMut(Relayed<T>)) {
    loop {
        match rx.recv().await {
            Ok(event) => sink(Relayed::Event(event)),
            Err(RecvError::Lagged(skipped)) => {
                warn!(
                    skipped,
                    "core events were dropped; asking the UI to resynchronise"
                );
                sink(Relayed::Resync(Resync { skipped }));
            }
            Err(RecvError::Closed) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn relay_survives_an_overflow_and_reports_it() {
        let (tx, rx) = broadcast::channel::<u32>(2);
        // Five events into a channel of two: the first three are lost before anyone reads.
        for n in 1..=5 {
            tx.send(n).unwrap();
        }
        let mut seen = Vec::new();
        let relaying = async {
            relay(rx, |item| seen.push(item)).await;
        };
        let feeding = async {
            // Still relaying after the overflow.
            tokio::task::yield_now().await;
            tx.send(6).unwrap();
            drop(tx);
        };
        tokio::join!(relaying, feeding);

        assert_eq!(
            seen,
            vec![
                Relayed::Resync(Resync { skipped: 3 }),
                Relayed::Event(4),
                Relayed::Event(5),
                Relayed::Event(6),
            ]
        );
    }

    #[tokio::test]
    async fn relay_ends_when_the_sender_is_dropped() {
        let (tx, rx) = broadcast::channel::<u32>(4);
        tx.send(1).unwrap();
        drop(tx);
        let mut seen = Vec::new();
        relay(rx, |item| seen.push(item)).await;
        assert_eq!(seen, vec![Relayed::Event(1)]);
    }

    #[test]
    fn payload_shapes_match_the_frontend_contract() {
        assert_eq!(
            serde_json::to_value(Resync { skipped: 7 }).unwrap(),
            serde_json::json!({ "skipped": 7 })
        );
        assert_eq!(
            serde_json::to_value(WindowPayload {
                label: "quick-popup"
            })
            .unwrap(),
            serde_json::json!({ "label": "quick-popup" })
        );
    }
}
