//! System tray (Windows) / menu-bar item (macOS).
//!
//! Left click toggles the clipboard popup next to the icon; right click opens the menu. The
//! tray is installed before the core has started, so "Quit" works even while startup hangs.
//! While requests wait for an answer the icon carries a dot, the tooltip says how many, and
//! the menu starts with "Requests (n)…".

use crate::{
    commands::DesktopState,
    i18n, notify,
    window::{self, Area, PopupPlacement},
};
use std::sync::Mutex;
use tauri::{
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager,
};

const TRAY_ID: &str = "lightning";

const SHOW_MAIN: &str = "show-main";
const CLIPBOARD: &str = "clipboard";
const QUICK_SEND: &str = "quick-send";
const QUIT: &str = "quit";
const REQUESTS: &str = "requests";

/// The accent of the dot on the icon where it is drawn in colour (Windows, Linux).
#[cfg_attr(target_os = "macos", allow(dead_code))]
const DOT_RGBA: [u8; 4] = [31, 107, 255, 255];

/// Menu items kept around so their labels can follow language changes.
struct TrayMenuItems {
    show_main: MenuItem<tauri::Wry>,
    clipboard: MenuItem<tauri::Wry>,
    quick_send: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
    /// "Requests (n)…", in the menu only while requests wait.
    requests: MenuItem<tauri::Wry>,
    menu: Menu<tauri::Wry>,
    /// Pending requests as last shown.
    pending: Mutex<usize>,
}

/// Create the tray icon. The labels use the system language until the config is loaded
/// (`relabel`).
pub fn install(app: &AppHandle) -> tauri::Result<()> {
    let labels = i18n::strings(i18n::Lang::resolve("auto"));
    let item = |id: &str, text: &str| MenuItem::with_id(app, id, text, true, None::<&str>);
    let show_main = item(SHOW_MAIN, labels.tray_open_main)?;
    let clipboard = item(CLIPBOARD, labels.tray_clipboard)?;
    let quick_send = item(QUICK_SEND, labels.tray_quick_send)?;
    let quit = item(QUIT, labels.tray_quit)?;
    let requests = item(REQUESTS, &i18n::with_count(labels.tray_requests, 0))?;
    let menu = Menu::with_items(
        app,
        &[
            &show_main,
            &clipboard,
            &quick_send,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;
    app.manage(TrayMenuItems {
        show_main,
        clipboard,
        quick_send,
        quit,
        requests,
        menu: menu.clone(),
        pending: Mutex::new(0),
    });

    let mut tray = TrayIconBuilder::with_id(TRAY_ID);
    // macOS menu bar: transparent monochrome template icon, tinted by the system.
    if let Some(icon) = tray_icon(app, false) {
        tray = tray.icon(icon);
    }
    #[cfg(target_os = "macos")]
    {
        tray = tray.icon_as_template(true);
    }
    tray.menu(&menu)
        // The menu belongs to the right button; by default a left click opens it as well
        // (Windows) or instead of delivering the click (macOS).
        .show_menu_on_left_click(false)
        .tooltip("Lightning")
        .on_menu_event(|app, event| match event.id.as_ref() {
            SHOW_MAIN => window::show(app, window::MAIN),
            CLIPBOARD => window::show_popup(app, popup_at_icon(app)),
            QUICK_SEND => window::show(app, window::QUICK_SEND),
            REQUESTS => notify::open_request(app, None),
            QUIT => crate::updater::quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state,
                rect,
                ..
            } = event
            {
                window::on_tray_button(
                    tray.app_handle(),
                    matches!(button_state, MouseButtonState::Down),
                    Area::from_tray_rect(&rect),
                );
            }
        })
        .build(app)?;
    Ok(())
}

/// Opened from the menu rather than by a click: anchor to the icon where the platform can say
/// where it is (not on Linux), otherwise fall back to the monitor under the pointer.
fn popup_at_icon(app: &AppHandle) -> PopupPlacement {
    app.tray_by_id(TRAY_ID)
        .and_then(|tray| tray.rect().ok().flatten())
        .map_or(PopupPlacement::Pointer, |rect| {
            PopupPlacement::Tray(Area::from_tray_rect(&rect))
        })
}

/// Follow the language setting.
pub fn relabel(app: &AppHandle, strings: &i18n::NativeStrings) {
    if let Some(items) = app.try_state::<TrayMenuItems>() {
        let _ = items.show_main.set_text(strings.tray_open_main);
        let _ = items.clipboard.set_text(strings.tray_clipboard);
        let _ = items.quick_send.set_text(strings.tray_quick_send);
        let _ = items.quit.set_text(strings.tray_quit);
        let pending = *items.pending.lock().unwrap();
        label_pending(app, &items, strings, pending);
    }
}

/// Show how many requests wait: the dot on the icon, the tooltip and the first menu item.
pub fn show_pending(app: &AppHandle, pending: usize) {
    let Some(items) = app.try_state::<TrayMenuItems>() else {
        return;
    };
    let before = std::mem::replace(&mut *items.pending.lock().unwrap(), pending);
    if (before > 0) != (pending > 0) {
        if pending > 0 {
            let _ = items.menu.insert(&items.requests, 0);
        } else {
            let _ = items.menu.remove(&items.requests);
        }
        if let (Some(tray), Some(icon)) = (app.tray_by_id(TRAY_ID), tray_icon(app, pending > 0)) {
            #[cfg(target_os = "macos")]
            let _ = tray.set_icon_with_as_template(Some(icon), true);
            #[cfg(not(target_os = "macos"))]
            let _ = tray.set_icon(Some(icon));
        }
    }
    let locale = app
        .state::<DesktopState>()
        .service_if_ready()
        .map(|service| service.config().locale)
        .unwrap_or_else(|| "auto".into());
    label_pending(
        app,
        &items,
        i18n::strings(i18n::Lang::resolve(&locale)),
        pending,
    );
}

fn label_pending(
    app: &AppHandle,
    items: &TrayMenuItems,
    strings: &i18n::NativeStrings,
    pending: usize,
) {
    let _ = items
        .requests
        .set_text(i18n::with_count(strings.tray_requests, pending));
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let tooltip = if pending > 0 {
            i18n::with_count(strings.tray_tooltip_requests, pending)
        } else {
            "Lightning".to_string()
        };
        let _ = tray.set_tooltip(Some(tooltip));
    }
}

