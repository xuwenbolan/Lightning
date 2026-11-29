mod commands;
mod i18n;
mod thumbnail;
mod updater;
mod win_context_menu;

use commands::{register_hotkeys, DesktopState};
use lightning_core::{init_logging, AppConfig, LightningService};
use std::sync::Arc;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, RunEvent, WindowEvent,
};
use tauri_plugin_autostart::ManagerExt;
use tracing::{info, warn};
use updater::{silent_check_and_download, PendingUpdateState};

/// Passed by the login item so a launch at login starts in the background.
const AUTOSTART_ARG: &str = "--autostart";

/// Tray menu items kept around so their labels can follow language changes.
struct TrayMenuItems {
    show_main: MenuItem<tauri::Wry>,
    quick_send: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

/// Re-label native surfaces (tray menu, Explorer context menu) after the
/// language setting changes.
pub(crate) fn apply_native_locale(app: &tauri::AppHandle, locale_setting: &str) {
    let s = i18n::strings(i18n::Lang::resolve(locale_setting));
    if let Some(items) = app.try_state::<TrayMenuItems>() {
        let _ = items.show_main.set_text(s.tray_open_main);
        let _ = items.quick_send.set_text(s.tray_quick_send);
        let _ = items.quit.set_text(s.tray_quit);
    }
    win_context_menu::relabel_context_menu(s.context_menu_send);
}

fn apply_native_vibrancy(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial};
        // Sidebar material: only the sidebar is translucent in the UI; the content area paints
        // an opaque background over it.
        let _ = apply_vibrancy(window, NSVisualEffectMaterial::Sidebar, None, Some(12.0));
    }
    #[cfg(target_os = "windows")]
    {
        use window_vibrancy::{apply_acrylic, apply_mica};
        if apply_mica(window, None).is_err() {
            let _ = apply_acrylic(window, Some((18, 18, 18, 180)));
        }
    }
    // No native window material on other platforms (e.g. Linux dev builds).
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = window;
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
            Some(vec![AUTOSTART_ARG]),
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .register_asynchronous_uri_scheme_protocol(thumbnail::SCHEME, |ctx, request, responder| {
            let Some(state) = ctx.app_handle().try_state::<DesktopState>() else {
                responder.respond(
                    tauri::http::Response::builder()
                        .status(tauri::http::StatusCode::SERVICE_UNAVAILABLE)
                        .body(Vec::new())
                        .expect("static response"),
                );
                return;
            };
            let service = state.service.clone();
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(thumbnail::serve(&service, &request));
            });
        })
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            // Forward Explorer right-click file paths to the running resident tray instance.
            let paths: Vec<String> = argv
                .into_iter()
                .skip(1)
                .filter(|a| a != AUTOSTART_ARG)
                .collect();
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
            let service =
                tauri::async_runtime::block_on(async { LightningService::start(data_dir).await })?;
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

            // The login item can be removed in System Settings / Task Manager, so the OS is the
            // source of truth at startup. Launched at login: stay in the menu bar / tray.
            if let Ok(enabled) = handle.autolaunch().is_enabled() {
                if enabled != cfg.autostart {
                    let mut synced = cfg.clone();
                    synced.autostart = enabled;
                    if let Err(err) = service.update_config(synced) {
                        warn!(%err, "could not record the login item state");
                    }
                }
            }
            if std::env::args().any(|a| a == AUTOSTART_ARG) && cfg.onboarding_completed {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
            }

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
            let labels = i18n::strings(i18n::Lang::resolve(&cfg.locale));
            let show_main =
                MenuItem::with_id(app, "show-main", labels.tray_open_main, true, None::<&str>)?;
            let quick_send = MenuItem::with_id(
                app,
                "quick-send",
                labels.tray_quick_send,
                true,
                None::<&str>,
            )?;
            let quit = MenuItem::with_id(app, "quit", labels.tray_quit, true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_main, &quick_send, &quit])?;
            app.manage(TrayMenuItems {
                show_main,
                quick_send,
                quit,
            });

            let mut tray = TrayIconBuilder::new();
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
            let _tray = tray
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
            commands::pair_bridge_device,
            commands::queue_for_phone,
            commands::list_outbox,
            commands::remove_outbox_item,
            commands::list_devices,
            commands::remove_device,
            commands::get_device_code,
            commands::pair_desktop,
            commands::set_device_options,
            commands::send_to_device,
            commands::list_device_presence,
            commands::refresh_device_presence,
            commands::test_openlist,
            commands::export_diagnostics,
            commands::register_win11_context_menu,
            commands::check_for_updates,
            commands::apply_pending_update,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Lightning desktop")
        .run(|app, event| {
            // Close the iroh endpoint / blob store / LAN bridge gracefully before the process exits.
            if let RunEvent::Exit = event {
                if let Some(state) = app.try_state::<DesktopState>() {
                    let service = state.service.clone();
                    tauri::async_runtime::block_on(async move { service.shutdown().await });
                }
            }
        });
}
