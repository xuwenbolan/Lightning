//! The native side of the Appearance settings: window theme and translucent material.
//!
//! The webviews are transparent and the CSS leaves parts of them unpainted when a material is
//! behind them, so the two halves must agree: the material has to follow an explicit Light /
//! Dark choice (it would otherwise keep the OS appearance and make text illegible), and the
//! frontend is told which material the windows really have instead of assuming the setting.

use crate::window;
use serde::Serialize;
use tauri::{AppHandle, Manager, Theme, WebviewWindow};

/// What is behind the webview content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Material {
    /// Vibrancy (macOS) or Mica / acrylic (Windows): translucent areas show it.
    Native,
    /// Nothing: the frontend must paint every background itself.
    Solid,
}

/// The settings this module turns into native state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appearance {
    /// `AppConfig::theme`: `"system"`, `"light"` or `"dark"`.
    pub theme: String,
    /// `AppConfig::native_vibrancy`.
    pub translucent: bool,
}

/// `None` follows the OS appearance.
pub fn native_theme(setting: &str) -> Option<Theme> {
    match setting {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    }
}

/// Apply the theme and material to every window. Returns the material they ended up with.
pub fn apply(app: &AppHandle, appearance: &Appearance) -> Material {
    let theme = native_theme(&appearance.theme);
    // App-wide: all windows, their title bars and native menus.
    app.set_theme(theme);

    let windows: Vec<WebviewWindow> = window::LABELS
        .iter()
        .filter_map(|label| app.get_webview_window(label))
        .collect();
    let translucent = appearance.translucent;
    // The macOS material is a view that must be created on the main thread.
    let applied = on_main_thread(app, move || {
        let mut applied = true;
        for win in &windows {
            applied &= set_material(win, translucent, theme);
        }
        if translucent && !applied {
            // One window without it means the frontend paints solid backgrounds everywhere,
            // so do not leave a material behind the others.
            for win in &windows {
                set_material(win, false, theme);
            }
        }
        translucent && applied
    });
    if applied == Some(true) {
        Material::Native
    } else {
        Material::Solid
    }
}

/// Bring one (re-created) window in line with the others.
pub fn apply_to_window(app: &AppHandle, win: &WebviewWindow, appearance: &Appearance) {
    let theme = native_theme(&appearance.theme);
    let _ = win.set_theme(theme);
    let translucent = appearance.translucent;
    let win = win.clone();
    on_main_thread(app, move || set_material(&win, translucent, theme));
}

/// Run `f` on the main thread and wait for its result. Calling this from the main thread is
/// fine: the runtime then runs `f` in place.
fn on_main_thread<T: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(f());
    })
    .ok()?;
    rx.recv().ok()
}

/// Put the material behind `window` or take it away. Returns whether it is there afterwards.
#[cfg(target_os = "macos")]
fn set_material(window: &WebviewWindow, enabled: bool, _theme: Option<Theme>) -> bool {
    use window_vibrancy::{apply_vibrancy, clear_vibrancy, NSVisualEffectMaterial};
    // `apply_vibrancy` adds a new effect view on every call; drop the previous one first so
    // re-applying never stacks them. The view follows the app appearance by itself.
    let _ = clear_vibrancy(window);
    // Sidebar material: only the sidebar is translucent in the UI; the content area paints
    // an opaque background over it.
    enabled && apply_vibrancy(window, NSVisualEffectMaterial::Sidebar, None, Some(12.0)).is_ok()
}

#[cfg(target_os = "windows")]
fn set_material(window: &WebviewWindow, enabled: bool, theme: Option<Theme>) -> bool {
    use window_vibrancy::{apply_acrylic, apply_mica, clear_acrylic, clear_mica};
    if !enabled {
        if clear_mica(window).is_err() {
            let _ = clear_acrylic(window);
        }
        return false;
    }
    // An explicit Light / Dark choice flips the material too; `None` keeps following the OS.
    let dark = theme.map(|theme| theme == Theme::Dark);
    if apply_mica(window, dark).is_ok() {
        return true;
    }
    // No Mica before Windows 11. Acrylic there takes a fixed tint, so match the theme in effect.
    let dark = dark.unwrap_or_else(|| window.theme().is_ok_and(|theme| theme == Theme::Dark));
    let tint = if dark {
        (18, 18, 18, 180)
    } else {
        (243, 243, 243, 180)
    };
    apply_acrylic(window, Some(tint)).is_ok()
}

// No native window material on other platforms (e.g. Linux dev builds).
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn set_material(_window: &WebviewWindow, _enabled: bool, _theme: Option<Theme>) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_themes_are_forced_and_system_follows_the_os() {
        assert_eq!(native_theme("light"), Some(Theme::Light));
        assert_eq!(native_theme("dark"), Some(Theme::Dark));
        assert_eq!(native_theme("system"), None);
        // Unknown values (a newer config) behave like "system" rather than forcing a theme.
        assert_eq!(native_theme("sepia"), None);
    }

    #[test]
    fn material_serializes_as_the_frontend_expects() {
        assert_eq!(
            serde_json::to_value(Material::Native).unwrap(),
            serde_json::json!("native")
        );
        assert_eq!(
            serde_json::to_value(Material::Solid).unwrap(),
            serde_json::json!("solid")
        );
    }
}
