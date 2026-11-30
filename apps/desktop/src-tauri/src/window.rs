//! Creating, showing, hiding and placing the three windows.
//!
//! All of them live for the whole session: closing one only hides it, so the tray, the global
//! shortcuts, the Dock and Explorer's "Send with Lightning" can always bring it back. Every
//! way of showing or hiding a window goes through [`show`] / [`hide`], which is where the
//! frontend is told about it.

use crate::{
    commands::DesktopState,
    events::{self, WindowPayload},
};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{
    AppHandle, Emitter, LogicalPosition, Manager, Monitor, PhysicalPosition, Url, WebviewWindow,
    WebviewWindowBuilder, Window, WindowEvent,
};
use tracing::warn;

pub const MAIN: &str = "main";
/// Menu-bar / tray popup with the clipboard history.
pub const QUICK_POPUP: &str = "quick-popup";
pub const QUICK_SEND: &str = "quick-send";
pub const LABELS: [&str; 3] = [MAIN, QUICK_POPUP, QUICK_SEND];

/// Create the configured windows, all of them hidden.
///
/// Tauri would create them itself before the setup hook, but a failure there (no usable
/// WebView2 runtime, for instance) is a panic nobody sees. They are marked `"create": false`
/// in tauri.conf.json so that it happens here instead, where the error can be reported.
pub fn create_all(app: &AppHandle) -> tauri::Result<()> {
    for label in LABELS {
        build_from_config(app, label)?;
    }
    Ok(())
}

/// Show `label` and give it the keyboard focus.
pub fn show(app: &AppHandle, label: &'static str) {
    with_window(app, label, |app, win| present(app, &win));
}

/// Startup has reached the point where windows may be shown: from now on they are shown at
/// once, and everything asked for earlier is shown now.
pub fn start_showing(app: &AppHandle) {
    for request in app.state::<DesktopState>().early_shows.release() {
        request(app);
    }
}

/// Show `label` unless it is already on screen. Used when startup finishes, where taking the
/// focus a second time would pull the user back from whatever they switched to meanwhile.
pub fn reveal(app: &AppHandle, label: &'static str) {
    let visible = app
        .get_webview_window(label)
        .is_some_and(|win| win.is_visible().unwrap_or(false));
    if !visible {
        show(app, label);
    }
}

/// Dock icon clicked (or the app launched again) on macOS: AppKit does not bring a window
/// back that was ordered out. Decided on the main window alone, because an open quick window
/// must not make the click a no-op.
#[cfg(target_os = "macos")]
pub fn reopen(app: &AppHandle) {
    let on_screen = app.get_webview_window(MAIN).is_some_and(|win| {
        win.is_visible().unwrap_or(false) && !win.is_minimized().unwrap_or(false)
    });
    if !on_screen {
        show(app, MAIN);
    }
}

/// Where the popup opens.
#[derive(Debug, Clone, Copy)]
pub enum PopupPlacement {
    /// Hanging off the tray icon, whose rectangle is given in device pixels.
    Tray(Area),
    /// Centred on the monitor under the mouse pointer (global shortcut).
    Pointer,
}

/// Global shortcut: open the popup, or dismiss it when it is already up.
pub fn toggle_popup(app: &AppHandle, placement: PopupPlacement) {
    match app.get_webview_window(QUICK_POPUP) {
        Some(win) if win.is_visible().unwrap_or(false) => hide(app, &win),
        _ => show_popup(app, placement),
    }
}

pub fn show_popup(app: &AppHandle, placement: PopupPlacement) {
    with_window(app, QUICK_POPUP, move |app, win| {
        place_popup(app, &win, placement);
        present(app, &win);
    });
}

/// Left mouse button on the tray icon.
pub fn on_tray_button(app: &AppHandle, pressed: bool, icon: Area) {
    let win = app.get_webview_window(QUICK_POPUP);
    let visible = win
        .as_ref()
        .is_some_and(|win| win.is_visible().unwrap_or(false));
    let state = app.state::<DesktopState>();
    let now = Instant::now();
    if pressed {
        state.popup.lock().unwrap().press(visible, now);
        return;
    }
    let open = state.popup.lock().unwrap().release(visible, now);
    match (open, win) {
        (true, _) => show_popup(app, PopupPlacement::Tray(icon)),
        (false, Some(win)) if visible => hide(app, &win),
        _ => {}
    }
}

