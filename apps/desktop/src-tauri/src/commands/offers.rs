//! Direct sends to devices and people, and requests from others.

use super::*;

/// Send files to one of the user's desktops. Resolves once the send is recorded (and
/// offered, if the device is reachable); `OutgoingOffer.state` says where it stands, and
/// `offers_updated` events follow it from there.
#[tauri::command]
pub async fn send_to_device(
    state: State<'_, DesktopState>,
    device_id: Uuid,
    paths: Vec<String>,
) -> CmdResult<View> {
    let service = state.service().await?;
    let paths = validate::source_paths(paths)?;
    let _running = state.updater.operations.begin();
    service
        .send_to_device(device_id, paths)
        .await
        .map(|offer| View::new(&offer))
        .map_err(error::core)
}

/// Send files to a person: they get a request and choose.
#[tauri::command]
pub async fn send_to_contact(
    state: State<'_, DesktopState>,
    contact_id: Uuid,
    paths: Vec<String>,
) -> CmdResult<View> {
    let service = state.service().await?;
    let paths = validate::source_paths(paths)?;
    let _running = state.updater.operations.begin();
    service
        .send_to_contact(contact_id, paths)
        .await
        .map(|offer| View::new(&offer))
        .map_err(error::core)
}

/// This device's sends (`OutgoingOffer[]`).
#[tauri::command]
pub async fn list_outgoing_offers(state: State<'_, DesktopState>) -> CmdResult<View> {
    let offers = state
        .service()
        .await?
        .list_outgoing_offers()
        .map_err(error::core)?;
    Ok(View::new(&offers))
}

/// Requests others made to this device (`IncomingOffer[]`, without their links).
#[tauri::command]
pub async fn list_incoming_offers(state: State<'_, DesktopState>) -> CmdResult<View> {
    let offers = state
        .service()
        .await?
        .list_incoming_offers()
        .map_err(error::core)?;
    Ok(View::new(&offers))
}

/// Withdraw a send.
#[tauri::command]
pub async fn cancel_offer(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<View> {
    let offer = state
        .service()
        .await?
        .cancel_offer(id)
        .await
        .map_err(error::core)?;
    Ok(View::new(&offer))
}

/// Turn a send that is not getting through into a link to pass on some other way.
#[tauri::command]
pub async fn copy_link_instead(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<ShareView> {
    let share = state
        .service()
        .await?
        .copy_link_instead(id)
        .await
        .map_err(error::core)?;
    Ok(ShareView::new(&share))
}

/// Say yes to a request: it is downloaded into the download folder in the background.
#[tauri::command]
pub async fn accept_offer(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<View> {
    let offer = state
        .service()
        .await?
        .accept_offer(id)
        .map_err(error::core)?;
    Ok(View::new(&offer))
}

/// Put a request aside; it can still be accepted until it expires.
#[tauri::command]
pub async fn ignore_offer(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<View> {
    let offer = state
        .service()
        .await?
        .ignore_offer(id)
        .map_err(error::core)?;
    Ok(View::new(&offer))
}

/// Block whoever sent a request.
#[tauri::command]
pub async fn block_offer_sender(state: State<'_, DesktopState>, id: Uuid) -> CmdResult<Contact> {
    state
        .service()
        .await?
        .block_offer_sender(id)
        .map_err(error::core)
}

/// Bring the main window up from a quick window (the tray popup's request strip, Quick Send's
/// "Open Lightning"). With `offer_id`, that request is brought into the request bar and
/// focused, as a click on its notification does; nothing is accepted from here.
#[tauri::command]
pub fn show_main_window(app: AppHandle, offer_id: Option<Uuid>) {
    match offer_id {
        Some(id) => crate::notify::open_request(&app, Some(id)),
        None => window::show(&app, window::MAIN),
    }
}
