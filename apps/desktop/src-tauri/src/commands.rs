use crate::appearance::{self, Appearance, Material};
use crate::error::{self, internal, AppError, CmdResult, ErrorCode};
use crate::files::KnownFiles;
use crate::notify::Receipts;
use crate::prefs::{DesktopPrefs, NotificationPrefs, PrefsStore};
use crate::reveal::{self, Opened};
use crate::shortcuts::{self, ShortcutErrors};
use crate::startup::Gate;
use crate::updater::{InstallOutcome, UpdateStatus, Updater};
use crate::views::{self, ConfigView, ShareView, View};
use crate::window::{self, EarlyShows, PopupToggle};
use crate::{events, quick_send, validate, win_context_menu};
use chrono::Utc;
use lightning_core::{
    AppConfig, BridgeStatus, HotkeyConfig, Invite, InviteDetails, IosSetup, LightningService,
    OpenListCheck, PairLink, PhonePairing, ShortcutCredentials, StartupNotice,
};
use lightning_proto::{
    ArchiveEncryption, ClipboardItem, Contact, DevicePlatform, DevicePresence, LinkDescription,
    OutboxItem, PairKind, PairedPeer, ShareMode, TransferProgressEvent, TrustedDevice,
};
use lightning_storage::OpenListConfig;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_autostart::ManagerExt;
use uuid::Uuid;

/// Shell state, managed before the app is built so commands and event handlers can always
/// reach it; the core inside it arrives later (see `startup`).
pub struct DesktopState {
    pub data_dir: PathBuf,
    core: Gate<Arc<LightningService>>,
    pub updater: Updater,
    /// The files recorded transfers and shares name (previews, reveal, open).
    pub files: KnownFiles,
    pub receipts: Receipts,
    /// Settings the shell stores itself.
    pub prefs: PrefsStore,
    /// Held while a config is saved and turned into native state (login item, shortcuts,
    /// theme, material). Async commands run concurrently, and two interleaved saves would
    /// otherwise leave, say, the shortcuts of one config registered next to the other's theme.
    config_lock: tokio::sync::Mutex<()>,
    native: Mutex<NativeState>,
    pub quick_send: quick_send::Inbox,
    pub popup: Mutex<PopupToggle>,
    pub early_shows: EarlyShows,
}

/// What the native side currently has, as last derived from the config.
struct NativeState {
    material: Material,
    appearance: Option<Appearance>,
    shortcut_errors: ShortcutErrors,
    /// The combos `shortcut_errors` is the result for.
    registered: Option<(String, String)>,
    /// The Settings recorder is capturing a combo; nothing is registered meanwhile.
    shortcuts_suspended: bool,
}

/// What `update_config` reports back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigApplied {
    pub material: Material,
    pub shortcut_errors: ShortcutErrors,
    /// Whether an OpenList password is stored after this save. The webview never holds the
    /// password, so this is how Settings learns that one was kept, replaced or dropped.
    pub openlist_has_password: bool,
}