/// Hide `win`, keeping the rest of the shell and the frontend in step.
pub fn hide(app: &AppHandle, win: &WebviewWindow) {
    let label = win.label();
    let _ = win.hide();
    let state = app.state::<DesktopState>();
    match label {
        QUICK_POPUP => state.popup.lock().unwrap().dismissed(Instant::now()),
        // A batch nobody collected was abandoned with the window.
        QUICK_SEND => state.quick_send.clear(),
        // The shortcut recorder lives in the main window; it cannot still be recording.
        MAIN => state.resume_shortcuts(app),
        _ => {}
    }
    // A quick window made Lightning the active app. With nothing else of ours on screen,
    // hiding the app hands the keyboard back to the app the user came from; otherwise the
    // paste after picking a clipboard entry would go nowhere.
    #[cfg(target_os = "macos")]
    if label != MAIN && !any_visible_except(app, label) {
        let _ = app.hide();
    }
    let _ = app.emit_to(label, events::WINDOW_HIDDEN, WindowPayload { label });
}

#[cfg(target_os = "macos")]
fn any_visible_except(app: &AppHandle, label: &str) -> bool {
    LABELS
        .iter()
        .filter(|other| **other != label)
        .filter_map(|other| app.get_webview_window(other))
        .any(|win| win.is_visible().unwrap_or(false))
}

/// `Builder::on_window_event` handler.
pub fn on_event(window: &Window, event: &WindowEvent) {
    let app = window.app_handle();
    let label = window.label();
    match event {
        // Destroying a window would leave the tray, the shortcuts and Explorer pointing at
        // nothing, and closing the main one must not stop background seeding.
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            if let Some(win) = app.get_webview_window(label) {
                hide(app, &win);
            }
        }
        // The popup behaves like a menu: it goes away when the user clicks elsewhere.
        WindowEvent::Focused(false) if label == QUICK_POPUP => {
            if let Some(win) = app.get_webview_window(label) {
                if win.is_visible().unwrap_or(false) {
                    hide(app, &win);
                }
            }
        }
        WindowEvent::Focused(false) if label == MAIN => {
            app.state::<DesktopState>().resume_shortcuts(app);
        }
        _ => {}
    }
}

fn present(app: &AppHandle, win: &WebviewWindow) {
    // The error dialog is up and the app is about to exit; a window could only show the
    // loading state forever.
    if app.state::<DesktopState>().startup_failed() {
        return;
    }
    // `hide` may have hidden the whole app; AppKit shows no window of a hidden app.
    #[cfg(target_os = "macos")]
    let _ = app.show();
    let _ = win.show();
    if win.is_minimized().unwrap_or(false) {
        let _ = win.unminimize();
    }
    let _ = win.set_focus();
    let label = win.label();
    #[cfg(target_os = "windows")]
    if label == MAIN {
        crate::notify::reapply_overlay(app, win);
    }
    let _ = app.emit_to(label, events::WINDOW_SHOWN, WindowPayload { label });
}

type ShowRequest = Box<dyn FnOnce(&AppHandle) + Send>;

/// Requests to show a window that arrived before windows may be shown.
///
/// A second launch (Explorer starts one process per selected file) can reach the first one
/// while its windows are still being created ([`create_all`]), which pumps messages; touching
/// or re-creating a window from inside that would race the creation. And until the core is
/// running the windows have neither their theme nor their material. So nothing is shown
/// before [`start_showing`].
pub struct EarlyShows(Mutex<Option<Vec<ShowRequest>>>);

impl Default for EarlyShows {
    fn default() -> Self {
        Self(Mutex::new(Some(Vec::new())))
    }
}

