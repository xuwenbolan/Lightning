//! Creating, receiving and ending shares.

use super::*;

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

#[tauri::command]
pub async fn create_share(
    state: State<'_, DesktopState>,
    req: CreateShareRequest,
) -> CmdResult<ShareView> {
    let service = state.service().await?;
    let paths = validate::source_paths(req.paths)?;
    let (mut policy, password) = validate::share_policy(
        req.mode,
        req.ttl_hours,
        req.max_downloads,
        req.burn_after_read,
        req.password,
        Utc::now(),
    )?;
    if let Some(password) = password {
        // Argon2 on the blocking pool, not on an async worker (BC-28).
        policy.password_hash = Some(
            LightningService::hash_share_password(password)
                .await
                .map_err(error::core)?,
        );
    }

    // Hashing and uploading the files is work an update must not cut off.
    let _running = state.updater.operations.begin();
    let share = match req.mode {
        ShareMode::P2pInstant | ShareMode::P2pSeeding => {
            service.create_p2p_share(paths, req.mode, policy).await
        }
        ShareMode::CloudArchive => {
            service
                .create_cloud_archive(
                    paths,
                    req.encryption.unwrap_or(ArchiveEncryption::E2ee),
                    policy,
                )
                .await
        }
    };
    share
        .map(|share| ShareView::new(&share))
        .map_err(error::core)
}

/// Receive into the configured download folder. There is deliberately no way to name another
/// destination from a webview.
#[tauri::command]
pub async fn receive_ticket(
    state: State<'_, DesktopState>,
    ticket: String,
    password: Option<String>,
) -> CmdResult<Vec<String>> {
    let service = state.service().await?;
    validate::ticket(&ticket)?;
    let password = validate::password(password)?;
    let _running = state.updater.operations.begin();
    let files = service
        .receive_ticket(&ticket, password, None)
        .await
        .map_err(error::core)?;
    Ok(files
        .into_iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect())
}

/// What a pasted link is before anything is downloaded: name, size and sender, asked of the
/// sender (no download is counted, no password is wanted). Errors as `receive_ticket` would
/// fail for the same link (`share_expired`, `peer_unreachable`, ...).
#[tauri::command]
pub async fn describe_link(
    state: State<'_, DesktopState>,
    ticket: String,
) -> CmdResult<LinkDescription> {
    let service = state.service().await?;
    validate::ticket(&ticket)?;
    service.describe_link(&ticket).await.map_err(error::core)
}

#[tauri::command]
pub async fn revoke_share(state: State<'_, DesktopState>, share_id: Uuid) -> CmdResult<bool> {
    state
        .service()
        .await?
        .revoke_share(share_id)
        .await
        .map_err(error::core)
}

/// Remove an ended link from the share list (only the record; files stay). Refused while
/// the share is active or still being downloaded (`share_active`), and while its cloud storage
/// copy is still being deleted (`share_cleanup_pending`).
#[tauri::command]
pub async fn delete_share_record(
    state: State<'_, DesktopState>,
    share_id: Uuid,
) -> CmdResult<bool> {
    state
        .service()
        .await?
        .delete_share_record(share_id)
        .await
        .map_err(error::core)
}

/// Remove every ended link that can go from the share list. Answers the ids of the removed
/// records.
#[tauri::command]
pub async fn clear_ended_shares(state: State<'_, DesktopState>) -> CmdResult<Vec<Uuid>> {
    state
        .service()
        .await?
        .clear_ended_shares()
        .await
        .map_err(error::core)
}

#[tauri::command]
pub async fn list_shares(state: State<'_, DesktopState>) -> CmdResult<Vec<ShareView>> {
    let shares = state.service().await?.list_shares().map_err(error::core)?;
    Ok(shares.iter().map(ShareView::new).collect())
}

/// Whether the Open dialog can start in `path`: an existing folder. A remembered folder
/// that is gone would otherwise be taken for a file name to fill in. Says nothing else.
#[tauri::command]
pub async fn is_folder(path: String) -> CmdResult<bool> {
    let path = validate::start_folder(&path)?;
    blocking(move || Ok(path.is_dir())).await
}

/// Select the files a share was created from.
#[tauri::command]
pub async fn reveal_share(state: State<'_, DesktopState>, share_id: Uuid) -> CmdResult<()> {
    let service = state.service().await?;
    let sources = state
        .files
        .share_sources(&service, share_id)
        .ok_or_else(|| AppError::new(ErrorCode::ShareNotFound, "unknown share"))?;
    blocking(move || reveal::reveal_all(sources)).await
}
