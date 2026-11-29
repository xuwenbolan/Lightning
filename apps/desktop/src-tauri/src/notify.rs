//! Native notifications for files that arrived.
//!
//! Lightning lives in the tray, and files pushed by a paired desktop or uploaded from a phone
//! land without any window being open; this is the only sign the user gets. Completions that
//! come close together (a phone uploading twenty photos) are announced once, and clicking the
//! notification opens the Activity page.

use crate::{commands::DesktopState, events, i18n, window};
use lightning_core::AppEvent;
use lightning_proto::{TransferDirection, TransferState};
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicI32, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
use tracing::warn;
use uuid::Uuid;

/// A batch is announced once nothing more has arrived for this long...
const QUIET: Duration = Duration::from_millis(1500);
/// ...but never later than this after its first item, so a steady stream is not silent.
const MAX_WAIT: Duration = Duration::from_secs(6);
/// How many shown notifications are remembered for their click.
const REMEMBERED: usize = 16;

/// The id the notification plugin reports on a click on the notification body.
const TAP: &str = "tap";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Arrival {
    id: Uuid,
    name: String,
}

/// Arrivals waiting to be announced together. No clock or timer of its own: the caller says
/// what time it is, which is what makes the grouping testable.
#[derive(Debug, Default)]
struct Batch {
    items: Vec<Arrival>,
    first_at: Option<Instant>,
    last_at: Option<Instant>,
}

impl Batch {
    /// Add an arrival; `true` when it opened a new batch (a timer has to be started for it).
    fn push(&mut self, arrival: Arrival, now: Instant) -> bool {
        // A transfer reports its completion once; be safe against a repeat.
        if self.items.iter().any(|item| item.id == arrival.id) {
            return false;
        }
        let opened = self.items.is_empty();
        if opened {
            self.first_at = Some(now);
        }
        self.last_at = Some(now);
        self.items.push(arrival);
        opened
    }

    /// When the batch should be announced, if there is one.
    fn due_at(&self) -> Option<Instant> {
        let (first, last) = (self.first_at?, self.last_at?);
        Some((last + QUIET).min(first + MAX_WAIT))
    }

    fn take(&mut self) -> Vec<Arrival> {
        self.first_at = None;
        self.last_at = None;
        std::mem::take(&mut self.items)
    }
}

/// Payload of `lightning://navigate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Navigate {
    /// The window that should navigate; every window hears the event.
    pub label: &'static str,
    /// A `NavKey` of the frontend.
    pub page: &'static str,
    pub transfer_ids: Vec<Uuid>,
}

#[derive(Default)]
pub struct Receipts {
    batch: Mutex<Batch>,
    /// Notification id to the transfers it announced, for the click.
    shown: Mutex<VecDeque<(i32, Vec<Uuid>)>>,
    next_id: AtomicI32,
}

impl Receipts {
    /// Report clicks on our notifications. Must run before the first one is shown: the plugin
    /// only tracks notifications that were shown while a handler existed.
    pub fn listen_for_clicks(app: &AppHandle) {
        let handle = app.clone();
        let registered = app.notification().on_action(move |performed| {
            if performed.action_id() != TAP {
                return;
            }
            let state = handle.state::<DesktopState>();
            let transfer_ids = performed
                .notification()
                .and_then(|notification| state.receipts.announced_by(notification.id()))
                .unwrap_or_default();
            open_activity(&handle, transfer_ids);
        });
        if let Err(err) = registered {
            warn!(%err, "clicks on notifications will not be reported");
        }
    }

    /// Keep up with a core event: a completed inbound transfer joins the current batch.
    pub fn observe(&self, app: &AppHandle, event: &AppEvent) {
        let AppEvent::TransferProgress(transfer) = event else {
            return;
        };
        if transfer.direction != TransferDirection::Receive
            || transfer.state != TransferState::Completed
        {
            return;
        }
        let arrival = Arrival {
            id: transfer.task_id,
            name: transfer.name.clone(),
        };
        if self.batch.lock().unwrap().push(arrival, Instant::now()) {
            announce_when_due(app.clone());
        }
    }