impl EarlyShows {
    /// Keep `request` for later while windows may not be shown yet; hands it back otherwise.
    fn defer<F: FnOnce(&AppHandle) + Send + 'static>(&self, request: F) -> Option<F> {
        match self.0.lock().unwrap().as_mut() {
            Some(waiting) => {
                waiting.push(Box::new(request));
                None
            }
            None => Some(request),
        }
    }

    fn release(&self) -> Vec<ShowRequest> {
        self.0.lock().unwrap().take().unwrap_or_default()
    }
}

/// Run `f` with the window, once windows may be shown.
fn with_window(
    app: &AppHandle,
    label: &'static str,
    f: impl FnOnce(&AppHandle, WebviewWindow) + Send + 'static,
) {
    let request = move |app: &AppHandle| with_existing_or_rebuilt(app, label, f);
    if let Some(request) = app.state::<DesktopState>().early_shows.defer(request) {
        request(app);
    }
}

/// Run `f` with the window, re-creating it from the app config if it no longer exists (a
/// window can still be destroyed behind our back, e.g. by a crashed webview process).
fn with_existing_or_rebuilt(
    app: &AppHandle,
    label: &'static str,
    f: impl FnOnce(&AppHandle, WebviewWindow) + Send + 'static,
) {
    if let Some(win) = app.get_webview_window(label) {
        f(app, win);
        return;
    }
    // Building a webview inside an event handler deadlocks on Windows, and every caller is one
    // (tray, shortcut, second launch), so build it on another thread.
    let app = app.clone();
    std::thread::spawn(move || match rebuild(&app, label) {
        Ok(win) => f(&app, win),
        Err(err) => warn!(%err, label, "could not re-create the window"),
    });
}

fn rebuild(app: &AppHandle, label: &str) -> tauri::Result<WebviewWindow> {
    let win = build_from_config(app, label)?;
    if let Some(appearance) = app.state::<DesktopState>().appearance() {
        crate::appearance::apply_to_window(app, &win, &appearance);
    }
    Ok(win)
}

fn build_from_config(app: &AppHandle, label: &str) -> tauri::Result<WebviewWindow> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == label)
        .ok_or(tauri::Error::WindowNotFound)?;
    // Only a development build loads its pages from the dev server.
    let dev_server = app
        .config()
        .build
        .dev_url
        .clone()
        .filter(|_| tauri::is_dev());
    WebviewWindowBuilder::from_config(app, config)?
        .on_navigation(move |url| {
            let allowed = is_app_page(url, dev_server.as_ref());
            if !allowed {
                warn!(%url, "blocked a navigation away from the app");
            }
            allowed
        })
        .build()
}

/// Whether `url` is one of the app's own pages. The windows never have a reason to show
/// anything else, and a page from elsewhere must not end up in a window that can call
/// commands.
fn is_app_page(url: &Url, dev_server: Option<&Url>) -> bool {
    match (url.scheme(), url.host_str()) {
        // How the bundled pages are addressed on macOS and Linux...
        ("tauri", Some("localhost")) => true,
        // ...and on Windows, where WebView2 serves custom schemes under an http(s) host.
        ("http" | "https", Some("tauri.localhost")) => true,
        // The empty document a webview starts from.
        ("about", _) => url.path() == "blank",
        _ => dev_server.is_some_and(|dev| url.origin() == dev.origin()),
    }
}

// ---------------------------------------------------------------------------------------------
// Popup placement
// ---------------------------------------------------------------------------------------------

/// macOS positions windows in points on one desktop shared by all displays, and reports
/// "physical" values as points multiplied by the scale factor of whichever display they were
/// measured on. Windows and Linux use one desktop in device pixels. Placement is computed in
/// the platform's uniform space.
const DESKTOP_IN_POINTS: bool = cfg!(target_os = "macos");

/// Distance between the tray icon and the popup, in logical pixels.
const ICON_GAP: f64 = 6.0;
/// Distance kept from the edges of the work area, in logical pixels.
const EDGE_MARGIN: f64 = 8.0;

