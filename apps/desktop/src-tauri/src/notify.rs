//! Native notifications for files that arrived, for requests waiting for an answer and for
//! sends that did not get through, plus the pending-request marks on the tray icon and the
//! Dock (taskbar).
//!
//! Lightning lives in the tray, and files pushed by a paired desktop or uploaded from a phone
//! land without any window being open; this is the only sign the user gets. Completions that
//! come close together (a phone uploading twenty photos) are announced once, and clicking the
//! notification opens the Activity page. A request is announced only while the main window is
//! not in front (there, the request bar is the notice); clicking it brings the window up with
//! that request in the bar. Nothing is accepted from a notification: who is asking (and
//! whether they are one of the user's People) must be seen first.

use crate::{commands::DesktopState, events, i18n, tray, window};
use chrono::{DateTime, Utc};
use lightning_core::{AppEvent, LightningService};
use lightning_proto::{
    IncomingOffer, IncomingState, OutgoingOffer, OutgoingState, TransferDirection, TransferState,
};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicI32, AtomicUsize, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
use tracing::warn;
use uuid::Uuid;

/// A batch of received files is announced once nothing more has arrived for this long...
const QUIET: Duration = Duration::from_millis(1500);
/// ...but never later than this after its first item, so a steady stream is not silent.
const MAX_WAIT: Duration = Duration::from_secs(6);
/// Requests that arrive within this of each other are one notification ("3 requests are
/// waiting"); a single one waits no longer than `REQUEST_QUIET`.
const REQUEST_QUIET: Duration = Duration::from_millis(800);
const REQUEST_MAX_WAIT: Duration = Duration::from_secs(3);
/// How many shown notifications are remembered for their click.
const REMEMBERED: usize = 16;

/// The id the notification plugin reports on a click on the notification body.
const TAP: &str = "tap";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Arrival {
    name: String,
    /// The device or person it came from, as this device knows them.
    from: Option<String>,
}

/// Items waiting to be announced together. No clock or timer of its own: the caller says
/// what time it is, which is what makes the grouping testable.
#[derive(Debug)]
struct Batch<T> {
    items: Vec<(Uuid, T)>,
    first_at: Option<Instant>,
    last_at: Option<Instant>,
}

impl<T> Default for Batch<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            first_at: None,
            last_at: None,
        }
    }
}

impl<T> Batch<T> {
    /// Add an item; `true` when it opened a new batch (a timer has to be started for it).
    fn push(&mut self, id: Uuid, item: T, now: Instant) -> bool {
        // A transfer reports its completion once, a request arrives once; be safe anyway.
        if self.items.iter().any(|(known, _)| *known == id) {
            return false;
        }
        let opened = self.items.is_empty();
        if opened {
            self.first_at = Some(now);
        }
        self.last_at = Some(now);
        self.items.push((id, item));
        opened
    }

    /// When the batch should be announced, if there is one.
    fn due_at(&self, quiet: Duration, max_wait: Duration) -> Option<Instant> {
        let (first, last) = (self.first_at?, self.last_at?);
        Some((last + quiet).min(first + max_wait))
    }

    fn take(&mut self) -> Vec<(Uuid, T)> {
        self.first_at = None;
        self.last_at = None;
        std::mem::take(&mut self.items)
    }
}

/// What the offers lists changed that the shell reacts to.
#[derive(Debug, Default, PartialEq, Eq)]
struct OfferNews {
    /// Requests that are new and wait for the user.
    new_requests: Vec<IncomingOffer>,
    /// Sends that just ended without being delivered (refused, expired).
    undelivered: Vec<OutgoingOffer>,
    /// Pending requests now, when that number changed.
    pending: Option<usize>,
}

/// The offers as last seen, to tell what is new in the next `offers_updated`.
#[derive(Debug, Default)]
struct OfferWatch {
    seeded: bool,
    pending: HashSet<Uuid>,
    sends: HashMap<Uuid, OutgoingState>,
    /// Requests ever seen, so one that is ignored and comes back to pending is not news.
    seen_requests: HashSet<Uuid>,
}

