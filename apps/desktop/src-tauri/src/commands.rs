use crate::updater::{apply_pending_update_if_idle, silent_check_and_download, PendingUpdateState};
use crate::win_context_menu;
use chrono::{Duration, Utc};
use lightning_core::{AppConfig, HotkeyConfig, LightningService, PairingInfo};
use lightning_proto::{
    ArchiveEncryption, ClipboardItem, DevicePlatform, DevicePresence, OutboxItem, ShareMode,
    SharePolicy, ShareRecord, TransferProgressEvent, TrustedDevice,
};
use lightning_storage::OpenListConfig;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};
use uuid::Uuid;

pub struct DesktopState {
    pub service: Arc<LightningService>,
    pub pending_update: Arc<PendingUpdateState>,
}

#[derive(Debug, Serialize)]
pub struct AppBootstrapState {
    pub node_id: String,
    pub bridge_port: Option<u16>,
    pub app_version: String,
    pub platform: String,
    pub config: AppConfig,
    pub pending_update_version: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateShareRequest {
    pub paths: Vec<String>,
    pub mode: ShareMode,
    pub encryption: Option<ArchiveEncryption>,
    pub password: Option<String>,
    pub ttl_hours: Option<i64>,
    pub max_downloads: Option<u32>,
    pub burn_after_read: bool,
}

#[derive(Debug, Deserialize)]
pub struct OnboardingPayload {
    pub device_name: String,
    pub locale: String,
    pub shortcuts: HotkeyConfig,
    pub telemetry_enabled: bool,
    #[serde(default)]
    pub autostart: bool,
}

#[tauri::command]
pub async fn get_app_state(state: State<'_, DesktopState>) -> Result<AppBootstrapState, String> {
    let bridge_port = state.service.bridge_port().await;
    let pending_update_version = state.pending_update.ready_version.lock().unwrap().clone();
    Ok(AppBootstrapState {
        node_id: state.service.node_id(),
        bridge_port,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        platform: std::env::consts::OS.to_string(),
        config: state.service.config(),
        pending_update_version,
    })
}

#[tauri::command]
pub fn update_config(
    app: AppHandle,
    state: State<'_, DesktopState>,
    config: AppConfig,
) -> Result<(), String> {
    let shortcuts = config.shortcuts.clone();
    let locale = config.locale.clone();
    // Login item first: if it cannot be changed, the setting is not saved either.
    apply_autostart(&app, config.autostart)?;
    state
        .service
        .update_config(config)
        .map_err(|e| e.to_string())?;
    let _ = register_hotkeys(&app, &shortcuts);
    crate::apply_native_locale(&app, &locale);
    Ok(())
}

#[tauri::command]
pub fn complete_onboarding(
    app: AppHandle,
    state: State<'_, DesktopState>,
    payload: OnboardingPayload,
) -> Result<AppConfig, String> {
    let mut cfg = state.service.config();
    cfg.device_name = payload.device_name;
    cfg.locale = payload.locale;
    cfg.shortcuts = payload.shortcuts.clone();
    cfg.telemetry.enabled = payload.telemetry_enabled;
    cfg.onboarding_completed = true;
    // A login item that cannot be registered should not block finishing setup.
    cfg.autostart = apply_autostart(&app, payload.autostart).is_ok() && payload.autostart;
    state
        .service
        .update_config(cfg.clone())
        .map_err(|e| e.to_string())?;
    let _ = register_hotkeys(&app, &payload.shortcuts);
    crate::apply_native_locale(&app, &cfg.locale);
    Ok(cfg)
}

/// Register or remove the login item (macOS LaunchAgent, Windows Run key) to match the setting.
pub fn apply_autostart(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let launcher = app.autolaunch();
    if launcher.is_enabled().unwrap_or(false) == enabled {
        return Ok(());
    }
    let result = if enabled {
        launcher.enable()
    } else {
        launcher.disable()
    };
    result.map_err(|e| e.to_string())
}

pub fn register_hotkeys(app: &AppHandle, hotkeys: &HotkeyConfig) -> Result<(), String> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();