/// A rectangle on the desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Area {
    pub fn from_tray_rect(rect: &tauri::Rect) -> Self {
        // The tray reports device pixels already; the scale factor is only consulted for a
        // logical rect, which it never sends.
        let position = rect.position.to_physical::<f64>(1.0);
        let size = rect.size.to_physical::<f64>(1.0);
        Self {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
        }
    }

    fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    fn scaled(&self, factor: f64) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
            width: self.width * factor,
            height: self.height * factor,
        }
    }
}

/// A monitor in desktop space.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Screen {
    bounds: Area,
    /// `bounds` minus menu bar / Dock / taskbar.
    work: Area,
    /// Device pixels per logical pixel on this monitor.
    scale: f64,
}

impl Screen {
    fn from_monitor(monitor: &Monitor, in_points: bool) -> Self {
        let scale = monitor.scale_factor();
        let to_desktop = if in_points { 1.0 / scale } else { 1.0 };
        let work = monitor.work_area();
        Self {
            bounds: Area {
                x: f64::from(monitor.position().x),
                y: f64::from(monitor.position().y),
                width: f64::from(monitor.size().width),
                height: f64::from(monitor.size().height),
            }
            .scaled(to_desktop),
            work: Area {
                x: f64::from(work.position.x),
                y: f64::from(work.position.y),
                width: f64::from(work.size.width),
                height: f64::from(work.size.height),
            }
            .scaled(to_desktop),
            scale,
        }
    }

    /// Desktop units per logical pixel on this monitor.
    fn unit(&self, in_points: bool) -> f64 {
        if in_points {
            1.0
        } else {
            self.scale
        }
    }
}

/// The tray icon rectangle in desktop space, and the monitor it is on.
///
/// In point space the rectangle arrives multiplied by the scale factor of the display the icon
/// is on, so it only makes sense once that display is known. With displays of different scale
/// factors several of them can map it inside their own bounds; the one under the pointer
/// (`hint`) is tried first, since the pointer is on the icon when it is clicked.
fn locate_icon(
    icon_px: Area,
    hint: Option<Screen>,
    screens: &[Screen],
    in_points: bool,
) -> Option<(Area, Screen)> {
    hint.iter().chain(screens).find_map(|screen| {
        let icon = if in_points {
            icon_px.scaled(1.0 / screen.scale)
        } else {
            icon_px
        };
        screen
            .bounds
            .contains(icon.center())
            .then_some((icon, *screen))
    })
}

/// The monitor under the pointer. `pointer_px` is what the OS query returns; in point space
/// that is points multiplied by the primary monitor's scale factor.
fn locate_pointer(
    pointer_px: (f64, f64),
    primary_scale: f64,
    screens: &[Screen],
    in_points: bool,
) -> Option<Screen> {
    let pointer = if in_points {
        (pointer_px.0 / primary_scale, pointer_px.1 / primary_scale)
    } else {
        pointer_px
    };
    screens
        .iter()
        .find(|screen| screen.bounds.contains(pointer))
        .copied()
}

/// Top-left corner for a popup of `size` hanging off the tray `icon`: below a menu bar or a
/// top panel, above a bottom taskbar, kept inside the work area.
fn anchor_to_icon(icon: Area, size: (f64, f64), work: Area, unit: f64) -> (f64, f64) {
    let x = icon.center().0 - size.0 / 2.0;
    let icon_in_upper_half = icon.center().1 < work.y + work.height / 2.0;
    let y = if icon_in_upper_half {
        icon.y + icon.height + ICON_GAP * unit
    } else {
        icon.y - size.1 - ICON_GAP * unit
    };
    keep_inside(work, (x, y), size, EDGE_MARGIN * unit)
}

fn center_in(work: Area, size: (f64, f64), unit: f64) -> (f64, f64) {
    let x = work.x + (work.width - size.0) / 2.0;
    let y = work.y + (work.height - size.1) / 2.0;
    keep_inside(work, (x, y), size, EDGE_MARGIN * unit)
}

fn keep_inside(work: Area, (x, y): (f64, f64), size: (f64, f64), margin: f64) -> (f64, f64) {
    // `max` last, so a popup larger than the work area still starts at its top-left.
    let fit = |value: f64, start: f64, extent: f64, length: f64| {
        value
            .min(start + extent - length - margin)
            .max(start + margin)
    };
    (
        fit(x, work.x, work.width, size.0),
        fit(y, work.y, work.height, size.1),
    )
}

