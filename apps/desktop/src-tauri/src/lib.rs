mod commands;
mod updater;
mod win_context_menu;

use commands::{register_hotkeys, DesktopState};
use lightning_core::{init_logging, AppConfig, LightningService};
use std::sync::Arc;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, WindowEvent,
};
use tracing::{info, warn};
use updater::{silent_check_and_download, PendingUpdateState};

fn apply_native_vibrancy(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial};
        let _ = apply_vibrancy(window, NSVisualEffectMaterial::HudWindow, None, Some(12.0));
    }
    #[cfg(target_os = "windows")]
    {
        use window_vibrancy::{apply_acrylic, apply_mica};
        if apply_mica(window, None).is_err() {
            let _ = apply_acrylic(window, Some((18, 18, 18, 180)));
        }
    }
}

pub fn run() {
    let data_dir = AppConfig::default_data_dir();
    let _log_guard = init_logging(&data_dir.join("logs")).ok();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            // Forward Explorer right-click file paths to the running resident tray instance.
            let paths: Vec<String> = argv.into_iter().skip(1).collect();
            if !paths.is_empty() {
                let _ = app.emit("lightning://quick-send-paths", &paths);
                if let Some(win) = app.get_webview_window("quick-send") {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            } else if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
                let _ = win.set_focus();
            }
        }))
        .setup(move |app| {
            let handle = app.handle().clone();
            let service = tauri::async_runtime::block_on(async {
                LightningService::start(data_dir).await
            })?;
            let pending_update = Arc::new(PendingUpdateState::default());

            // Apply Windows 11 Mica / macOS Vibrancy to all desktop windows when enabled.
            let cfg = service.config();
            if cfg.native_vibrancy {
                for label in ["main", "quick-popup", "quick-send"] {
                    if let Some(win) = app.get_webview_window(label) {
                        apply_native_vibrancy(&win);
                    }
                }
            }

            // Register global shortcuts configured during Onboarding / Settings.
            let _ = register_hotkeys(&handle, &cfg.shortcuts);

            // Bridge Rust core events to the React frontend.
            let mut rx = service.subscribe();
            let event_handle = handle.clone();
            tauri::async_runtime::spawn(async move {
                while let Ok(ev) = rx.recv().await {
                    let _ = event_handle.emit("lightning://event", &ev);
                }
            });

            // Silent background update check & download (15s after boot, then every 6 hours).
            if cfg.updater.auto_check_and_download {
                let upd_handle = handle.clone();
                let upd_svc = service.clone();
                let upd_state = pending_update.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    let mut interval =
                        tokio::time::interval(std::time::Duration::from_secs(6 * 3600));
                    loop {
                        interval.tick().await;
                        if let Err(err) =
                            silent_check_and_download(&upd_handle, &upd_svc, &upd_state).await
                        {
                            warn!(%err, "background update check failed");
                        }
                    }
                });
            }

            // System tray (Win11) / Menu bar (macOS) with dual-mode popup trigger.
            let show_main = MenuItem::with_id(app, "show-main", "Open Lightning", true, None::<&str>)?;
            let quick_send = MenuItem::with_id(app, "quick-send", "Quick Send", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_main, &quick_send, &quit])?;

            let _tray = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("Lightning")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show-main" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                    }
                    "quick-send" => {
                        if let Some(w) = app.get_webview_window("quick-send") {
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(w) = app.get_webview_window("quick-popup") {
                            if w.is_visible().unwrap_or(false) {
                                let _ = w.hide();
                            } else {
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                    }
                })
                .build(app)?;

            app.manage(DesktopState {
                service,
                pending_update,
            });
            info!("Lightning desktop initialized");
            Ok(())
        })
        .on_window_event(|window, event| {
            // Hide main window to tray instead of quitting so P2P background seeding keeps running.
            if window.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    let _ = window.hide();
                    api.prevent_close();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_app_state,
            commands::update_config,
            commands::complete_onboarding,
            commands::create_share,
            commands::receive_ticket,
            commands::revoke_share,
            commands::list_shares,
            commands::list_transfers,
            commands::list_clipboard,
            commands::push_local_clipboard,
            commands::set_clipboard_pinned,
            commands::delete_clipboard,
            commands::pair_ios_device,
            commands::list_devices,
            commands::remove_device,
            commands::test_openlist,
            commands::export_diagnostics,
            commands::register_win11_context_menu,
            commands::check_for_updates,
            commands::apply_pending_update,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Lightning desktop");
}
