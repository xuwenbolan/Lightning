//! Per-user Windows 11 context menu registration (no administrator elevation required).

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