/// A request that waits for the user: pending and not yet past its time. The frontend's
/// `pendingRequests` (state/requests-model.ts) counts the same way, so the tray, the Dock and
/// the sidebar badge agree.
fn waits_for_user(offer: &IncomingOffer, now: DateTime<Utc>) -> bool {
    offer.state == IncomingState::Pending && offer.expires_at > now
}

impl OfferWatch {
    /// The lists as they are now. The first call (startup) is the baseline: nothing in it is
    /// news except the number of pending requests.
    fn observe(
        &mut self,
        incoming: &[IncomingOffer],
        outgoing: &[OutgoingOffer],
        now: DateTime<Utc>,
    ) -> OfferNews {
        let seeded = std::mem::replace(&mut self.seeded, true);
        let pending: HashSet<Uuid> = incoming
            .iter()
            .filter(|offer| waits_for_user(offer, now))
            .map(|offer| offer.id)
            .collect();
        let mut news = OfferNews::default();
        if seeded {
            news.new_requests = incoming
                .iter()
                .filter(|offer| {
                    pending.contains(&offer.id) && !self.seen_requests.contains(&offer.id)
                })
                .cloned()
                .collect();
            news.undelivered = outgoing
                .iter()
                .filter(|offer| {
                    matches!(offer.state, OutgoingState::Refused | OutgoingState::Expired)
                        && self
                            .sends
                            .get(&offer.id)
                            .is_some_and(|before| *before != offer.state)
                })
                .cloned()
                .collect();
        }
        if !seeded || pending.len() != self.pending.len() {
            news.pending = Some(pending.len());
        }
        self.seen_requests
            .extend(incoming.iter().map(|offer| offer.id));
        self.pending = pending;
        self.sends = outgoing
            .iter()
            .map(|offer| (offer.id, offer.state))
            .collect();
        news
    }
}

/// Payload of `lightning://navigate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Navigate {
    /// The window that should navigate; every window hears the event.
    pub label: &'static str,
    /// A `NavKey` of the frontend; absent to stay on the page that is showing (requests show
    /// on every page).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<&'static str>,
    pub transfer_ids: Vec<Uuid>,
    /// The request to bring into the request bar and focus.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offer_id: Option<Uuid>,
}

/// What a shown notification was about, for its click.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Subject {
    /// Files received: the Activity page.
    Received(Vec<Uuid>),
    /// A request (or several, `None`: the newest).
    Request(Option<Uuid>),
    /// A send that did not get through: the sending strip on the Transfer page.
    Send,
}