impl DesktopState {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            prefs: PrefsStore::load(&data_dir),
            data_dir,
            core: Gate::new(),
            updater: Updater::default(),
            files: KnownFiles::default(),
            receipts: Receipts::default(),
            config_lock: tokio::sync::Mutex::new(()),
            native: Mutex::new(NativeState {
                material: Material::Solid,
                appearance: None,
                shortcut_errors: ShortcutErrors::default(),
                registered: None,
                shortcuts_suspended: false,
            }),
            quick_send: quick_send::Inbox::default(),
            popup: Mutex::default(),
            early_shows: EarlyShows::default(),
        }
    }

    /// The running core. Waits while it is still starting, so a command issued by a webview
    /// that loaded first is answered late instead of failing.
    pub async fn service(&self) -> CmdResult<Arc<LightningService>> {
        self.core.get().await.map_err(internal)
    }

    /// The core, if it is running.
    pub fn service_if_ready(&self) -> Option<Arc<LightningService>> {
        self.core.ready()
    }

    pub fn startup_failed(&self) -> bool {
        self.core.has_failed()
    }

    pub fn core_started(&self, service: Arc<LightningService>) {
        self.core.open(service);
    }

    pub fn core_failed(&self, reason: String) {
        self.core.fail(reason);
    }

    /// The appearance last applied, for a window that is created later.
    pub fn appearance(&self) -> Option<Appearance> {
        self.native.lock().unwrap().appearance.clone()
    }

    fn applied(&self, config: &AppConfig) -> ConfigApplied {
        let native = self.native.lock().unwrap();
        ConfigApplied {
            material: native.material,
            shortcut_errors: native.shortcut_errors.clone(),
            openlist_has_password: !config.openlist.password.is_empty(),
        }
    }

    /// Take this before saving a config or changing what is derived from it.
    pub async fn lock_config(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.config_lock.lock().await
    }

    /// Bring shortcuts, native labels, theme and material in line with `config`, and tell
    /// every window. The caller holds [`Self::lock_config`]. The `native` lock is never held
    /// across the calls into the plugins: they round-trip through the main thread, which may
    /// itself be waiting for that lock.
    pub fn apply_config(&self, app: &AppHandle, config: &AppConfig) -> ConfigApplied {
        let combos = combos(&config.shortcuts);
        let reregister = {
            let native = self.native.lock().unwrap();
            // Also retry after a failure: the app that owned the combo may be gone by now.
            native.shortcuts_suspended
                || native.registered.as_ref() != Some(&combos)
                || native.shortcut_errors != ShortcutErrors::default()
        };
        if reregister {
            let errors = shortcuts::register(app, &config.shortcuts);
            let mut native = self.native.lock().unwrap();
            native.shortcut_errors = errors;
            native.registered = Some(combos);
            native.shortcuts_suspended = false;
        }

        crate::apply_native_locale(app, &config.locale);

        let wanted = Appearance {
            theme: config.theme.clone(),
            translucent: config.native_vibrancy,
        };
        if self.appearance().as_ref() != Some(&wanted) {
            let material = appearance::apply(app, &wanted);
            let mut native = self.native.lock().unwrap();
            native.material = material;
            native.appearance = Some(wanted);
        }

        let _ = app.emit(events::CONFIG_CHANGED, ());
        self.applied(config)
    }

    /// Unregister the shortcuts while the Settings recorder captures a combo, or register
    /// them again afterwards. The caller holds [`Self::lock_config`].
    fn suspend_shortcuts(&self, app: &AppHandle, suspended: bool) -> ShortcutErrors {
        let hotkeys = self
            .service_if_ready()
            .filter(|_| !suspended)
            .map(|service| service.config().shortcuts);
        let errors = match &hotkeys {
            Some(hotkeys) => shortcuts::register(app, hotkeys),
            None => {
                shortcuts::unregister(app);
                ShortcutErrors::default()
            }
        };
        let mut native = self.native.lock().unwrap();
        native.shortcuts_suspended = suspended;
        native.registered = hotkeys.as_ref().map(combos);
        native.shortcut_errors = errors.clone();
        errors
    }

    /// Register the shortcuts again if the recorder left them suspended (its window was hidden
    /// or lost the focus). Called from window event handlers on the main thread, so the work
    /// is handed to the async runtime instead of waiting for `config_lock` there.
    pub fn resume_shortcuts(&self, app: &AppHandle) {
        if !self.native.lock().unwrap().shortcuts_suspended {
            return;
        }
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let state = app.state::<DesktopState>();
            let _serial = state.lock_config().await;
            // A config save may have resumed them while this task waited for its turn.
            if state.native.lock().unwrap().shortcuts_suspended {
                state.suspend_shortcuts(&app, false);
            }
        });
    }
}

fn combos(hotkeys: &HotkeyConfig) -> (String, String) {
    (hotkeys.clipboard_popup.clone(), hotkeys.quick_send.clone())
}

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

