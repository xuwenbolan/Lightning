//! System tray (Windows) / menu-bar item (macOS).
//!
//! Left click toggles the clipboard popup next to the icon; right click opens the menu. The
//! tray is installed before the core has started, so "Quit" works even while startup hangs.

use crate::{
    i18n,
    window::{self, Area, PopupPlacement},
};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager,
};

const TRAY_ID: &str = "lightning";

const SHOW_MAIN: &str = "show-main";
const CLIPBOARD: &str = "clipboard";
const QUICK_SEND: &str = "quick-send";
const QUIT: &str = "quit";

/// Menu items kept around so their labels can follow language changes.
struct TrayMenuItems {
    show_main: MenuItem<tauri::Wry>,
    clipboard: MenuItem<tauri::Wry>,
    quick_send: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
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
    });

    let mut tray = TrayIconBuilder::with_id(TRAY_ID);
    // macOS menu bar: transparent monochrome template icon, tinted by the system.
    #[cfg(target_os = "macos")]
    {
        tray = tray
            .icon(tauri::include_image!("icons/tray-template.png"))
            .icon_as_template(true);
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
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
    }
}