fn place_popup(app: &AppHandle, win: &WebviewWindow, placement: PopupPlacement) {
    let in_points = DESKTOP_IN_POINTS;
    let Ok(monitors) = app.available_monitors() else {
        return;
    };
    let screens: Vec<Screen> = monitors
        .iter()
        .map(|monitor| Screen::from_monitor(monitor, in_points))
        .collect();
    let (Ok(outer), Ok(scale)) = (win.outer_size(), win.scale_factor()) else {
        return;
    };
    let logical = outer.to_logical::<f64>(scale);

    let under_pointer = pointer_screen(app, &screens, in_points);
    let size_on = |screen: &Screen| {
        let unit = screen.unit(in_points);
        (logical.width * unit, logical.height * unit)
    };
    let target = match placement {
        PopupPlacement::Tray(icon_px) => locate_icon(icon_px, under_pointer, &screens, in_points)
            .map(|(icon, screen)| {
                anchor_to_icon(icon, size_on(&screen), screen.work, screen.unit(in_points))
            }),
        PopupPlacement::Pointer => under_pointer
            .map(|screen| center_in(screen.work, size_on(&screen), screen.unit(in_points))),
    };
    // Unknown geometry (no tray rectangle on Linux, a monitor that just went away): leave the
    // popup where it last was.
    let Some((x, y)) = target else {
        return;
    };
    let _ = if in_points {
        win.set_position(LogicalPosition::new(x, y))
    } else {
        win.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32))
    };
}

fn pointer_screen(app: &AppHandle, screens: &[Screen], in_points: bool) -> Option<Screen> {
    let pointer = app.cursor_position().ok()?;
    let primary_scale = app
        .primary_monitor()
        .ok()
        .flatten()
        .map_or(1.0, |monitor| monitor.scale_factor());
    locate_pointer((pointer.x, pointer.y), primary_scale, screens, in_points)
}

// ---------------------------------------------------------------------------------------------
// Tray click vs. dismiss-on-blur
// ---------------------------------------------------------------------------------------------

/// Clicking the tray icon while the popup is open takes the focus away from the popup, which
/// dismisses it; without this the same click would then find it closed and open it again.
#[derive(Debug, Default)]
pub struct PopupToggle {
    dismissed_at: Option<Instant>,
    /// Decided when the button goes down, so a slow click still closes.
    close_on_release: bool,
}

/// How long after a dismissal a tray click still counts as the click that caused it.
const REOPEN_GUARD: Duration = Duration::from_millis(300);

impl PopupToggle {
    pub fn dismissed(&mut self, now: Instant) {
        self.dismissed_at = Some(now);
    }

    fn just_dismissed(&self, now: Instant) -> bool {
        self.dismissed_at
            .is_some_and(|at| now.saturating_duration_since(at) < REOPEN_GUARD)
    }

    /// Tray button went down.
    pub fn press(&mut self, visible: bool, now: Instant) {
        self.close_on_release = visible || self.just_dismissed(now);
    }

