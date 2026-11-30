//! The command list is written down three times: `generate_handler!` (what exists), build.rs
//! (what gets a permission) and permissions/app.toml (which window may call it). A command
//! missing from the second would be callable from every window only if the list were empty,
//! and missing from the third it cannot be called at all, so they are compared here.

use std::collections::{BTreeMap, BTreeSet};

/// The text between `start` and the next `end` after it.
fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let from = source.find(start).expect(start) + start.len();
    let len = source[from..].find(end).expect(end);
    &source[from..from + len]
}

/// The double-quoted strings in `source`, in order. Good for lists of plain identifiers.
fn quoted(source: &str) -> impl Iterator<Item = &str> {
    source.split('"').skip(1).step_by(2)
}

fn handler_commands() -> BTreeSet<String> {
    between(include_str!("lib.rs"), "generate_handler![", "]")
        .split("commands::")
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect()
        })
        .collect()
}

fn manifest_commands() -> BTreeSet<String> {
    let list = between(
        include_str!("../build.rs"),
        "const COMMANDS: &[&str] = &[",
        "];",
    );
    quoted(list).map(str::to_string).collect()
}

/// Set identifier to the commands it allows.
fn permission_sets() -> BTreeMap<String, BTreeSet<String>> {
    include_str!("../permissions/app.toml")
        .split("[[set]]")
        .skip(1)
        .map(|set| {
            let identifier = between(set, "identifier = \"", "\"").to_string();
            let commands = quoted(between(set, "permissions = [", "]"))
                .map(|permission| {
                    permission
                        .strip_prefix("allow-")
                        .expect("sets only allow")
                        .replace('-', "_")
                })
                .collect();
            (identifier, commands)
        })
        .collect()
}