#[derive(Default)]
pub struct Receipts {
    batch: Mutex<Batch<Arrival>>,
    requests: Mutex<Batch<IncomingOffer>>,
    offers: Mutex<OfferWatch>,
    /// Notification id to what it announced, for the click.
    shown: Mutex<VecDeque<(i32, Subject)>>,
    next_id: AtomicI32,
    /// The pending count last put on the tray and the Dock / taskbar, for a window that is
    /// shown later (Windows drops the overlay of a hidden window's taskbar button).
    pending_shown: AtomicUsize,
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
            let subject = performed
                .notification()
                .and_then(|notification| state.receipts.announced_by(notification.id()))
                .unwrap_or(Subject::Received(Vec::new()));
            open_for(&handle, subject);
        });
        if let Err(err) = registered {
            warn!(%err, "clicks on notifications will not be reported");
        }
    }

    /// The offers as they are at startup: the baseline for what is news later, and the
    /// pending count for the tray and the Dock.
    pub fn seed_offers(&self, app: &AppHandle, service: &LightningService) {
        self.reload_offers(app, service);
    }

    /// The offers read again after the event stream skipped some (`Resync`): the count on the
    /// tray and the Dock catches up, and whatever arrived meanwhile is news as usual.
    pub fn reload_offers(&self, app: &AppHandle, service: &LightningService) {
        let (Ok(incoming), Ok(outgoing)) = (
            service.list_incoming_offers(),
            service.list_outgoing_offers(),
        ) else {
            // The next `offers_updated` brings them.
            return;
        };
        self.offers_changed(app, &incoming, &outgoing);
    }

    /// Keep up with a core event: a completed inbound transfer joins the current batch, new
    /// requests theirs, and a send that did not get through is said at once.
    pub fn observe(&self, app: &AppHandle, event: &AppEvent) {
        match event {
            AppEvent::TransferProgress(transfer) => {
                if transfer.direction != TransferDirection::Receive
                    || transfer.state != TransferState::Completed
                {
                    return;
                }
                let arrival = Arrival {
                    name: transfer.name.clone(),
                    from: transfer.peer.as_ref().map(|peer| peer.name.clone()),
                };
                if self
                    .batch
                    .lock()
                    .unwrap()
                    .push(transfer.task_id, arrival, Instant::now())
                {
                    announce_received_when_due(app.clone());
                }
            }
            AppEvent::OffersUpdated { incoming, outgoing } => {
                self.offers_changed(app, incoming, outgoing);
            }
            _ => {}
        }
    }

    fn offers_changed(
        &self,
        app: &AppHandle,
        incoming: &[IncomingOffer],
        outgoing: &[OutgoingOffer],
    ) {
        let news = self
            .offers
            .lock()
            .unwrap()
            .observe(incoming, outgoing, Utc::now());
        if let Some(pending) = news.pending {
            self.pending_shown.store(pending, Ordering::Relaxed);
            show_pending(app, pending);
        }
        let mut opened = false;
        {
            let mut requests = self.requests.lock().unwrap();
            for offer in news.new_requests {
                opened |= requests.push(offer.id, offer, Instant::now());
            }
        }
        if opened {
            announce_requests_when_due(app.clone());
        }
        if !news.undelivered.is_empty() {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                for offer in news.undelivered {
                    announce_undelivered(&app, &offer);
                }
            });
        }
    }

    fn announced_by(&self, notification_id: i32) -> Option<Subject> {
        self.shown
            .lock()
            .unwrap()
            .iter()
            .find(|(id, _)| *id == notification_id)
            .map(|(_, subject)| subject.clone())
    }

    #[cfg(target_os = "macos")]
    fn has_announced(&self) -> bool {
        !self.shown.lock().unwrap().is_empty()
    }

    fn remember(&self, subject: Subject) -> i32 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut shown = self.shown.lock().unwrap();
        shown.push_back((id, subject));
        while shown.len() > REMEMBERED {
            shown.pop_front();
        }
        id
    }
}

/// Wait until the open batch of received files is due, then announce it. The due time moves
/// while more arrive, so it is read again after every sleep.
fn announce_received_when_due(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state::<DesktopState>();
            let due_at = state.receipts.batch.lock().unwrap().due_at(QUIET, MAX_WAIT);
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
            let _ = tauri::async_runtime::spawn_blocking(move || announce_received(&app, arrivals))
                .await;
            return;
        }
    });
}

/// The same for requests, on their shorter clock.
fn announce_requests_when_due(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state::<DesktopState>();
            let due_at = state
                .receipts
                .requests
                .lock()
                .unwrap()
                .due_at(REQUEST_QUIET, REQUEST_MAX_WAIT);
            let Some(due_at) = due_at else {
                return;
            };
            let now = Instant::now();
            if now < due_at {
                tokio::time::sleep(due_at - now).await;
                continue;
            }
            let offers = state.receipts.requests.lock().unwrap().take();
            let app = app.clone();
            let _ =
                tauri::async_runtime::spawn_blocking(move || announce_requests(&app, offers)).await;
            return;
        }
    });
}