    if let Ok(sc) = hotkeys.clipboard_popup.parse::<Shortcut>() {
        let app_handle = app.clone();
        let _ = gs.on_shortcut(sc, move |_app, _shortcut, _event| {
            if let Some(win) = app_handle.get_webview_window("quick-popup") {
                if win.is_visible().unwrap_or(false) {
                    let _ = win.hide();
                } else {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }
        });
    }

    if let Ok(sc) = hotkeys.quick_send.parse::<Shortcut>() {
        let app_handle = app.clone();
        let _ = gs.on_shortcut(sc, move |_app, _shortcut, _event| {
            if let Some(win) = app_handle.get_webview_window("quick-send") {
                let _ = win.show();
                let _ = win.set_focus();
            }
        });
    }
    Ok(())
}

#[tauri::command]
pub async fn create_share(
    state: State<'_, DesktopState>,
    req: CreateShareRequest,
) -> Result<ShareRecord, String> {
    let paths: Vec<PathBuf> = req.paths.into_iter().map(PathBuf::from).collect();
    let password_hash = match req.password.filter(|p| !p.is_empty()) {
        Some(pw) => Some(lightning_crypto::hash_password(&pw).map_err(|e| e.to_string())?),
        None => None,
    };
    let policy = SharePolicy {
        expires_at: req.ttl_hours.map(|h| Utc::now() + Duration::hours(h)),
        max_downloads: req.max_downloads,
        password_hash,
        burn_after_read: req.burn_after_read,
    };

    match req.mode {
        ShareMode::P2pInstant | ShareMode::P2pSeeding => state
            .service
            .create_p2p_share(paths, req.mode, policy)
            .await
            .map_err(|e| e.to_string()),
        ShareMode::OpenListArchive => state
            .service
            .create_openlist_archive(
                paths,
                req.encryption.unwrap_or(ArchiveEncryption::E2ee),
                policy,
            )
            .await
            .map_err(|e| e.to_string()),
    }
}

#[tauri::command]
pub async fn receive_ticket(
    state: State<'_, DesktopState>,
    ticket: String,
    password: Option<String>,
    dest_dir: Option<String>,
) -> Result<Vec<String>, String> {
    let files = state
        .service
        .receive_ticket(&ticket, password, dest_dir.map(PathBuf::from))
        .await
        .map_err(|e| e.to_string())?;
    Ok(files
        .into_iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect())
}

#[tauri::command]
pub async fn revoke_share(state: State<'_, DesktopState>, share_id: Uuid) -> Result<bool, String> {
    state
        .service
        .revoke_share(share_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_shares(state: State<'_, DesktopState>) -> Result<Vec<ShareRecord>, String> {
    state.service.list_shares().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_transfers(
    state: State<'_, DesktopState>,
) -> Result<Vec<TransferProgressEvent>, String> {
    state.service.list_transfers(100).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_clipboard(state: State<'_, DesktopState>) -> Result<Vec<ClipboardItem>, String> {
    state.service.list_clipboard(100).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn push_local_clipboard(
    state: State<'_, DesktopState>,
    text: String,
) -> Result<Option<ClipboardItem>, String> {
    let _ = lightning_core::write_system_clipboard_text(&text);
    state
        .service
        .share_local_clipboard_text(text)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn set_clipboard_pinned(
    state: State<'_, DesktopState>,
    id: Uuid,
    pinned: bool,
) -> Result<bool, String> {
    state
        .service
        .set_clipboard_pinned(id, pinned)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn delete_clipboard(state: State<'_, DesktopState>, id: Uuid) -> Result<bool, String> {
    state
        .service
        .delete_clipboard(id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn pair_bridge_device(
    state: State<'_, DesktopState>,
    name: String,
    platform: DevicePlatform,
) -> Result<PairingInfo, String> {
    state
        .service
        .pair_bridge_device(name, platform)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn queue_for_phone(
    state: State<'_, DesktopState>,
    device_id: Uuid,
    paths: Vec<String>,
) -> Result<Vec<OutboxItem>, String> {
    state
        .service
        .queue_for_phone(device_id, paths.into_iter().map(PathBuf::from).collect())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_outbox(state: State<'_, DesktopState>) -> Result<Vec<OutboxItem>, String> {
    state.service.list_outbox().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn remove_outbox_item(state: State<'_, DesktopState>, id: Uuid) -> Result<bool, String> {
    state
        .service
        .remove_outbox_item(id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_devices(state: State<'_, DesktopState>) -> Result<Vec<TrustedDevice>, String> {
    state.service.list_devices().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn remove_device(state: State<'_, DesktopState>, id: Uuid) -> Result<bool, String> {
    state.service.remove_device(id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_device_code(state: State<'_, DesktopState>) -> Result<String, String> {
    state.service.device_code().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn pair_desktop(
    state: State<'_, DesktopState>,
    code: String,
) -> Result<TrustedDevice, String> {
    let device = state
        .service
        .pair_desktop(&code)
        .map_err(|e| e.to_string())?;
    state.service.refresh_presence().await;
    Ok(device)
}

#[tauri::command]
pub fn set_device_options(
    state: State<'_, DesktopState>,
    id: Uuid,
    auto_accept_files: bool,
    sync_clipboard: bool,
) -> Result<bool, String> {
    state
        .service
        .set_device_options(id, auto_accept_files, sync_clipboard)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn send_to_device(
    state: State<'_, DesktopState>,
    device_id: Uuid,
    paths: Vec<String>,
) -> Result<ShareRecord, String> {
    state
        .service
        .send_to_device(device_id, paths.into_iter().map(PathBuf::from).collect())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_device_presence(state: State<'_, DesktopState>) -> Vec<DevicePresence> {
    state.service.device_presence()
}

#[tauri::command]
pub async fn refresh_device_presence(
    state: State<'_, DesktopState>,
) -> Result<Vec<DevicePresence>, String> {
    Ok(state.service.refresh_presence().await)
}

#[tauri::command]
pub async fn test_openlist(
    state: State<'_, DesktopState>,
    config: OpenListConfig,
) -> Result<(), String> {
    state
        .service
        .test_openlist(&config)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn export_diagnostics(state: State<'_, DesktopState>, dest_zip: String) -> Result<u64, String> {
    state
        .service
        .export_diagnostics(&PathBuf::from(dest_zip))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn register_win11_context_menu(
    state: State<'_, DesktopState>,
    enable: bool,
) -> Result<(), String> {
    if enable {
        let lang = crate::i18n::Lang::resolve(&state.service.config().locale);
        win_context_menu::register_context_menu(crate::i18n::strings(lang).context_menu_send)
    } else {
        win_context_menu::unregister_context_menu()
    }
}

#[tauri::command]
pub async fn check_for_updates(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> Result<Option<String>, String> {
    silent_check_and_download(&app, &state.service, &state.pending_update).await
}

#[tauri::command]
pub fn apply_pending_update(
    app: AppHandle,
    state: State<'_, DesktopState>,
    force: bool,
) -> Result<bool, String> {
    apply_pending_update_if_idle(&app, &state.service, &state.pending_update, force)
}