/// The app command sets a window's capability grants.
fn granted_sets(capability: &str) -> BTreeSet<String> {
    let capability: serde_json::Value = serde_json::from_str(capability).unwrap();
    capability["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|permission| permission.as_str())
        .filter(|permission| permission.starts_with("app-"))
        .map(str::to_string)
        .collect()
}

fn commands_of(capability: &str) -> BTreeSet<String> {
    let sets = permission_sets();
    granted_sets(capability)
        .iter()
        .flat_map(|set| sets[set].iter().cloned())
        .collect()
}

const MAIN: &str = include_str!("../capabilities/main.json");
const QUICK_POPUP: &str = include_str!("../capabilities/quick-popup.json");
const QUICK_SEND: &str = include_str!("../capabilities/quick-send.json");

#[test]
fn every_command_has_a_permission() {
    assert!(
        handler_commands().len() > 30,
        "the handler list was not read"
    );
    assert_eq!(handler_commands(), manifest_commands());
}

#[test]
fn every_command_is_in_exactly_one_set() {
    let mut seen = BTreeSet::new();
    for (set, commands) in permission_sets() {
        for command in commands {
            assert!(seen.insert(command.clone()), "{command} is also in {set}");
        }
    }
    assert_eq!(seen, handler_commands());
}

#[test]
fn the_main_window_may_call_everything_but_the_quick_send_inbox() {
    let mut expected = handler_commands();
    expected.remove("take_quick_send_paths");
    assert_eq!(commands_of(MAIN), expected);
}

#[test]
fn the_quick_windows_cannot_change_settings_pair_or_open_files() {
    let sensitive = [
        "update_config",
        "complete_onboarding",
        "create_invite",
        "accept_invite",
        "start_phone_pairing",
        "create_shortcut_credentials",
        "start_ios_setup",
        "cancel_ios_setup",
        "accept_offer",
        "cancel_transfer",
        "delete_transfer",
        "clear_finished_transfers",
        "get_startup_notices",
        "remove_device",
        "update_device_options",
        "export_diagnostics",
        "receive_ticket",
        "describe_link",
        "revoke_share",
        "get_storage_settings",
        "save_storage_backend",
        "delete_storage_backend",
        "set_storage_password",
        "test_storage",
        "get_network_status",
        "test_network",
        "get_proxy_credentials",
        "set_proxy_password",
        "list_relay_tokens",
        "set_relay_token",
        "delete_share_record",
        "clear_ended_shares",
        "apply_pending_update",
        "check_for_updates",
        "open_transfer",
        "reveal_transfer",
        "reveal_share",
        "block_contact",
    ];
    for window in [QUICK_POPUP, QUICK_SEND] {
        let allowed = commands_of(window);
        for command in sensitive {
            assert!(!allowed.contains(command), "{command}");
        }
        // What every window needs to draw itself.
        assert!(allowed.contains("get_app_state"));
        assert!(allowed.contains("hide_current_window"));
        // Copying a link or key works the same from every window.
        assert!(allowed.contains("copy_text"));
        // "Show" on a request and "Open Lightning" bring the main window up; accepting stays there.
        assert!(allowed.contains("show_main_window"));
        assert!(!allowed.contains("ignore_offer") && !allowed.contains("block_offer_sender"));
    }
    // The popup works with the clipboard and cannot send files; Quick Send is the reverse.
    let popup = commands_of(QUICK_POPUP);
    assert!(popup.contains("push_local_clipboard"));
    assert!(!popup.contains("create_share") && !popup.contains("send_to_device"));
    let send = commands_of(QUICK_SEND);
    assert!(send.contains("send_to_device") && send.contains("take_quick_send_paths"));
    assert!(send.contains("send_to_contact"));
    // Only the windows with the Open dialog check where it may start.
    assert!(send.contains("is_folder") && !popup.contains("is_folder"));
    assert!(!send.contains("delete_clipboard"));
    // Clearing the history is for the windows that can delete its entries.
    assert!(popup.contains("delete_clipboard") && popup.contains("clear_clipboard_history"));
    assert!(!send.contains("clear_clipboard_history"));
    // The Explorer entry is on by default and managed in Settings only.
    assert!(!send.contains("register_win11_context_menu"));
    assert!(!popup.contains("register_win11_context_menu"));
}

#[test]
fn no_window_is_granted_a_plugin_it_does_not_use() {
    for capability in [MAIN, QUICK_POPUP, QUICK_SEND] {
        let capability: serde_json::Value = serde_json::from_str(capability).unwrap();
        for permission in capability["permissions"].as_array().unwrap() {
            let permission = permission.as_str().unwrap();
            // Driven from Rust only; the webviews have no business with them.
            for plugin in [
                "updater:",
                "notification:",
                "autostart:",
                "global-shortcut:",
                "opener:",
            ] {
                assert!(!permission.starts_with(plugin), "{permission}");
            }
            // No blanket grants: each permission names one thing.
            assert!(!permission.ends_with(":default"), "{permission}");
        }
    }
    // Saving is for the main window. Quick Send may only open files: opened by the hotkey or
    // the tray (always so on macOS), its file picker is the only way to give it any.
    assert!(!QUICK_POPUP.contains("dialog:"));
    assert!(QUICK_SEND.contains("\"dialog:allow-open\""));
    assert!(!QUICK_SEND.contains("dialog:allow-save"));
    // The Open dialog starts in Downloads, which only the windows with the dialog look up.
    for capability in [MAIN, QUICK_SEND] {
        assert!(capability.contains("\"core:path:allow-resolve-directory\""));
    }
    assert!(!QUICK_POPUP.contains("core:path:"));
}

#[test]
fn the_content_security_policy_is_strict() {
    let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let csp = &conf["app"]["security"]["csp"];
    assert_eq!(csp["default-src"], "'self'");
    // No inline or evaluated script, no inline style.
    assert_eq!(csp["script-src"], "'self'");
    assert_eq!(csp["style-src"], "'self'");
    assert_eq!(csp["object-src"], "'none'");
    for (directive, sources) in csp.as_object().unwrap() {
        let sources = sources.as_str().unwrap();
        for loose in ["'unsafe-inline'", "'unsafe-eval'", "*", "https:", "http: "] {
            assert!(
                !sources.split(' ').any(|source| source == loose.trim()),
                "{directive} allows {loose}"
            );
        }
    }
    // What the app needs beyond its own files: Tauri's IPC and the thumbnail scheme, in
    // the form each platform's webview uses.
    let connect = csp["connect-src"].as_str().unwrap();
    assert!(connect.contains("ipc:") && connect.contains("http://ipc.localhost"));
    let img = csp["img-src"].as_str().unwrap();
    for source in ["data:", "thumb:", "http://thumb.localhost"] {
        assert!(img.split(' ').any(|s| s == source), "{source}");
    }
    assert_eq!(crate::thumbnail::SCHEME, "thumb");
}