    /// Tray button came up. Returns whether the popup should open; otherwise it is, or stays,
    /// closed. Platforms that only report the release are covered by the same checks.
    pub fn release(&mut self, visible: bool, now: Instant) -> bool {
        let close =
            std::mem::take(&mut self.close_on_release) || visible || self.just_dismissed(now);
        !close
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POPUP: (f64, f64) = (360.0, 480.0);

    fn screen(bounds: (f64, f64, f64, f64), work: (f64, f64, f64, f64), scale: f64) -> Screen {
        let area = |(x, y, width, height)| Area {
            x,
            y,
            width,
            height,
        };
        Screen {
            bounds: area(bounds),
            work: area(work),
            scale,
        }
    }

    fn icon(x: f64, y: f64, width: f64, height: f64) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn popup_hangs_below_a_macos_menu_bar_icon() {
        // 1512x982 pt display at 2x; the menu bar is 37 pt high. The icon is reported in
        // device pixels: 28x37 pt at x = 1200 pt.
        let screens = [screen(
            (0.0, 0.0, 1512.0, 982.0),
            (0.0, 37.0, 1512.0, 875.0),
            2.0,
        )];
        let (icon, on) = locate_icon(icon(2400.0, 0.0, 56.0, 74.0), None, &screens, true).unwrap();
        assert_eq!(icon, self::icon(1200.0, 0.0, 28.0, 37.0));

        let unit = on.unit(true);
        let (x, y) = anchor_to_icon(icon, POPUP, on.work, unit);
        // Centred under the icon, just below the menu bar.
        assert_eq!(x, 1214.0 - 180.0);
        assert_eq!(y, 37.0 + EDGE_MARGIN);
    }

    #[test]
    fn popup_near_the_screen_edge_is_pulled_back_inside() {
        let screens = [screen(
            (0.0, 0.0, 1512.0, 982.0),
            (0.0, 37.0, 1512.0, 875.0),
            2.0,
        )];
        // Icon at the far right of the menu bar.
        let (icon, on) = locate_icon(icon(2960.0, 0.0, 56.0, 74.0), None, &screens, true).unwrap();
        let (x, _) = anchor_to_icon(icon, POPUP, on.work, on.unit(true));
        assert_eq!(x, 1512.0 - 360.0 - EDGE_MARGIN);
    }

    #[test]
    fn popup_sits_above_a_windows_taskbar_icon() {
        // 2560x1440 at 150 %: the taskbar takes the bottom 72 px.
        let screens = [screen(
            (0.0, 0.0, 2560.0, 1440.0),
            (0.0, 0.0, 2560.0, 1368.0),
            1.5,
        )];
        let (icon, on) =
            locate_icon(icon(2200.0, 1380.0, 36.0, 48.0), None, &screens, false).unwrap();
        let unit = on.unit(false);
        assert_eq!(unit, 1.5);
        // 360x480 logical is 540x720 device pixels on this monitor.
        let size = (POPUP.0 * unit, POPUP.1 * unit);
        let (x, y) = anchor_to_icon(icon, size, on.work, unit);
        assert_eq!(x, 2218.0 - 270.0);
        // The icon is inside the taskbar, so the margin above the taskbar wins over the gap.
        assert_eq!(y, 1368.0 - 720.0 - EDGE_MARGIN * 1.5);
    }

    #[test]
    fn popup_next_to_a_vertical_taskbar_stays_in_the_work_area() {
        // Taskbar on the left (72 px wide), tray icons at its bottom.
        let screens = [screen(
            (0.0, 0.0, 1920.0, 1080.0),
            (72.0, 0.0, 1848.0, 1080.0),
            1.0,
        )];
        let (icon, on) =
            locate_icon(icon(20.0, 1000.0, 32.0, 32.0), None, &screens, false).unwrap();
        let (x, y) = anchor_to_icon(icon, POPUP, on.work, 1.0);
        assert_eq!(x, 72.0 + EDGE_MARGIN);
        assert_eq!(y, 1000.0 - 480.0 - ICON_GAP);
    }

    #[test]
    fn icon_on_a_second_display_with_another_scale_is_found() {
        // Points: a 2x laptop panel and, to its right, a 1x external display.
        let screens = [
            screen((0.0, 0.0, 1512.0, 982.0), (0.0, 37.0, 1512.0, 875.0), 2.0),
            screen(
                (1512.0, 0.0, 2560.0, 1440.0),
                (1512.0, 25.0, 2560.0, 1415.0),
                1.0,
            ),
        ];
        // Menu bar of the external display, icon at x = 3600 pt, reported at scale 1.
        let (icon, on) = locate_icon(icon(3600.0, 0.0, 28.0, 25.0), None, &screens, true).unwrap();
        assert_eq!(on, screens[1]);
        assert_eq!(icon.x, 3600.0);
        let (x, y) = anchor_to_icon(icon, POPUP, on.work, on.unit(true));
        assert_eq!(x, 3614.0 - 180.0);
        assert_eq!(y, 25.0 + EDGE_MARGIN);
    }

    #[test]
    fn the_display_under_the_pointer_settles_an_ambiguous_icon() {
        let screens = [
            screen((0.0, 0.0, 1512.0, 982.0), (0.0, 37.0, 1512.0, 875.0), 2.0),
            screen(
                (1512.0, 0.0, 2560.0, 1440.0),
                (1512.0, 25.0, 2560.0, 1415.0),
                1.0,
            ),
        ];
        // x = 1600 pt on the 1x display. Read at 2x it would be 800 pt, inside the laptop
        // panel, which is what a search without the pointer settles on.
        let reported = icon(1600.0, 0.0, 28.0, 25.0);
        let (_, guessed) = locate_icon(reported, None, &screens, true).unwrap();
        assert_eq!(guessed, screens[0]);
        let (icon, on) = locate_icon(reported, Some(screens[1]), &screens, true).unwrap();
        assert_eq!(on, screens[1]);
        assert_eq!(icon.x, 1600.0);
    }

    #[test]
    fn a_stale_pointer_hint_falls_back_to_searching() {
        let screens = [
            screen((0.0, 0.0, 1920.0, 1080.0), (0.0, 0.0, 1920.0, 1040.0), 1.0),
            screen(
                (1920.0, 0.0, 1920.0, 1080.0),
                (1920.0, 0.0, 1920.0, 1040.0),
                1.0,
            ),
        ];
        let (_, on) = locate_icon(
            icon(1800.0, 1050.0, 24.0, 24.0),
            Some(screens[1]),
            &screens,
            false,
        )
        .unwrap();
        assert_eq!(on, screens[0]);
    }

    #[test]
    fn an_icon_outside_every_monitor_is_not_placed() {
        let screens = [screen(
            (0.0, 0.0, 1920.0, 1080.0),
            (0.0, 0.0, 1920.0, 1040.0),
            1.0,
        )];
        assert!(locate_icon(icon(5000.0, 5000.0, 32.0, 32.0), None, &screens, false).is_none());
    }

    #[test]
    fn shortcut_popup_is_centred_on_the_monitor_under_the_pointer() {
        let screens = [
            screen((0.0, 0.0, 1920.0, 1080.0), (0.0, 0.0, 1920.0, 1040.0), 1.0),
            screen(
                (1920.0, 0.0, 2560.0, 1440.0),
                (1920.0, 0.0, 2560.0, 1400.0),
                1.0,
            ),
        ];
        let on = locate_pointer((3000.0, 500.0), 1.0, &screens, false).unwrap();
        assert_eq!(on, screens[1]);
        let (x, y) = center_in(on.work, POPUP, on.unit(false));
        assert_eq!(x, 1920.0 + (2560.0 - 360.0) / 2.0);
        assert_eq!(y, (1400.0 - 480.0) / 2.0);
    }

    #[test]
    fn pointer_in_point_space_is_scaled_by_the_primary_monitor() {
        let screens = [
            screen((0.0, 0.0, 1512.0, 982.0), (0.0, 37.0, 1512.0, 875.0), 2.0),
            screen(
                (1512.0, 0.0, 2560.0, 1440.0),
                (1512.0, 25.0, 2560.0, 1415.0),
                1.0,
            ),
        ];
        // 2000 pt across, reported as 4000 because the primary display is 2x.
        let on = locate_pointer((4000.0, 600.0), 2.0, &screens, true).unwrap();
        assert_eq!(on, screens[1]);
        assert!(locate_pointer((40_000.0, 600.0), 2.0, &screens, true).is_none());
    }

    #[test]
    fn a_popup_taller_than_the_work_area_starts_at_its_top() {
        let work = Area {
            x: 0.0,
            y: 30.0,
            width: 800.0,
            height: 400.0,
        };
        let (_, y) = center_in(work, POPUP, 1.0);
        assert_eq!(y, 30.0 + EDGE_MARGIN);
    }

    #[test]
    fn windows_only_navigate_within_the_app() {
        let url = |s: &str| Url::parse(s).unwrap();
        for own in [
            "tauri://localhost/",
            "tauri://localhost/?view=quick-popup",
            "http://tauri.localhost/?view=quick-send",
            "https://tauri.localhost/index.html",
            "about:blank",
        ] {
            assert!(is_app_page(&url(own), None), "{own}");
        }
        for foreign in [
            "https://example.com/",
            "http://localhost:1420/",
            "http://tauri.localhost.evil.example/",
            "tauri://evil.example/",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "about:srcdoc",
            "javascript:alert(1)",
        ] {
            assert!(!is_app_page(&url(foreign), None), "{foreign}");
        }
    }

    #[test]
    fn a_development_build_may_also_load_the_dev_server() {
        let url = |s: &str| Url::parse(s).unwrap();
        let dev = url("http://localhost:1420");
        assert!(is_app_page(
            &url("http://localhost:1420/?view=quick-popup"),
            Some(&dev)
        ));
        // Same host, another port: not the dev server.
        assert!(!is_app_page(&url("http://localhost:8080/"), Some(&dev)));
        assert!(!is_app_page(&url("https://example.com/"), Some(&dev)));
    }

    #[test]
    fn the_configured_windows_are_the_ones_created_here_and_start_hidden() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let windows = config["app"]["windows"].as_array().unwrap();
        let labels: Vec<&str> = windows
            .iter()
            .map(|window| window["label"].as_str().unwrap())
            .collect();
        // `create_all` builds exactly these; one missing from `LABELS` would never exist.
        assert_eq!(labels, LABELS);
        for window in windows {
            let label = &window["label"];
            // Left to Tauri, a window that cannot be created is a panic without a dialog.
            assert_eq!(window["create"], false, "{label} must be created by us");
            // Startup decides what to show; a visible window would flash at a login launch.
            assert_eq!(window["visible"], false, "{label} must start hidden");
        }
    }