    fn announced_by(&self, notification_id: i32) -> Option<Vec<Uuid>> {
        self.shown
            .lock()
            .unwrap()
            .iter()
            .find(|(id, _)| *id == notification_id)
            .map(|(_, transfers)| transfers.clone())
    }

    #[cfg(target_os = "macos")]
    fn has_announced(&self) -> bool {
        !self.shown.lock().unwrap().is_empty()
    }

    fn remember(&self, transfers: Vec<Uuid>) -> i32 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut shown = self.shown.lock().unwrap();
        shown.push_back((id, transfers));
        while shown.len() > REMEMBERED {
            shown.pop_front();
        }
        id
    }
}

/// Wait until the open batch is due, then announce it. The due time moves while more arrive,
/// so it is read again after every sleep.
fn announce_when_due(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state::<DesktopState>();
            let due_at = state.receipts.batch.lock().unwrap().due_at();
            let Some(due_at) = due_at else {
                return;
            };
            let now = Instant::now();
            if now < due_at {
                tokio::time::sleep(due_at - now).await;
                continue;
            }
            let arrivals = state.receipts.batch.lock().unwrap().take();
            // Asking the windows and the notification centre are blocking round trips.
            let app = app.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || announce(&app, arrivals)).await;
            return;
        }
    });
}

fn announce(app: &AppHandle, arrivals: Vec<Arrival>) {
    let state = app.state::<DesktopState>();
    if arrivals.is_empty() || !state.prefs.get().notifications.transfer_received {
        return;
    }
    // The user is looking at the app: the row appearing in it is the notice.
    if main_window_has_focus(app) {
        return;
    }
    let locale = state
        .service_if_ready()
        .map(|service| service.config().locale)
        .unwrap_or_else(|| "auto".into());
    let names: Vec<&str> = arrivals.iter().map(|item| item.name.as_str()).collect();
    let text = i18n::received_notification(i18n::Lang::resolve(&locale), &names);
    #[cfg(target_os = "macos")]
    if state.receipts.has_announced() {
        withdraw_delivered(app);
    }
    let id = state
        .receipts
        .remember(arrivals.iter().map(|item| item.id).collect());
    let shown = app
        .notification()
        .builder()
        .id(id)
        .title(text.title)
        .body(text.body)
        .show();
    if let Err(err) = shown {
        warn!(%err, "could not show the notification");
    }
}

/// Take the earlier announcements out of Notification Center, so that only the latest stays.
///
/// macOS keeps a notification there until the user clears it, and for every one of them the
/// notification plugin keeps a thread parked and a half-second poll running to learn about a
/// click. Left alone, a week of received files would be dozens of each.
#[cfg(target_os = "macos")]
fn withdraw_delivered(app: &AppHandle) {
    use objc2::{
        msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject},
    };

    let (done, finished) = std::sync::mpsc::channel::<()>();
    let dispatched = app.run_on_main_thread(move || {
        // The notification centre the plugin posts through. Looked up by name and allowed to
        // be nil: it is for a process without a bundle (a development build).
        if let Some(class) = AnyClass::get(c"NSUserNotificationCenter") {
            // SAFETY: `defaultUserNotificationCenter` takes no arguments and returns an object
            // or nil; `removeAllDeliveredNotifications` takes none and returns nothing.
            unsafe {
                let center: Option<Retained<AnyObject>> =
                    msg_send![class, defaultUserNotificationCenter];
                if let Some(center) = center {
                    let () = msg_send![&*center, removeAllDeliveredNotifications];
                }
            }
        }
        let _ = done.send(());
    });
    if dispatched.is_ok() {
        // The new notification must not be delivered before this has run, or it would be
        // withdrawn with the old ones.
        let _ = finished.recv_timeout(Duration::from_secs(2));
    }
}

