//! Global shortcuts, with every failure reported back so Settings can show it.

use crate::window;
use lightning_core::HotkeyConfig;
use serde::Serialize;
use tauri::AppHandle;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tracing::warn;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutErrorKind {
    /// The combo string could not be parsed.
    Invalid,
    /// Same combo as the other Lightning shortcut.
    Duplicate,
    /// The OS refused it, usually because another app owns the combo.
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShortcutError {
    pub kind: ShortcutErrorKind,
    /// The raw reason, for a tooltip or the log; the UI localizes by `kind`.
    pub detail: String,
}

/// Outcome per shortcut of the last registration. `None`: registered, or turned off.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ShortcutErrors {
    pub clipboard_popup: Option<ShortcutError>,
    pub quick_send: Option<ShortcutError>,
}

#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// Empty setting: the shortcut is turned off.
    Off,
    Register(Shortcut),
    Reject(ShortcutError),
}

fn parse(combo: &str) -> Plan {
    let combo = combo.trim();
    if combo.is_empty() {
        return Plan::Off;
    }
    match combo.parse::<Shortcut>() {
        Ok(shortcut) => Plan::Register(shortcut),
        Err(err) => Plan::Reject(ShortcutError {
            kind: ShortcutErrorKind::Invalid,
            detail: err.to_string(),
        }),
    }
}

/// Decide what to register for (clipboard popup, quick send).
fn plan(hotkeys: &HotkeyConfig) -> (Plan, Plan) {
    let popup = parse(&hotkeys.clipboard_popup);
    let mut send = parse(&hotkeys.quick_send);
    if let (Plan::Register(a), Plan::Register(b)) = (&popup, &send) {
        if a == b {
            // The OS would accept the first and refuse the second with an opaque error.
            send = Plan::Reject(ShortcutError {
                kind: ShortcutErrorKind::Duplicate,
                detail: format!(
                    "{} is already used for the clipboard popup",
                    b.into_string()
                ),
            });
        }
    }
    (popup, send)
}

/// Remove both shortcuts (while the Settings recorder captures a new combo: a registered combo
/// is swallowed by the OS and would trigger its action instead of being recorded).
pub fn unregister(app: &AppHandle) {
    if let Err(err) = app.global_shortcut().unregister_all() {
        warn!(%err, "could not unregister the global shortcuts");
    }
}

/// Replace the registered shortcuts with the configured ones.
pub fn register(app: &AppHandle, hotkeys: &HotkeyConfig) -> ShortcutErrors {
    unregister(app);
    let (popup, send) = plan(hotkeys);
    ShortcutErrors {
        clipboard_popup: bind(app, popup, |app| {
            window::toggle_popup(app, window::PopupPlacement::Pointer)
        }),
        quick_send: bind(app, send, |app| window::show(app, window::QUICK_SEND)),
    }
}

fn bind(
    app: &AppHandle,
    plan: Plan,
    action: impl Fn(&AppHandle) + Send + Sync + 'static,
) -> Option<ShortcutError> {
    let shortcut = match plan {
        Plan::Off => return None,
        Plan::Reject(error) => return Some(error),
        Plan::Register(shortcut) => shortcut,
    };
    app.global_shortcut()
        .on_shortcut(shortcut, move |app, _shortcut, event| {
            // The handler also runs when the keys are released; acting on both would open
            // the window and immediately toggle it away again.
            if event.state == ShortcutState::Pressed {
                action(app);
            }
        })
        .err()
        .map(|err| {
            warn!(%err, shortcut = %shortcut.into_string(), "could not register a global shortcut");
            ShortcutError {
                kind: ShortcutErrorKind::Unavailable,
                detail: err.to_string(),
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hotkeys(clipboard_popup: &str, quick_send: &str) -> HotkeyConfig {
        HotkeyConfig {
            clipboard_popup: clipboard_popup.into(),
            quick_send: quick_send.into(),
        }
    }

    fn kind(plan: &Plan) -> Option<ShortcutErrorKind> {
        match plan {
            Plan::Reject(error) => Some(error.kind),
            _ => None,
        }
    }

    #[test]
    fn distinct_combos_are_both_registered() {
        let (popup, send) = plan(&hotkeys("CmdOrCtrl+Shift+V", "CmdOrCtrl+Shift+L"));
        assert!(matches!(popup, Plan::Register(_)));
        assert!(matches!(send, Plan::Register(_)));
        assert_ne!(popup, send);
    }

    #[test]
    fn the_default_config_is_registrable() {
        let (popup, send) = plan(&HotkeyConfig::default());
        assert!(matches!(popup, Plan::Register(_)), "{popup:?}");
        assert!(matches!(send, Plan::Register(_)), "{send:?}");
    }

    #[test]
    fn an_empty_combo_turns_the_shortcut_off_without_an_error() {
        let (popup, send) = plan(&hotkeys("", "   "));
        assert_eq!(popup, Plan::Off);
        assert_eq!(send, Plan::Off);
    }

    #[test]
    fn an_unparsable_combo_is_reported_as_invalid() {
        let (popup, send) = plan(&hotkeys("Ctrl+Shift+NotAKey", "Ctrl+Shift+L"));
        assert_eq!(kind(&popup), Some(ShortcutErrorKind::Invalid));
        assert!(matches!(send, Plan::Register(_)));
    }

    #[test]
    fn the_same_combo_twice_is_reported_on_quick_send() {
        // Written differently, but the same keys.
        let (popup, send) = plan(&hotkeys("Ctrl+Shift+V", "shift+control+v"));
        assert!(matches!(popup, Plan::Register(_)));
        assert_eq!(kind(&send), Some(ShortcutErrorKind::Duplicate));
    }

    #[test]
    fn errors_serialize_as_the_frontend_expects() {
        let errors = ShortcutErrors {
            clipboard_popup: None,
            quick_send: Some(ShortcutError {
                kind: ShortcutErrorKind::Unavailable,
                detail: "taken".into(),
            }),
        };
        assert_eq!(
            serde_json::to_value(errors).unwrap(),
            serde_json::json!({
                "clipboard_popup": null,
                "quick_send": { "kind": "unavailable", "detail": "taken" },
            })
        );
    }
}
