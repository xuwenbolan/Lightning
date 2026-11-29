//! Paths on their way to the Quick Send window.
//!
//! Explorer's "Send with Lightning" starts one process per selected file, and the first of them
//! may be the one that starts Lightning. Paths therefore arrive one at a time, possibly before
//! the Quick Send webview has loaded and can hear an event. They wait here until the webview
//! collects them with `take_quick_send_paths`; the event is only the signal to do so. Files
//! dropped onto the Dock icon on macOS (`RunEvent::Opened`) take the same way.
//!
//! There is no cap and no debounce: with Explorer's "Player" model a selection of hundreds of
//! items is hundreds of launches, each adding its path to whatever is waiting.

use crate::{commands::DesktopState, events, window};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Default)]
pub struct Inbox {
    waiting: Mutex<Vec<String>>,
    /// Files were handed over by the system while the core was still starting (macOS).
    opened_while_starting: AtomicBool,
}

impl Inbox {
    /// Queue `paths`, skipping ones already waiting, and return the whole queue.
    pub fn push(&self, paths: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut waiting = self.waiting.lock().unwrap();
        for path in paths {
            if !waiting.contains(&path) {
                waiting.push(path);
            }
        }
        waiting.clone()
    }

    /// Hand the queue to the webview.
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.waiting.lock().unwrap())
    }

    /// Forget an abandoned batch (the window was closed without collecting it).
    pub fn clear(&self) {
        self.waiting.lock().unwrap().clear();
    }

    /// The launch that is starting the app was a drop onto the Dock icon: it opens Quick Send
    /// instead of the main window.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn opened_while_starting(&self) {
        self.opened_while_starting.store(true, Ordering::Relaxed);
    }

    pub fn was_opened_while_starting(&self) -> bool {
        self.opened_while_starting.load(Ordering::Relaxed)
    }

    fn snapshot(&self) -> Vec<String> {
        self.waiting.lock().unwrap().clone()
    }
}

/// Paths arrived from a launch: queue them, bring Quick Send up and tell it to collect.
pub fn deliver(app: &AppHandle, paths: Vec<String>) {
    app.state::<DesktopState>().quick_send.push(paths);
    window::show(app, window::QUICK_SEND);
    notify(app);
}

/// Tell the Quick Send webview that paths are waiting. The payload is the queue as it stands;
/// a webview that is not listening yet collects it with `take_quick_send_paths` when it loads.
pub fn notify(app: &AppHandle) {
    let waiting = app.state::<DesktopState>().quick_send.snapshot();
    let _ = app.emit(events::QUICK_SEND_PATHS, waiting);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multi_selection_accumulates_one_launch_at_a_time() {
        let inbox = Inbox::default();
        assert_eq!(inbox.push(["/a/one.txt".to_string()]), ["/a/one.txt"]);
        assert_eq!(
            inbox.push(["/a/two.txt".to_string()]),
            ["/a/one.txt", "/a/two.txt"]
        );
        // The same file again (double invocation) is not listed twice.
        assert_eq!(
            inbox.push(["/a/one.txt".to_string(), "/a/three.txt".to_string()]),
            ["/a/one.txt", "/a/two.txt", "/a/three.txt"]
        );
    }

    #[test]
    fn hundreds_of_launches_in_a_row_all_arrive() {
        // Explorer's "Player" model: one launch per item, however many are selected.
        let inbox = Inbox::default();
        let paths: Vec<String> = (0..500).map(|i| format!("C:\\pics\\{i}.jpg")).collect();
        for path in &paths {
            inbox.push([path.clone()]);
        }
        assert_eq!(inbox.take(), paths);
    }

    #[test]
    fn taking_empties_the_queue() {
        let inbox = Inbox::default();
        inbox.push(["/a/one.txt".to_string(), "/a/two.txt".to_string()]);
        assert_eq!(inbox.take(), ["/a/one.txt", "/a/two.txt"]);
        assert!(inbox.take().is_empty());
        // A later batch starts from scratch.
        assert_eq!(inbox.push(["/b/next.txt".to_string()]), ["/b/next.txt"]);
    }

    #[test]
    fn clearing_drops_an_abandoned_batch() {
        let inbox = Inbox::default();
        inbox.push(["/a/one.txt".to_string()]);
        inbox.clear();
        assert!(inbox.take().is_empty());
    }
}