/// The config as Settings sends it back: the core's config plus what the shell stores itself.
#[derive(Debug, Deserialize)]
pub struct ConfigInput {
    #[serde(flatten)]
    core: AppConfig,
    /// Missing when the sender does not know the setting: what is stored stays.
    #[serde(default)]
    notifications: Option<NotificationPrefs>,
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
pub async fn get_app_state(state: State<'_, DesktopState>) -> CmdResult<AppBootstrapState> {
    let service = state.service().await?;
    let bridge_port = service.bridge_port().await;
    let config = service.config();
    let update = state.updater.status();
    let ConfigApplied {
        material,
        shortcut_errors,
        ..
    } = state.applied(&config);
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

/// Save the config and apply it. A shortcut that cannot be registered does not fail the save;
/// it is reported in the result so Settings can show it next to the field.
#[tauri::command]
pub async fn update_config(
    app: AppHandle,
    state: State<'_, DesktopState>,
    config: ConfigInput,
) -> CmdResult<ConfigApplied> {
    let service = state.service().await?;
    let _serial = state.lock_config().await;
    let ConfigInput {
        core: mut config,
        notifications,
    } = config;
    let stored = service.config();
    validate::config(&config, &stored)?;
    // The webview is never given the password, so it sends none back unless the user typed
    // a new one.
    views::keep_stored_password(&mut config.openlist, &stored.openlist);
    // Login item first: if it cannot be changed, the setting is not saved either.
    apply_autostart(&app, config.autostart)?;
    let previous_prefs = state.prefs.get();
    if let Some(notifications) = notifications {
        state
            .prefs
            .set(DesktopPrefs {
                notifications,
                ..previous_prefs
            })
            .map_err(error::core)?;
    }
    if let Err(err) = service.update_config(config.clone()) {
        // One save from the user's point of view: both files change or neither does.
        let _ = state.prefs.set(previous_prefs);
        return Err(error::core(err));
    }
    if config.updater.auto_check_and_download && !stored.updater.auto_check_and_download {
        state.updater.check_soon();
    }
    Ok(state.apply_config(&app, &config))
}

#[tauri::command]
pub async fn complete_onboarding(
    app: AppHandle,
    state: State<'_, DesktopState>,
    payload: OnboardingPayload,
) -> CmdResult<ConfigView> {
    let service = state.service().await?;
    let _serial = state.lock_config().await;
    let device_name = validate::display_name(&payload.device_name)?;
    validate::locale(&payload.locale)?;
    let mut cfg = service.config();
    cfg.device_name = device_name;
    cfg.locale = payload.locale;
    cfg.shortcuts = payload.shortcuts;
    cfg.telemetry.enabled = payload.telemetry_enabled;
    cfg.onboarding_completed = true;
    // A login item that cannot be registered should not block finishing setup.
    cfg.autostart = apply_autostart(&app, payload.autostart).is_ok() && payload.autostart;
    service.update_config(cfg.clone()).map_err(error::core)?;
    state.apply_config(&app, &cfg);
    Ok(ConfigView::new(&cfg, &state.prefs.get()))
}

/// Register or remove the login item (macOS LaunchAgent, Windows Run key) to match the setting.
pub fn apply_autostart(app: &AppHandle, enabled: bool) -> CmdResult<()> {
    let launcher = app.autolaunch();
    if launcher.is_enabled().unwrap_or(false) == enabled {
        return Ok(());
    }
    let result = if enabled {
        launcher.enable()
    } else {
        launcher.disable()
    };
    result.map_err(error::core)
}

/// Stop or resume the global shortcuts while Settings records a new combo: a registered combo
/// never reaches the webview, it triggers its action instead.
#[tauri::command]
pub async fn set_shortcuts_suspended(
    app: AppHandle,
    state: State<'_, DesktopState>,
    suspended: bool,
) -> CmdResult<ShortcutErrors> {
    // Resuming reads the shortcuts from the config, which needs the core.
    state.service().await?;
    let _serial = state.lock_config().await;
    Ok(state.suspend_shortcuts(&app, suspended))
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
        ShareMode::OpenListArchive => {
            service
                .create_openlist_archive(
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
/// the share is active or still being downloaded (`share_active`), and while its OpenList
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

/// Whether the Open dialog can start in `path`: an existing folder. A remembered folder
/// that is gone would otherwise be taken for a file name to fill in. Says nothing else.
#[tauri::command]
pub async fn is_folder(path: String) -> CmdResult<bool> {
    let path = validate::start_folder(&path)?;
    blocking(move || Ok(path.is_dir())).await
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
#[tauri::command]
pub async fn copy_text(state: State<'_, DesktopState>, text: String) -> CmdResult<()> {
    let service = state.service().await?;
    validate::clipboard_text(&text)?;
    if service.copy_for_user(&text) {
        Ok(())
    } else {
        Err(internal("the system clipboard could not be written"))
    }
}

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

#[tauri::command]
pub async fn list_device_presence(
    state: State<'_, DesktopState>,
) -> CmdResult<Vec<DevicePresence>> {
    Ok(state.service().await?.device_presence())
}

#[tauri::command]
pub async fn refresh_device_presence(
    state: State<'_, DesktopState>,
) -> CmdResult<Vec<DevicePresence>> {
    Ok(state.service().await?.refresh_presence().await)
}

/// Test the OpenList settings as typed. An empty password stands for the stored one, under
/// the same condition as when saving: only for the server and user it was saved for.
#[tauri::command]
pub async fn test_openlist(
    state: State<'_, DesktopState>,
    mut config: OpenListConfig,
) -> CmdResult<()> {
    let service = state.service().await?;
    views::keep_stored_password(&mut config, &service.config().openlist);
    service.test_openlist(&config).await.map_err(error::core)
}

#[tauri::command]
pub async fn export_diagnostics(
    state: State<'_, DesktopState>,
    dest_zip: String,
) -> CmdResult<u64> {
    let service = state.service().await?;
    let dest = validate::diagnostics_destination(&dest_zip, &state.data_dir)?;
    // The core writes the zip on the blocking pool.
    service
        .export_diagnostics_async(dest)
        .await
        .map_err(error::core)
}

/// Run blocking work (file system, the system's file manager) off the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CmdResult<T> + Send + 'static,
) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(error::core)?
}

const NO_LOCAL_FILE: &str = "this transfer has no file on this computer";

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

#[tauri::command]
pub async fn register_win11_context_menu(
    state: State<'_, DesktopState>,
    enable: bool,
) -> CmdResult<()> {
    let service = state.service().await?;
    // The same lock as `update_config`, which also writes desktop.json.
    let _serial = state.lock_config().await;
    if enable {
        let lang = crate::i18n::Lang::resolve(&service.config().locale);
        win_context_menu::register_context_menu(crate::i18n::strings(lang).context_menu_send)
            .map_err(internal)?;
    } else {
        win_context_menu::unregister_context_menu().map_err(internal)?;
    }
    // Remembered so that the start-up registration never brings a removed entry back.
    let prefs = state.prefs.get();
    state
        .prefs
        .set(DesktopPrefs {
            explorer_menu_removed: !enable,
            ..prefs
        })
        .map_err(error::core)
}

/// The updater's state. Answers at once, also while the core is still starting.
#[tauri::command]
pub fn get_update_status(state: State<'_, DesktopState>) -> UpdateStatus {
    state.updater.status()
}

/// Check now and download a newer version if there is one. Resolves with the version that is
/// ready to install, or nothing when up to date.
#[tauri::command]
pub async fn check_for_updates(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> CmdResult<Option<String>> {
    let service = state.service().await?;
    // The step that failed, and why, is in `UpdateStatus::last_error` as well.
    state
        .updater
        .check_and_download(&app, &service)
        .await
        .map_err(internal)
}

/// Install the downloaded update and restart; see `Updater::install` for `force`. Answers
/// before the restart happens. An update can only be pending once the core runs, so there is
/// nothing to wait for.
#[tauri::command]
pub fn apply_pending_update(
    app: AppHandle,
    state: State<'_, DesktopState>,
    force: bool,
) -> CmdResult<InstallOutcome> {
    let service = state
        .service_if_ready()
        .ok_or_else(|| internal("Lightning is still starting"))?;
    Ok(state.updater.install(&app, &service, force))
}

/// Take back "install when the transfers have ended".
#[tauri::command]
pub fn cancel_pending_update(app: AppHandle, state: State<'_, DesktopState>) -> UpdateStatus {
    state.updater.cancel_deferred_install(&app);
    state.updater.status()
}

// --- Startup notices, transfers ------------------------------------------------------------

/// What was wrong at startup and was worked around (a damaged config, a reset identity, ...),
/// for the main window to tell the user once.
#[tauri::command]
pub async fn get_startup_notices(state: State<'_, DesktopState>) -> CmdResult<Vec<StartupNotice>> {
    Ok(state.service().await?.startup_notices())
}

/// Stop a running transfer by its task id; `false` when none is running under it any more.
#[tauri::command]
pub async fn cancel_transfer(state: State<'_, DesktopState>, task_id: Uuid) -> CmdResult<bool> {
    Ok(state.service().await?.cancel_transfer(task_id))
}

// --- Invites: adding a device or a person --------------------------------------------------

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

// --- People ----------------------------------------------------------------------------------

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

// --- Direct sends and requests ---------------------------------------------------------------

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

// --- LAN bridge and phones -------------------------------------------------------------------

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

/// Test the OpenList settings as typed and say what they allow (signed links, whether the
/// password travels unencrypted). The password rule is the one of `test_openlist`.
#[tauri::command]
pub async fn check_openlist(
    state: State<'_, DesktopState>,
    mut config: OpenListConfig,
) -> CmdResult<OpenListCheck> {
    let service = state.service().await?;
    views::keep_stored_password(&mut config, &service.config().openlist);
    service.check_openlist(&config).await.map_err(error::core)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_may_send_the_config_back_with_or_without_the_shell_keys() {
        let stored = AppConfig::default();
        let view =
            serde_json::to_value(ConfigView::new(&stored, &DesktopPrefs::default())).unwrap();

        // A frontend that knows the notification switch.
        let mut with_switch = view.clone();
        with_switch["notifications"]["transfer_received"] = false.into();
        let input: ConfigInput = serde_json::from_value(with_switch).unwrap();
        assert_eq!(
            input.notifications,
            Some(NotificationPrefs {
                transfer_received: false
            })
        );
        assert_eq!(input.core.device_id, stored.device_id);
        assert_eq!(input.core.bridge.port, stored.bridge.port);
        assert_eq!(input.core.download_dir, stored.download_dir);

        // One that predates it sends the core's config only.
        let plain = serde_json::to_value(&stored).unwrap();
        let input: ConfigInput = serde_json::from_value(plain).unwrap();
        assert_eq!(input.notifications, None);
        assert_eq!(input.core.device_id, stored.device_id);
    }
}
