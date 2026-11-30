//! Devices, People, presence and invites.

use super::*;

#[tauri::command]
pub async fn list_devices(state: State<'_, DesktopState>) -> CmdResult<Vec<TrustedDevice>> {
    state.service().await?.list_devices().map_err(error::core)
}

#[tauri::command]
pub async fn remove_device(
    app: AppHandle,
    state: State<'_, DesktopState>,
    id: Uuid,
) -> CmdResult<bool> {
    let service = state.service().await?;
    let removed = service.remove_device(id).map_err(error::core)?;
    events::devices_changed(&app);
    // The LAN bridge only listens while a phone is paired.
    service.stop_bridge_if_unused().await;
    Ok(removed)
}

/// Change a device's options; resolves with the device as it is now stored.
#[tauri::command]
pub async fn update_device_options(
    app: AppHandle,
    state: State<'_, DesktopState>,
    id: Uuid,
    auto_accept_files: bool,
    sync_clipboard: bool,
) -> CmdResult<TrustedDevice> {
    let device = state
        .service()
        .await?
        .update_device_options(id, auto_accept_files, sync_clipboard)
        .map_err(error::core)?;
    events::devices_changed(&app);
    Ok(device)
}

#[tauri::command]
pub async fn list_device_presence(
    state: State<'_, DesktopState>,
) -> CmdResult<Vec<DevicePresence>> {
    Ok(state.service().await?.device_presence())
}

/// The People last measured online or offline (`AppEvent::ContactPresence` brings changes);
/// a person never measured yet has no entry.
#[tauri::command]
pub async fn list_contact_presence(
    state: State<'_, DesktopState>,
) -> CmdResult<Vec<ContactPresence>> {
    Ok(state.service().await?.contact_presence())
}

#[tauri::command]
pub async fn refresh_device_presence(
    state: State<'_, DesktopState>,
) -> CmdResult<Vec<DevicePresence>> {
    Ok(state.service().await?.refresh_presence().await)
}

/// An invite for another device of the user's (`device`) or for another person (`person`):
/// one use, ten minutes, while this app runs.
#[tauri::command]
pub async fn create_invite(state: State<'_, DesktopState>, kind: PairKind) -> CmdResult<Invite> {
    state
        .service()
        .await?
        .create_invite(kind)
        .map_err(error::core)
}

/// Withdraw an invite that is still being shown; `false` when it was used or gone already.
#[tauri::command]
pub async fn cancel_invite(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<bool> {
    Ok(state.service().await?.cancel_invite(id))
}

/// What a pasted invite says, for the confirmation before it is used.
#[tauri::command]
pub async fn inspect_invite(
    state: State<'_, DesktopState>,
    uri: String,
) -> CmdResult<InviteDetails> {
    let service = state.service().await?;
    validate::invite_code(&uri)?;
    service.inspect_invite(&uri).map_err(error::core)
}

/// Use a pasted invite: the inviter is asked and, on its yes, stored here as a device or a
/// person.
#[tauri::command]
pub async fn accept_invite(
    app: AppHandle,
    state: State<'_, DesktopState>,
    uri: String,
) -> CmdResult<PairedPeer> {
    let service = state.service().await?;
    validate::invite_code(&uri)?;
    let peer = service.accept_invite(&uri).await.map_err(error::core)?;
    if let PairedPeer::Device(_) = peer {
        events::devices_changed(&app);
        // So the new device shows as online straight away.
        service.refresh_presence().await;
    }
    Ok(peer)
}

#[tauri::command]
pub async fn list_contacts(state: State<'_, DesktopState>) -> CmdResult<Vec<Contact>> {
    state.service().await?.list_contacts().map_err(error::core)
}

/// Make a suggested contact one of the user's People.
#[tauri::command]
pub async fn add_contact(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<Contact> {
    state.service().await?.add_contact(id).map_err(error::core)
}

#[tauri::command]
pub async fn rename_contact(
    state: State<'_, DesktopState>,
    id: Uuid,
    name: String,
) -> CmdResult<Contact> {
    let service = state.service().await?;
    let name = validate::display_name(&name)?;
    service.rename_contact(id, &name).map_err(error::core)
}

#[tauri::command]
pub async fn set_contact_auto_accept(
    state: State<'_, DesktopState>,
    id: Uuid,
    auto_accept: bool,
) -> CmdResult<Contact> {
    state
        .service()
        .await?
        .set_contact_auto_accept(id, auto_accept)
        .map_err(error::core)
}

#[tauri::command]
pub async fn block_contact(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<Contact> {
    state
        .service()
        .await?
        .block_contact(id)
        .map_err(error::core)
}

#[tauri::command]
pub async fn remove_contact(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<bool> {
    state
        .service()
        .await?
        .remove_contact(id)
        .map_err(error::core)
}
