use lightning_core::LightningService;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter};
use tauri_plugin_updater::{Update, UpdaterExt};
use tracing::{info, warn};
use url::Url;

pub const DEFAULT_UPDATE_MANIFEST: &str =
    "https://github.com/xuwenbolan/Lightning/releases/latest/download/latest.json";

#[derive(Default)]
pub struct PendingUpdateState {
    pub ready_version: Mutex<Option<String>>,
    pub downloaded_bytes: Mutex<Option<(Update, Vec<u8>)>>,
}

/// Silently check and download an update in the background on the single official release channel.
/// Respects custom endpoint URL, mirror prefix, and proxy configuration.
pub async fn silent_check_and_download(
    app: &AppHandle,
    svc: &Arc<LightningService>,
    pending: &Arc<PendingUpdateState>,
) -> Result<Option<String>, String> {
    let cfg = svc.config().updater;
    let manifest_str = cfg.resolve_manifest_url(DEFAULT_UPDATE_MANIFEST);
    let manifest_url = Url::parse(&manifest_str).map_err(|e| e.to_string())?;

    let mut builder = app
        .updater_builder()
        .endpoints(vec![manifest_url])
        .map_err(|e| e.to_string())?;

    if let Some(ref proxy_str) = cfg.proxy_url {
        if !proxy_str.trim().is_empty() {
            let proxy_url = Url::parse(proxy_str.trim()).map_err(|e| e.to_string())?;
            builder = builder.proxy(proxy_url);
        }
    }

    let updater = builder.build().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| e.to_string())? else {
        return Ok(None);
    };

    let version = update.version.clone();
    info!(%version, "new Lightning release detected; downloading silently in background");

    let bytes = update
        .download(|_, _| {}, || {})
        .await
        .map_err(|e| e.to_string())?;

    *pending.ready_version.lock().unwrap() = Some(version.clone());
    *pending.downloaded_bytes.lock().unwrap() = Some((update, bytes));

    let _ = app.emit("lightning://update-ready", &version);
    Ok(Some(version))
}

/// Install a previously downloaded update ONLY if no active transfer is in progress.
pub fn apply_pending_update_if_idle(
    app: &AppHandle,
    svc: &Arc<LightningService>,
    pending: &Arc<PendingUpdateState>,
    force: bool,
) -> Result<bool, String> {
    if !force && svc.has_active_transfers() {
        warn!("deferring update installation because active transfers are running");
        return Ok(false);
    }

    let taken = pending.downloaded_bytes.lock().unwrap().take();
    if let Some((update, bytes)) = taken {
        update.install(bytes).map_err(|e| e.to_string())?;
        // `restart()` does not emit `RunEvent::Exit`, so close the endpoint here.
        // Sync Tauri commands run on the main thread, outside the async runtime.
        let svc = svc.clone();
        tauri::async_runtime::block_on(async move { svc.shutdown().await });
        app.restart();
    }
    Ok(false)
}
