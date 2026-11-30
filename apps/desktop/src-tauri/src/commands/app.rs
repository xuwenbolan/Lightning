//! Window and startup commands: the bootstrap state, Quick Send paths, startup notices.

use super::*;

#[derive(Debug, Serialize)]
pub struct AppBootstrapState {
    pub node_id: String,
    pub bridge_port: Option<u16>,
    pub app_version: String,
    pub platform: String,
    pub config: ConfigView,
    /// `update.version` while an update is ready to install. Older than `update` and implied
    /// by it.
    pub pending_update_version: Option<String>,
    pub update: UpdateStatus,
    /// What is behind the webviews right now; the frontend picks its backgrounds from this
    /// rather than from the `native_vibrancy` setting.
    pub material: Material,
    /// Result of the last global-shortcut registration.
    pub shortcut_errors: ShortcutErrors,
}

#[tauri::command]
pub async fn get_app_state(state: State<'_, DesktopState>) -> CmdResult<AppBootstrapState> {
    let service = state.service().await?;
    let bridge_port = service.bridge_port().await;
    let config = service.config();
    let update = state.updater.status();
    let ConfigApplied {
        material,
        shortcut_errors,
    } = state.applied();
    Ok(AppBootstrapState {
        node_id: service.node_id(),
        bridge_port,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        platform: std::env::consts::OS.to_string(),
        config: ConfigView::new(&config, &state.prefs.get()),
        pending_update_version: update.ready_version(),
        update,
        material,
        shortcut_errors,
    })
}

/// Paths waiting for the Quick Send window; taking them empties the queue. Does not wait for
/// the core: the window collects them as soon as it loads.
#[tauri::command]
pub fn take_quick_send_paths(state: State<'_, DesktopState>) -> Vec<String> {
    state.quick_send.take()
}

/// Hide the calling window the way the close button does (see `window::hide`).
#[tauri::command]
pub fn hide_current_window(app: AppHandle, window: WebviewWindow) {
    window::hide(&app, &window);
}

/// What was wrong at startup and was worked around (a damaged config, a reset identity, ...),
/// for the main window to tell the user once.
#[tauri::command]
pub async fn get_startup_notices(state: State<'_, DesktopState>) -> CmdResult<Vec<StartupNotice>> {
    Ok(state.service().await?.startup_notices())
}
