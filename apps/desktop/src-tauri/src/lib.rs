#[cfg(test)]
mod acl_tests;
mod appearance;
mod commands;
mod error;
mod events;
mod files;
mod i18n;
mod notify;
mod prefs;
mod quick_send;
mod reveal;
mod shortcuts;
mod startup;
mod thumbnail;
mod tray;
mod updater;
mod validate;
mod views;
mod win_context_menu;
mod window;

use commands::DesktopState;
use events::Relayed;
use lightning_core::{init_logging, AppConfig, LightningService};
use startup::{Launch, AUTOSTART_ARG};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, RunEvent};
use tauri_plugin_autostart::ManagerExt;
use tracing::{info, warn};

/// Re-label native surfaces (tray menu, Explorer context menu) after the
/// language setting changes.
pub(crate) fn apply_native_locale(app: &AppHandle, locale_setting: &str) {
    let s = i18n::strings(i18n::Lang::resolve(locale_setting));
    tray::relabel(app, s);
    win_context_menu::relabel_context_menu(s.context_menu_send);
}

pub fn run() {
    let data_dir = AppConfig::default_data_dir();
    let _log_guard = init_logging(&data_dir.join("logs")).ok();

    let built = tauri::Builder::default()
        // Must be the first plugin: a second launch hands its arguments to the running
        // instance here and exits before anything else is set up.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            on_second_launch(app, &argv)
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![AUTOSTART_ARG]),
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(DesktopState::new(data_dir.clone()))
        .register_asynchronous_uri_scheme_protocol(thumbnail::SCHEME, |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            tauri::async_runtime::spawn(async move {
                let Ok(service) = app.state::<DesktopState>().service().await else {
                    responder.respond(
                        tauri::http::Response::builder()
                            .status(tauri::http::StatusCode::SERVICE_UNAVAILABLE)
                            .body(Vec::new())
                            .expect("static response"),
                    );
                    return;
                };
                tauri::async_runtime::spawn_blocking(move || {
                    let known = &app.state::<DesktopState>().files;
                    responder.respond(thumbnail::serve(known, &service, &request));
                });
            });
        })
        .setup(|app| {
            start(app.handle());
            Ok(())
        })
        .on_window_event(window::on_event)
        .invoke_handler(tauri::generate_handler![
            commands::get_app_state,
            commands::update_config,
            commands::complete_onboarding,
            commands::set_shortcuts_suspended,
            commands::take_quick_send_paths,
            commands::hide_current_window,
            commands::get_startup_notices,
            commands::create_share,
            commands::receive_ticket,
            commands::describe_link,
            commands::revoke_share,
            commands::list_shares,
            commands::delete_share_record,
            commands::clear_ended_shares,
            commands::list_transfers,
            commands::delete_transfer,
            commands::is_folder,
            commands::clear_finished_transfers,
            commands::cancel_transfer,
            commands::list_clipboard,
            commands::push_local_clipboard,
            commands::set_clipboard_pinned,
            commands::delete_clipboard,
            commands::clear_clipboard_history,
            commands::copy_text,
            commands::queue_for_phone,
            commands::list_outbox,
            commands::remove_outbox_item,
            commands::clear_downloaded_outbox,
            commands::list_devices,
            commands::remove_device,
            commands::update_device_options,
            commands::send_to_device,
            commands::list_device_presence,
            commands::list_contact_presence,
            commands::refresh_device_presence,
            commands::create_invite,
            commands::cancel_invite,
            commands::inspect_invite,
            commands::accept_invite,
            commands::list_contacts,
            commands::add_contact,
            commands::rename_contact,
            commands::set_contact_auto_accept,
            commands::block_contact,
            commands::remove_contact,
            commands::send_to_contact,
            commands::list_outgoing_offers,
            commands::list_incoming_offers,
            commands::cancel_offer,
            commands::copy_link_instead,
            commands::accept_offer,
            commands::ignore_offer,
            commands::block_offer_sender,
            commands::show_main_window,
            commands::get_bridge_status,
            commands::restart_bridge,
            commands::start_phone_pairing,
            commands::relink_phone,
            commands::cancel_phone_pairing,
            commands::create_shortcut_credentials,
            commands::start_ios_setup,
            commands::cancel_ios_setup,
            commands::phone_page_links,
            commands::get_storage_settings,
            commands::save_storage_backend,
            commands::delete_storage_backend,
            commands::set_storage_password,
            commands::test_storage,
            commands::get_network_status,
            commands::test_network,
            commands::get_proxy_credentials,
            commands::set_proxy_password,
            commands::list_relay_tokens,
            commands::set_relay_token,
            commands::export_diagnostics,
            commands::register_win11_context_menu,
            commands::reveal_transfer,
            commands::open_transfer,
            commands::reveal_share,
            commands::get_update_status,
            commands::check_for_updates,
            commands::apply_pending_update,
            commands::cancel_pending_update,
        ])
        .build(tauri::generate_context!());

    let app = match built {
        Ok(app) => app,
        Err(err) => {
            // Nothing is on screen yet and there is no console in a release build.
            startup::report_fatal(&err.to_string(), &data_dir);
            std::process::exit(1);
        }
    };
    app.run(|app, event| match event {
        // Close the iroh endpoint / blob store / LAN bridge gracefully before the process exits.
        RunEvent::Exit => {
            if let Some(service) = app.state::<DesktopState>().service_if_ready() {
                tauri::async_runtime::block_on(async move { service.shutdown().await });
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => window::reopen(app),
        // Files and folders dropped onto the Dock icon (or opened with Lightning), also the
        // ones that started it.
        #[cfg(target_os = "macos")]
        RunEvent::Opened { urls } => on_opened(app, &urls),
        _ => {}
    });
}

/// The system handed files to Lightning (macOS: dropped onto the Dock icon). They go where
/// Explorer's "Send with Lightning" sends them on Windows.
#[cfg(target_os = "macos")]
fn on_opened(app: &AppHandle, urls: &[url::Url]) {
    let paths = startup::opened_paths(urls);
    if paths.is_empty() {
        return;
    }
    let state = app.state::<DesktopState>();
    if state.service_if_ready().is_none() {
        // Most likely the drop that started the app: it opens Quick Send, not the main window.
        state.quick_send.opened_while_starting();
    }
    quick_send::deliver(app, paths);
}

/// Another instance was started while this one is running.
fn on_second_launch(app: &AppHandle, argv: &[String]) {
    let paths = startup::send_paths(argv);
    if !paths.is_empty() {
        // Explorer's "Send with Lightning": one launch per selected file.
        quick_send::deliver(app, paths);
    } else if !startup::is_autostart(argv) {
        window::show(app, window::MAIN);
    }
}

/// The setup hook. It only installs what must exist immediately and returns, so the event loop
/// keeps running while the core starts; an error is shown to the user instead of becoming
/// Tauri's "Failed to setup app" panic.
fn start(app: &AppHandle) {
    // Relative paths and dialogs without a starting folder must not land in the install
    // folder, which is the working directory of a process Windows starts from a shortcut.
    if let Ok(home) = app.path().home_dir() {
        if let Err(err) = std::env::set_current_dir(&home) {
            warn!(%err, "could not change to the home folder");
        }
    }
    if let Err(err) = window::create_all(app).and_then(|()| tray::install(app)) {
        fail(app, format!("{err:#}"));
        return;
    }
    let state = app.state::<DesktopState>();
    state.updater.init(app);
    notify::Receipts::listen_for_clicks(app);
    // Read here rather than in `run`: a launch that only hands its arguments to the running
    // instance never gets this far, so it cannot use up the mark left for an update restart.
    let launch = Launch::detect(std::env::args_os(), &state.data_dir);
    state.quick_send.push(launch.paths.clone());

    let slow_start = {
        let (app, launch) = (app.clone(), launch.clone());
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(startup::SLOW_START_REVEAL).await;
            // The loading state is better than no sign of life. Whether onboarding is done is
            // not known yet, so a login launch stays hidden for now.
            open_windows(&app, &launch, true);
        })
    };
    let data_dir = state.data_dir.clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // In a task of its own: a panic in there must end in the same dialog as an error, not
        // in commands that never answer and a window that loads forever.
        let started = tauri::async_runtime::spawn(LightningService::start(data_dir)).await;
        slow_start.abort();
        match started {
            Ok(Ok(service)) => finish_startup(&app, service, &launch).await,
            Ok(Err(err)) => fail(&app, format!("{err:#}")),
            Err(panicked) => fail(&app, panicked.to_string()),
        }
    });
}

