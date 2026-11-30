//! Clipboard history and copying for the user.

use super::*;

/// The whole clipboard history: every pinned entry plus as many of the others as the history
/// setting keeps.
#[tauri::command]
pub async fn list_clipboard(state: State<'_, DesktopState>) -> CmdResult<Vec<ClipboardItem>> {
    state
        .service()
        .await?
        .clipboard_history()
        .map_err(error::core)
}

#[tauri::command]
pub async fn push_local_clipboard(
    state: State<'_, DesktopState>,
    text: String,
) -> CmdResult<Option<ClipboardItem>> {
    let service = state.service().await?;
    validate::clipboard_text(&text)?;
    let _ = lightning_core::write_system_clipboard_text(&text);
    service
        .share_local_clipboard_text(text)
        .await
        .map_err(error::core)
}

#[tauri::command]
pub async fn set_clipboard_pinned(
    app: AppHandle,
    state: State<'_, DesktopState>,
    id: Uuid,
    pinned: bool,
) -> CmdResult<bool> {
    let changed = state
        .service()
        .await?
        .set_clipboard_pinned(id, pinned)
        .map_err(error::core)?;
    events::clipboard_changed(&app);
    Ok(changed)
}

#[tauri::command]
pub async fn delete_clipboard(
    app: AppHandle,
    state: State<'_, DesktopState>,
    id: Uuid,
) -> CmdResult<bool> {
    let deleted = state
        .service()
        .await?
        .delete_clipboard(id)
        .map_err(error::core)?;
    events::clipboard_changed(&app);
    Ok(deleted)
}

/// Delete every clipboard history entry that is not pinned. The system clipboard is not
/// touched. Answers the ids of the deleted entries.
#[tauri::command]
pub async fn clear_clipboard_history(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> CmdResult<Vec<Uuid>> {
    let cleared = state
        .service()
        .await?
        .clear_clipboard_history()
        .map_err(error::core)?;
    events::clipboard_changed(&app);
    Ok(cleared)
}

/// Put text on the system clipboard for the user (a link, a key) without recording it in the
/// history or syncing it. Works without a focused document or a live user gesture, which
/// `navigator.clipboard` needs and which are gone after a long `create_share`.
///
/// `kind` (`validate::copy_kind`): absent or `private` for everything but `own_share_link`,
/// a link to one of this device's own shares, which also goes to the clipboards of the
/// user's other desktops (never to any history) if the core finds it really is one.
#[tauri::command]
pub async fn copy_text(
    state: State<'_, DesktopState>,
    text: String,
    kind: Option<String>,
) -> CmdResult<()> {
    let service = state.service().await?;
    validate::clipboard_text(&text)?;
    let kind = validate::copy_kind(kind.as_deref())?;
    if service.copy_for_user_as(&text, kind) {
        Ok(())
    } else {
        Err(internal("the system clipboard could not be written"))
    }
}
