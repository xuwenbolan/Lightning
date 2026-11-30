//! Activity: transfers, their files, cancelling.

use super::*;

#[tauri::command]
pub async fn list_transfers(
    state: State<'_, DesktopState>,
) -> CmdResult<Vec<TransferProgressEvent>> {
    state
        .service()
        .await?
        .list_transfers(100)
        .map_err(error::core)
}

/// Remove an ended transfer from Activity. The file it received or sent is not touched. A
/// transfer that is still running is refused (`transfer_running`).
#[tauri::command]
pub async fn delete_transfer(state: State<'_, DesktopState>, task_id: Uuid) -> CmdResult<bool> {
    state
        .service()
        .await?
        .delete_transfer(task_id)
        .map_err(error::core)
}

/// Remove every ended transfer from Activity (files stay). Answers the task ids of the
/// records that were removed.
#[tauri::command]
pub async fn clear_finished_transfers(state: State<'_, DesktopState>) -> CmdResult<Vec<Uuid>> {
    state
        .service()
        .await?
        .clear_finished_transfers()
        .map_err(error::core)
}

/// Select the file of a transfer in Finder / Explorer. The webview names the transfer; the
/// path comes from its record.
#[tauri::command]
pub async fn reveal_transfer(state: State<'_, DesktopState>, task_id: Uuid) -> CmdResult<()> {
    let service = state.service().await?;
    let path = state
        .files
        .transfer_path(&service, task_id)
        .ok_or_else(|| AppError::new(ErrorCode::FileNotFound, NO_LOCAL_FILE))?;
    blocking(move || reveal::reveal(path)).await
}

/// Open the file of a transfer with its default application, or reveal it when its type is
/// not one that is opened on a click (see `reveal`).
#[tauri::command]
pub async fn open_transfer(state: State<'_, DesktopState>, task_id: Uuid) -> CmdResult<Opened> {
    let service = state.service().await?;
    let path = state
        .files
        .transfer_path(&service, task_id)
        .ok_or_else(|| AppError::new(ErrorCode::FileNotFound, NO_LOCAL_FILE))?;
    blocking(move || reveal::open(path)).await
}

/// Stop a running transfer by its task id; `false` when none is running under it any more.
#[tauri::command]
pub async fn cancel_transfer(state: State<'_, DesktopState>, task_id: Uuid) -> CmdResult<bool> {
    Ok(state.service().await?.cancel_transfer(task_id))
}
