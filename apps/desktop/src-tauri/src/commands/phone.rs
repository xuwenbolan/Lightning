//! The LAN bridge, phone pairing and the phone outbox.

use super::*;

#[tauri::command]
pub async fn queue_for_phone(
    state: State<'_, DesktopState>,
    device_id: Uuid,
    paths: Vec<String>,
) -> CmdResult<Vec<OutboxItem>> {
    let service = state.service().await?;
    let paths = validate::source_paths(paths)?;
    let _running = state.updater.operations.begin();
    service
        .queue_for_phone(device_id, paths)
        .await
        .map_err(error::core)
}

#[tauri::command]
pub async fn list_outbox(state: State<'_, DesktopState>) -> CmdResult<Vec<OutboxItem>> {
    state.service().await?.list_outbox().map_err(error::core)
}

#[tauri::command]
pub async fn remove_outbox_item(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<bool> {
    state
        .service()
        .await?
        .remove_outbox_item(id)
        .map_err(error::core)
}

#[tauri::command]
pub async fn get_bridge_status(state: State<'_, DesktopState>) -> CmdResult<BridgeStatus> {
    Ok(state.service().await?.bridge_status())
}

/// Start the LAN bridge again with the current settings (after a failure).
#[tauri::command]
pub async fn restart_bridge(state: State<'_, DesktopState>) -> CmdResult<BridgeStatus> {
    Ok(state.service().await?.restart_bridge().await)
}

/// Show a one-time pairing code for a new phone (about ten minutes). The phone exists only
/// once it claims the code; the `phone_pairing` event says how the code ended.
#[tauri::command]
pub async fn start_phone_pairing(
    state: State<'_, DesktopState>,
    name: String,
    platform: DevicePlatform,
) -> CmdResult<PhonePairing> {
    let service = state.service().await?;
    let name = validate::optional_name(&name)?;
    let platform = validate::bridge_platform(platform)?;
    service
        .start_phone_pairing(name, platform)
        .await
        .map_err(error::core)
}

/// A new pairing code for a phone that is already paired (its page no longer reaches this
/// desktop): claiming it keeps the same device.
#[tauri::command]
pub async fn relink_phone(
    state: State<'_, DesktopState>,
    device_id: Uuid,
) -> CmdResult<PhonePairing> {
    state
        .service()
        .await?
        .relink_phone(device_id)
        .await
        .map_err(error::core)
}

/// Withdraw a pairing code that is still on screen.
#[tauri::command]
pub async fn cancel_phone_pairing(
    state: State<'_, DesktopState>,
    pairing_id: Uuid,
) -> CmdResult<bool> {
    Ok(state
        .service()
        .await?
        .cancel_phone_pairing(pairing_id)
        .await)
}

/// Credentials for an iOS Shortcut, shown once. The phone exists from now on.
#[tauri::command]
pub async fn create_shortcut_credentials(
    app: AppHandle,
    state: State<'_, DesktopState>,
    name: String,
) -> CmdResult<ShortcutCredentials> {
    let service = state.service().await?;
    let name = validate::optional_name(&name)?;
    let credentials = service
        .create_shortcut_credentials(name)
        .await
        .map_err(error::core)?;
    events::devices_changed(&app);
    Ok(credentials)
}

/// Open the iPhone setup guide: one-time download links for the profile (the bridge's
/// root CA and a Home Screen icon) and the pre-made Shortcuts. Keeps the bridge listening
/// until it is closed or runs out.
#[tauri::command]
pub async fn start_ios_setup(state: State<'_, DesktopState>) -> CmdResult<IosSetup> {
    state
        .service()
        .await?
        .start_ios_setup()
        .await
        .map_err(error::core)
}

/// Close the iPhone setup guide: its links stop working.
#[tauri::command]
pub async fn cancel_ios_setup(state: State<'_, DesktopState>, setup_id: Uuid) -> CmdResult<bool> {
    Ok(state.service().await?.cancel_ios_setup(setup_id).await)
}

/// Links to the phone page without any secret in them ("open on phone").
#[tauri::command]
pub async fn phone_page_links(state: State<'_, DesktopState>) -> CmdResult<Vec<PairLink>> {
    state
        .service()
        .await?
        .phone_page_links()
        .await
        .map_err(error::core)
}

/// Remove every queued phone file that has been downloaded at least once.
#[tauri::command]
pub async fn clear_downloaded_outbox(state: State<'_, DesktopState>) -> CmdResult<usize> {
    state
        .service()
        .await?
        .clear_downloaded_outbox()
        .map_err(error::core)
}