fn lang(app: &AppHandle) -> i18n::Lang {
    let locale = app
        .state::<DesktopState>()
        .service_if_ready()
        .map(|service| service.config().locale)
        .unwrap_or_else(|| "auto".into());
    i18n::Lang::resolve(&locale)
}

fn announce_received(app: &AppHandle, arrivals: Vec<(Uuid, Arrival)>) {
    let state = app.state::<DesktopState>();
    if arrivals.is_empty() || !state.prefs.get().notifications.transfer_received {
        return;
    }
    // The user is looking at the app: the row appearing in it is the notice.
    if main_window_has_focus(app) {
        return;
    }
    let names: Vec<&str> = arrivals
        .iter()
        .map(|(_, item)| item.name.as_str())
        .collect();
    // "Received from Anna" when they all came from one known sender.
    let first_from = arrivals[0].1.from.as_deref();
    let from = first_from.filter(|from| {
        arrivals
            .iter()
            .all(|(_, item)| item.from.as_deref() == Some(*from))
    });
    let text = i18n::received_notification(lang(app), &names, from);
    show(
        app,
        text,
        Subject::Received(arrivals.iter().map(|(id, _)| *id).collect()),
    );
}

fn announce_requests(app: &AppHandle, offers: Vec<(Uuid, IncomingOffer)>) {
    // The request bar is in front of the user (and says it to a screen reader).
    if offers.is_empty() || main_window_has_focus(app) {
        return;
    }
    let lang = lang(app);
    let (text, subject) = match offers.as_slice() {
        [(id, offer)] => (
            i18n::request_notification(
                lang,
                &offer.shown_name,
                summary_of(&offer.summary.name, &offer.summary),
                offer.summary.total_bytes,
                offer.not_in_people,
            ),
            Subject::Request(Some(*id)),
        ),
        _ => (
            i18n::requests_waiting_notification(lang, offers.len()),
            Subject::Request(None),
        ),
    };
    show(app, text, subject);
}

fn summary_of<'a>(name: &'a str, summary: &lightning_proto::OfferSummary) -> i18n::Summary<'a> {
    i18n::Summary {
        name,
        file_count: summary.file_count,
        is_dir: summary.is_dir,
        listed: summary.top_names.len(),
    }
}

fn announce_undelivered(app: &AppHandle, offer: &OutgoingOffer) {
    // The sending strip on the Transfer page says it; delivered sends are never announced.
    if main_window_has_focus(app) {
        return;
    }
    let lang = lang(app);
    let text = match offer.state {
        OutgoingState::Refused => i18n::refused_notification(lang, &offer.peer_name),
        OutgoingState::Expired => {
            // The share's name is the one item's, or the core's "N items" for several.
            let several = offer
                .name
                .strip_suffix(" items")
                .and_then(|count| count.parse::<u32>().ok());
            let summary = match several {
                Some(count) => i18n::Summary {
                    name: "",
                    file_count: count,
                    is_dir: false,
                    listed: 0,
                },
                None => i18n::Summary {
                    name: &offer.name,
                    file_count: 1,
                    is_dir: false,
                    listed: 1,
                },
            };
            i18n::expired_notification(lang, &offer.peer_name, summary)
        }
        _ => return,
    };
    show(app, text, Subject::Send);
}