fn main_window_has_focus(app: &AppHandle) -> bool {
    app.get_webview_window(window::MAIN)
        .is_some_and(|win| win.is_visible().unwrap_or(false) && win.is_focused().unwrap_or(false))
}

/// A notification was clicked: bring the main window up on the Activity page.
fn open_activity(app: &AppHandle, transfer_ids: Vec<Uuid>) {
    window::show(app, window::MAIN);
    let _ = app.emit_to(
        window::MAIN,
        events::NAVIGATE,
        Navigate {
            label: window::MAIN,
            page: "activity",
            transfer_ids,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrival(name: &str) -> Arrival {
        Arrival {
            id: Uuid::new_v4(),
            name: name.into(),
        }
    }

    #[test]
    fn a_single_file_is_announced_after_a_short_quiet_time() {
        let start = Instant::now();
        let mut batch = Batch::default();
        assert_eq!(batch.due_at(), None);
        assert!(batch.push(arrival("a.jpg"), start));
        assert_eq!(batch.due_at(), Some(start + QUIET));
    }

    #[test]
    fn a_burst_becomes_one_announcement() {
        let start = Instant::now();
        let mut batch = Batch::default();
        assert!(batch.push(arrival("1.jpg"), start));
        // Twenty photos, half a second apart: each one moves the announcement back...
        let mut now = start;
        for n in 2..=8 {
            now += Duration::from_millis(500);
            assert!(!batch.push(arrival(&format!("{n}.jpg")), now));
            assert!(batch.due_at().unwrap() > now);
        }
        assert_eq!(batch.due_at(), Some(now + QUIET));
        let announced = batch.take();
        assert_eq!(announced.len(), 8);
        assert_eq!(announced[0].name, "1.jpg");
        // ...and the batch after it starts from scratch.
        assert_eq!(batch.due_at(), None);
        assert!(batch.push(arrival("later.jpg"), now + Duration::from_secs(60)));
    }

    #[test]
    fn a_steady_stream_is_still_announced_in_time() {
        let start = Instant::now();
        let mut batch = Batch::default();
        batch.push(arrival("0"), start);
        let mut now = start;
        while now < start + MAX_WAIT * 2 {
            now += QUIET / 2;
            batch.push(arrival("next"), now);
        }
        // Never pushed back beyond the cap, however long the stream goes on.
        assert_eq!(batch.due_at(), Some(start + MAX_WAIT));
    }

    #[test]
    fn a_repeated_completion_is_counted_once() {
        let start = Instant::now();
        let mut batch = Batch::default();
        let item = arrival("a.jpg");
        assert!(batch.push(item.clone(), start));
        assert!(!batch.push(item, start + Duration::from_millis(100)));
        assert_eq!(batch.take().len(), 1);
    }

    #[test]
    fn a_click_finds_the_transfers_of_its_notification() {
        let receipts = Receipts::default();
        let first = vec![Uuid::new_v4()];
        let second = vec![Uuid::new_v4(), Uuid::new_v4()];
        let first_id = receipts.remember(first.clone());
        let second_id = receipts.remember(second.clone());
        assert_ne!(first_id, second_id);
        assert_eq!(receipts.announced_by(first_id), Some(first));
        assert_eq!(receipts.announced_by(second_id), Some(second));

        // Only the most recent ones are kept.
        for _ in 0..REMEMBERED {
            receipts.remember(vec![]);
        }
        assert_eq!(receipts.announced_by(first_id), None);
    }

    #[test]
    fn the_navigate_payload_matches_the_frontend_contract() {
        let id = Uuid::new_v4();
        assert_eq!(
            serde_json::to_value(Navigate {
                label: window::MAIN,
                page: "activity",
                transfer_ids: vec![id],
            })
            .unwrap(),
            serde_json::json!({
                "label": "main",
                "page": "activity",
                "transfer_ids": [id.to_string()],
            })
        );
    }
}