/// The core is running: derive the native state from its config, start the background jobs,
/// release the waiting commands and open the windows this launch is for.
async fn finish_startup(app: &AppHandle, service: Arc<LightningService>, launch: &Launch) {
    let state = app.state::<DesktopState>();
    let mut cfg = service.config();
    {
        let _serial = state.lock_config().await;
        // The login item can be removed in System Settings / Task Manager, so the OS is the
        // source of truth at startup.
        if let Ok(enabled) = app.autolaunch().is_enabled() {
            if enabled != cfg.autostart {
                cfg.autostart = enabled;
                if let Err(err) = service.update_config(cfg.clone()) {
                    warn!(%err, "could not record the login item state");
                }
            }
        }
        // Theme, material, shortcuts and native labels, before any window is shown.
        state.apply_config(app, &cfg);
        let strings = i18n::strings(i18n::Lang::resolve(&cfg.locale));
        win_context_menu::register_on_start(
            strings.context_menu_send,
            state.prefs.get().explorer_menu_removed,
        );
    }

    // Bridge Rust core events to the React frontend. Subscribed before the recorded files are
    // read, so a transfer that completes in between is seen by one of the two.
    let rx = service.subscribe();
    state.files.reload(&service);
    // What is waiting now is the baseline for request notifications, and the tray's count.
    state.receipts.seed_offers(app, &service);
    let (event_handle, event_service) = (app.clone(), service.clone());
    tauri::async_runtime::spawn(events::relay(rx, move |item| {
        let state = event_handle.state::<DesktopState>();
        let _ = match item {
            Relayed::Event(event) => {
                // First what the shell itself derives from the event; the webviews may ask
                // for a preview of a new row the moment they hear of it.
                state.files.observe(&event);
                state.receipts.observe(&event_handle, &event);
                if events::changes_devices(&event) {
                    events::devices_changed(&event_handle);
                }
                // Never the event as it is: a share carries its password hash.
                event_handle.emit(events::CORE_EVENT, views::event_view(&event))
            }
            Relayed::Resync(resync) => {
                state.files.reload(&event_service);
                // The skipped events may have changed the requests: the tray and the Dock
                // count catch up as the windows do.
                state.receipts.reload_offers(&event_handle, &event_service);
                event_handle.emit(events::RESYNC, resync)
            }
        };
    }));

    updater::spawn_background_checks(app.clone(), service.clone());

    state.core_started(service);
    info!("Lightning desktop initialized");
    open_windows(app, launch, cfg.onboarding_completed);
}

