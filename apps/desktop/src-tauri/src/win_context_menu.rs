//! Per-user Windows 11 context menu registration (no administrator elevation required).
//!
//! The entry is on by default: it is (re-)registered at every start, which also points it at
//! the executable of the version that is running now, unless the user removed it in Settings
//! (`DesktopPrefs::explorer_menu_removed`). The uninstaller deletes the keys
//! (`windows/installer-hooks.nsh`).

#[cfg(target_os = "windows")]
const TARGETS: [&str; 2] = [
    r"Software\Classes\*\shell\LightningSend",
    r"Software\Classes\Directory\shell\LightningSend",
];

#[cfg(target_os = "windows")]
pub fn register_context_menu(label: &str) -> Result<(), String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_str = exe.to_string_lossy();
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);

    for target in TARGETS {
        let (key, _) = hkcu.create_subkey(target).map_err(|e| e.to_string())?;
        key.set_value("", &label).map_err(|e| e.to_string())?;
        key.set_value("Icon", &format!("{exe_str},0"))
            .map_err(|e| e.to_string())?;
        // Explorer hides a verb with the default model ("Document") when more than 15 items
        // are selected. "Player" shows it for any number; Explorer still starts the command
        // once per item, and the running instance collects them (`quick_send::Inbox`).
        key.set_value("MultiSelectModel", &"Player")
            .map_err(|e| e.to_string())?;

        let (cmd, _) = key.create_subkey("command").map_err(|e| e.to_string())?;
        cmd.set_value("", &format!("\"{exe_str}\" \"%1\""))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub fn unregister_context_menu() -> Result<(), String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for target in TARGETS {
        let _ = hkcu.delete_subkey_all(target);
    }
    Ok(())
}

/// Update the label of an already-registered entry (e.g. after the language
/// changes). Does nothing if the user never added the entry.
#[cfg(target_os = "windows")]
pub fn relabel_context_menu(label: &str) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for target in TARGETS {
        if let Ok(key) = hkcu.open_subkey_with_flags(target, KEY_SET_VALUE) {
            let _ = key.set_value("", &label);
        }
    }
}

/// At startup: add the entry, or refresh it (executable path, label, multi-select model),
/// unless the user removed it. Debug builds leave an installed copy's entry alone.
pub fn register_on_start(label: &str, removed_by_user: bool) {
    if removed_by_user || cfg!(debug_assertions) || !cfg!(target_os = "windows") {
        return;
    }
    if let Err(err) = register_context_menu(label) {
        tracing::warn!(%err, "could not add the Explorer menu entry");
    }
}

#[cfg(not(target_os = "windows"))]
pub fn register_context_menu(_label: &str) -> Result<(), String> {
    Err("Windows context menu registration is only supported on Windows 11".into())
}

#[cfg(not(target_os = "windows"))]
pub fn unregister_context_menu() -> Result<(), String> {
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn relabel_context_menu(_label: &str) {}