fn show(app: &AppHandle, text: i18n::NotificationText, subject: Subject) {
    let state = app.state::<DesktopState>();
    #[cfg(target_os = "macos")]
    if state.receipts.has_announced() {
        withdraw_delivered(app);
    }
    let id = state.receipts.remember(subject);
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

/// The number of pending requests on the tray icon (a dot, the tooltip, the first menu item)
/// and on the Dock icon (macOS) or the taskbar button (Windows).
fn show_pending(app: &AppHandle, pending: usize) {
    tray::show_pending(app, pending);
    let Some(main) = app.get_webview_window(window::MAIN) else {
        return;
    };
    #[cfg(target_os = "macos")]
    {
        let label = (pending > 0).then(|| pending.to_string());
        if let Err(err) = main.set_badge_label(label) {
            warn!(%err, "could not set the Dock badge");
        }
    }
    #[cfg(target_os = "windows")]
    {
        let overlay = (pending > 0).then(tray::pending_overlay);
        if let Err(err) = main.set_overlay_icon(overlay) {
            warn!(%err, "could not set the taskbar overlay");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = main;
}

/// The main window was shown: Windows keeps no overlay on the taskbar button of a hidden
/// window, so the pending mark set meanwhile is put on again.
#[cfg(target_os = "windows")]
pub fn reapply_overlay(app: &AppHandle, main: &tauri::WebviewWindow) {
    let pending = app
        .state::<DesktopState>()
        .receipts
        .pending_shown
        .load(Ordering::Relaxed);
    let overlay = (pending > 0).then(tray::pending_overlay);
    if let Err(err) = main.set_overlay_icon(overlay) {
        warn!(%err, "could not set the taskbar overlay");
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

/// A notification was clicked: bring the main window up where it is about.
fn open_for(app: &AppHandle, subject: Subject) {
    let navigate = match subject {
        Subject::Received(transfer_ids) => Navigate {
            label: window::MAIN,
            page: Some("activity"),
            transfer_ids,
            offer_id: None,
        },
        Subject::Request(offer_id) => request_navigate(offer_id),
        Subject::Send => Navigate {
            label: window::MAIN,
            page: Some("send"),
            transfer_ids: Vec::new(),
            offer_id: None,
        },
    };
    window::show(app, window::MAIN);
    let _ = app.emit_to(window::MAIN, events::NAVIGATE, navigate);
}

/// Show the main window with a request focused in its bar (`None`: the newest), whichever page
/// it is on. For the tray's "Requests…" and a quick window's "Show".
pub fn open_request(app: &AppHandle, offer_id: Option<Uuid>) {
    open_for(app, Subject::Request(offer_id));
}

fn request_navigate(offer_id: Option<Uuid>) -> Navigate {
    Navigate {
        label: window::MAIN,
        page: None,
        transfer_ids: Vec::new(),
        offer_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as Span, Utc};
    use lightning_proto::{OfferSummary, PairKind};

    fn arrival(name: &str) -> (Uuid, Arrival) {
        (
            Uuid::new_v4(),
            Arrival {
                name: name.into(),
                from: None,
            },
        )
    }

    fn push(batch: &mut Batch<Arrival>, (id, item): (Uuid, Arrival), now: Instant) -> bool {
        batch.push(id, item, now)
    }

    #[test]
    fn a_single_file_is_announced_after_a_short_quiet_time() {
        let start = Instant::now();
        let mut batch = Batch::default();
        assert_eq!(batch.due_at(QUIET, MAX_WAIT), None);
        assert!(push(&mut batch, arrival("a.jpg"), start));
        assert_eq!(batch.due_at(QUIET, MAX_WAIT), Some(start + QUIET));
    }

    #[test]
    fn a_burst_becomes_one_announcement() {
        let start = Instant::now();
        let mut batch = Batch::default();
        assert!(push(&mut batch, arrival("1.jpg"), start));
        // Twenty photos, half a second apart: each one moves the announcement back...
        let mut now = start;
        for n in 2..=8 {
            now += Duration::from_millis(500);
            assert!(!push(&mut batch, arrival(&format!("{n}.jpg")), now));
            assert!(batch.due_at(QUIET, MAX_WAIT).unwrap() > now);
        }
        assert_eq!(batch.due_at(QUIET, MAX_WAIT), Some(now + QUIET));
        let announced = batch.take();
        assert_eq!(announced.len(), 8);
        assert_eq!(announced[0].1.name, "1.jpg");
        // ...and the batch after it starts from scratch.
        assert_eq!(batch.due_at(QUIET, MAX_WAIT), None);
        assert!(push(
            &mut batch,
            arrival("later.jpg"),
            now + Duration::from_secs(60)
        ));
    }

    #[test]
    fn a_steady_stream_is_still_announced_in_time() {
        let start = Instant::now();
        let mut batch = Batch::default();
        push(&mut batch, arrival("0"), start);
        let mut now = start;
        while now < start + MAX_WAIT * 2 {
            now += QUIET / 2;
            push(&mut batch, arrival("next"), now);
        }
        // Never pushed back beyond the cap, however long the stream goes on.
        assert_eq!(batch.due_at(QUIET, MAX_WAIT), Some(start + MAX_WAIT));
    }

    #[test]
    fn a_repeated_completion_is_counted_once() {
        let start = Instant::now();
        let mut batch = Batch::default();
        let item = arrival("a.jpg");
        assert!(push(&mut batch, item.clone(), start));
        assert!(!push(&mut batch, item, start + Duration::from_millis(100)));
        assert_eq!(batch.take().len(), 1);
    }

    #[test]
    fn requests_close_together_are_one_notification_within_three_seconds() {
        let start = Instant::now();
        let mut batch: Batch<()> = Batch::default();
        assert!(batch.push(Uuid::new_v4(), (), start));
        assert_eq!(
            batch.due_at(REQUEST_QUIET, REQUEST_MAX_WAIT),
            Some(start + REQUEST_QUIET)
        );
        let mut now = start;
        for _ in 0..10 {
            now += Duration::from_millis(500);
            batch.push(Uuid::new_v4(), (), now);
        }
        assert_eq!(
            batch.due_at(REQUEST_QUIET, REQUEST_MAX_WAIT),
            Some(start + REQUEST_MAX_WAIT)
        );
    }

    #[test]
    fn a_click_finds_what_its_notification_was_about() {
        let receipts = Receipts::default();
        let first = Subject::Received(vec![Uuid::new_v4()]);
        let second = Subject::Request(Some(Uuid::new_v4()));
        let first_id = receipts.remember(first.clone());
        let second_id = receipts.remember(second.clone());
        assert_ne!(first_id, second_id);
        assert_eq!(receipts.announced_by(first_id), Some(first));
        assert_eq!(receipts.announced_by(second_id), Some(second));

        // Only the most recent ones are kept.
        for _ in 0..REMEMBERED {
            receipts.remember(Subject::Send);
        }
        assert_eq!(receipts.announced_by(first_id), None);
    }

    fn request(state: IncomingState) -> IncomingOffer {
        let now = Utc::now();
        IncomingOffer {
            id: Uuid::new_v4(),
            remote_offer_id: None,
            node_id: "n".into(),
            peer_kind: PairKind::Person,
            peer_id: Uuid::new_v4(),
            shown_name: "Anna".into(),
            not_in_people: false,
            name_conflict: false,
            share_id: Uuid::new_v4(),
            ticket_uri: "lightning://x".into(),
            summary: OfferSummary::default(),
            auto_accepted: false,
            state,
            ignored_at: None,
            error_code: None,
            local_path: None,
            created_at: now,
            updated_at: now,
            expires_at: now + Span::hours(24),
        }
    }

    fn send(state: OutgoingState) -> OutgoingOffer {
        let now = Utc::now();
        OutgoingOffer {
            id: Uuid::new_v4(),
            share_id: Uuid::new_v4(),
            peer_kind: PairKind::Person,
            peer_id: Uuid::new_v4(),
            node_id: "n".into(),
            peer_name: "Anna".into(),
            name: "a.pdf".into(),
            total_bytes: 1,
            file_count: 1,
            local_path: None,
            state,
            attempts: 0,
            next_attempt_at: None,
            error_code: None,
            created_at: now,
            updated_at: now,
            expires_at: now + Span::hours(24),
        }
    }

    #[test]
    fn what_was_there_at_startup_is_not_news() {
        let mut watch = OfferWatch::default();
        let old = request(IncomingState::Pending);
        let refused = send(OutgoingState::Refused);
        let news = watch.observe(
            std::slice::from_ref(&old),
            std::slice::from_ref(&refused),
            Utc::now(),
        );
        assert!(news.new_requests.is_empty() && news.undelivered.is_empty());
        assert_eq!(news.pending, Some(1));

        // A new request is; the same lists again are not.
        let new = request(IncomingState::Pending);
        let news = watch.observe(
            &[new.clone(), old.clone()],
            std::slice::from_ref(&refused),
            Utc::now(),
        );
        assert_eq!(news.new_requests, vec![new.clone()]);
        assert_eq!(news.pending, Some(2));
        let news = watch.observe(
            &[new.clone(), old.clone()],
            std::slice::from_ref(&refused),
            Utc::now(),
        );
        assert_eq!(news, OfferNews::default());

        // Ignored and accepted again later: not a second notification.
        let mut ignored = new.clone();
        ignored.state = IncomingState::Ignored;
        assert_eq!(
            watch
                .observe(&[ignored, old.clone()], &[], Utc::now())
                .pending,
            Some(1)
        );
        assert!(watch
            .observe(&[new, old], &[], Utc::now())
            .new_requests
            .is_empty());
    }

    #[test]
    fn a_request_past_its_time_is_not_counted_or_announced() {
        let mut watch = OfferWatch::default();
        let now = Utc::now();
        let waiting = request(IncomingState::Pending);
        let mut stale = request(IncomingState::Pending);
        stale.expires_at = now - Span::minutes(1);
        // The core has not marked it expired yet; the count already leaves it out.
        let news = watch.observe(&[waiting.clone(), stale.clone()], &[], now);
        assert_eq!(news.pending, Some(1));

        let mut late = request(IncomingState::Pending);
        late.expires_at = now - Span::seconds(1);
        let news = watch.observe(&[waiting.clone(), stale, late], &[], now);
        assert!(news.new_requests.is_empty());
        assert_eq!(news.pending, None);

        // The waiting one runs out while nothing else changes: the count drops on the next look.
        let news = watch.observe(&[waiting], &[], now + Span::hours(25));
        assert_eq!(news.pending, Some(0));
    }

    #[test]
    fn a_send_that_turns_refused_or_expired_is_news_once() {
        let mut watch = OfferWatch::default();
        let waiting = send(OutgoingState::Waiting);
        watch.observe(&[], std::slice::from_ref(&waiting), Utc::now());
        let mut refused = waiting.clone();
        refused.state = OutgoingState::Refused;
        let news = watch.observe(&[], std::slice::from_ref(&refused), Utc::now());
        assert_eq!(news.undelivered, vec![refused.clone()]);
        assert!(watch
            .observe(&[], &[refused], Utc::now())
            .undelivered
            .is_empty());

        let mut delivered = send(OutgoingState::Queued);
        watch.observe(&[], std::slice::from_ref(&delivered), Utc::now());
        delivered.state = OutgoingState::Delivered;
        // Success is quiet.
        assert!(watch
            .observe(&[], &[delivered], Utc::now())
            .undelivered
            .is_empty());
    }

    #[test]
    fn the_navigate_payload_matches_the_frontend_contract() {
        let id = Uuid::new_v4();
        assert_eq!(
            serde_json::to_value(Navigate {
                label: window::MAIN,
                page: Some("activity"),
                transfer_ids: vec![id],
                offer_id: None,
            })
            .unwrap(),
            serde_json::json!({
                "label": "main",
                "page": "activity",
                "transfer_ids": [id.to_string()],
            })
        );
        // A request stays on the page that shows and names itself.
        assert_eq!(
            serde_json::to_value(request_navigate(Some(id))).unwrap(),
            serde_json::json!({ "label": "main", "transfer_ids": [], "offer_id": id.to_string() })
        );
    }
}