/// Start showing windows: whatever was asked for while starting up (a later launch that
/// arrived meanwhile, a tray click), then the ones this launch is for unless they are up.
fn open_windows(app: &AppHandle, launch: &Launch, onboarding_completed: bool) {
    let launch = Launch {
        opened_files: launch.opened_files
            || app
                .state::<DesktopState>()
                .quick_send
                .was_opened_while_starting(),
        ..launch.clone()
    };
    window::start_showing(app);
    for label in launch.windows(onboarding_completed) {
        window::reveal(app, label);
    }
    if launch.sends_files() {
        // The Quick Send webview normally collected the paths when it loaded; this covers a
        // listener that was registered but has not asked yet.
        quick_send::notify(app);
    }
}

/// Startup cannot continue: release the waiting commands with the reason, tell the user, exit.
fn fail(app: &AppHandle, reason: String) {
    let state = app.state::<DesktopState>();
    state.core_failed(reason.clone());
    // A window may already be showing the loading state (slow start).
    for label in window::LABELS {
        if let Some(win) = app.get_webview_window(label) {
            let _ = win.hide();
        }
    }
    let (app, data_dir) = (app.clone(), state.data_dir.clone());
    // The dialog blocks until dismissed, and the caller is either the setup hook (which has to
    // return for the event loop to start) or a runtime worker.
    std::thread::spawn(move || {
        startup::report_fatal(&reason, &data_dir);
        app.exit(1);
    });
}