/// The tray icon, with the pending-request dot or without. macOS: the monochrome template the
/// system tints, the dot drawn in the same ink. Elsewhere: the app icon with an accent dot.
fn tray_icon(app: &AppHandle, dot: bool) -> Option<Image<'static>> {
    #[cfg(target_os = "macos")]
    let (base, colour) = {
        let _ = app;
        (
            tauri::include_image!("icons/tray-template.png"),
            [0, 0, 0, 255],
        )
    };
    #[cfg(not(target_os = "macos"))]
    let (base, colour) = (app.default_window_icon()?.clone(), DOT_RGBA);
    if !dot {
        return Some(base.to_owned());
    }
    let (width, height) = (base.width(), base.height());
    Some(Image::new_owned(
        with_dot(base.rgba(), width, height, colour),
        width,
        height,
    ))
}

/// The overlay on the taskbar button while requests wait (Windows): an accent dot.
#[cfg(target_os = "windows")]
pub fn pending_overlay() -> Image<'static> {
    const SIZE: u32 = 16;
    let clear = vec![0; (SIZE * SIZE * 4) as usize];
    Image::new_owned(
        dot_at(
            &clear,
            SIZE,
            SIZE,
            SIZE as f32 / 2.0,
            SIZE as f32 / 2.0,
            7.0,
            DOT_RGBA,
        ),
        SIZE,
        SIZE,
    )
}

/// `rgba` with a filled dot in its top-right corner, cleared around by a thin transparent ring
/// so it reads apart from the glyph under it.
fn with_dot(rgba: &[u8], width: u32, height: u32, colour: [u8; 4]) -> Vec<u8> {
    let radius = width.min(height) as f32 * 0.19;
    let (cx, cy) = (width as f32 - radius - 0.5, radius + 0.5);
    let ring = dot_at(
        rgba,
        width,
        height,
        cx,
        cy,
        radius + width as f32 * 0.06,
        [0, 0, 0, 0],
    );
    dot_at(&ring, width, height, cx, cy, radius, colour)
}

/// `rgba` with a disc of `colour` (anti-aliased edge) centred at (`cx`, `cy`).
fn dot_at(
    rgba: &[u8],
    width: u32,
    height: u32,
    cx: f32,
    cy: f32,
    radius: f32,
    colour: [u8; 4],
) -> Vec<u8> {
    let mut out = rgba.to_vec();
    for y in 0..height {
        for x in 0..width {
            let distance = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let cover = (radius - distance + 0.5).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            let i = ((y * width + x) * 4) as usize;
            for c in 0..4 {
                let under = f32::from(out[i + c]);
                out[i + c] = (under + (f32::from(colour[c]) - under) * cover).round() as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dot_sits_in_the_top_right_corner_and_leaves_the_rest_alone() {
        let (w, h) = (32u32, 32u32);
        let grey = [128u8, 128, 128, 255].repeat((w * h) as usize);
        let dotted = with_dot(&grey, w, h, DOT_RGBA);
        let at = |x: u32, y: u32| &dotted[((y * w + x) * 4) as usize..][..4];
        // Inside the dot: the accent.
        assert_eq!(at(w - 7, 6), &DOT_RGBA);
        // Far from it: untouched.
        assert_eq!(at(4, h - 4), &[128, 128, 128, 255]);
        assert_eq!(dotted.len(), grey.len());
    }
}