    #[test]
    fn show_requests_wait_until_windows_may_be_shown() {
        let early = EarlyShows::default();
        // Queued, not handed back to run.
        assert!(early.defer(|_: &AppHandle| {}).is_none());
        assert!(early.defer(|_: &AppHandle| {}).is_none());
        assert_eq!(early.release().len(), 2);
        // After the release, requests are handed back to run at once.
        assert!(early.defer(|_: &AppHandle| {}).is_some());
        assert!(early.release().is_empty());
    }

    #[test]
    fn tray_click_opens_a_closed_popup() {
        let mut toggle = PopupToggle::default();
        let t0 = Instant::now();
        toggle.press(false, t0);
        assert!(toggle.release(false, t0 + Duration::from_millis(80)));
    }

    #[test]
    fn tray_click_closes_an_open_popup_that_kept_the_focus() {
        // macOS: clicking the status item does not take the key window away.
        let mut toggle = PopupToggle::default();
        let t0 = Instant::now();
        toggle.press(true, t0);
        assert!(!toggle.release(true, t0 + Duration::from_millis(80)));
    }

    #[test]
    fn the_click_that_dismissed_the_popup_does_not_reopen_it() {
        // Windows: the taskbar takes the focus on button-down, the popup hides on blur, and
        // only then do the tray events arrive.
        let mut toggle = PopupToggle::default();
        let t0 = Instant::now();
        toggle.dismissed(t0);
        toggle.press(false, t0 + Duration::from_millis(5));
        // Even a slow click: the decision was made when the button went down.
        assert!(!toggle.release(false, t0 + Duration::from_millis(900)));
        // The next click opens it again.
        let t1 = t0 + Duration::from_secs(2);
        toggle.press(false, t1);
        assert!(toggle.release(false, t1 + Duration::from_millis(60)));
    }

    #[test]
    fn a_platform_that_only_reports_the_release_still_toggles() {
        let mut toggle = PopupToggle::default();
        let t0 = Instant::now();
        assert!(toggle.release(false, t0));
        assert!(!toggle.release(true, t0 + Duration::from_secs(1)));
        toggle.dismissed(t0 + Duration::from_secs(2));
        assert!(!toggle.release(false, t0 + Duration::from_millis(2100)));
        assert!(toggle.release(false, t0 + Duration::from_secs(5)));
    }
}
