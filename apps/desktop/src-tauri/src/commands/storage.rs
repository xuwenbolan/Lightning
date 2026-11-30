//! Storage backends.

use super::*;

/// The storage backends for Settings, and where their passwords are kept. Never a password:
/// `has_password` says whether one is stored.
#[tauri::command]
pub async fn get_storage_settings(state: State<'_, DesktopState>) -> CmdResult<StorageSettings> {
    let service = state.service().await?;
    service.storage_settings().await.map_err(error::core)
}

/// Add (nil id) or change a storage backend. `password` is stored in the secret store when
/// given; without one the stored password is kept only while the backend still reaches the
/// same servers as the same user, and dropped otherwise.
#[tauri::command]
pub async fn save_storage_backend(
    state: State<'_, DesktopState>,
    backend: StorageBackendConfig,
    password: Option<String>,
    make_default: bool,
) -> CmdResult<StorageSettings> {
    let service = state.service().await?;
    let _serial = state.lock_config().await;
    service
        .save_storage_backend(backend, password, make_default)
        .await
        .map_err(error::core)
}

/// Remove a storage backend and its password.
#[tauri::command]
pub async fn delete_storage_backend(
    state: State<'_, DesktopState>,
    id: Uuid,
) -> CmdResult<StorageSettings> {
    let service = state.service().await?;
    let _serial = state.lock_config().await;
    service
        .delete_storage_backend(id)
        .await
        .map_err(error::core)
}

/// Store a new password for a backend; an empty one forgets the stored one.
#[tauri::command]
pub async fn set_storage_password(
    state: State<'_, DesktopState>,
    id: Uuid,
    password: String,
) -> CmdResult<StorageSettings> {
    let service = state.service().await?;
    service
        .set_storage_password(id, password)
        .await
        .map_err(error::core)
}

/// Test backend settings as typed and say what they allow (signed links, whether the
/// password travels unencrypted). Without a password the stored one is used, under the rule
/// of `save_storage_backend`.
#[tauri::command]
pub async fn test_storage(
    state: State<'_, DesktopState>,
    backend: StorageBackendConfig,
    password: Option<String>,
) -> CmdResult<StorageCheck> {
    let service = state.service().await?;
    service
        .test_storage(backend, password)
        .await
        .map_err(error::core)
}
