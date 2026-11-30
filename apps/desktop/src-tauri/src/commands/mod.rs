use crate::appearance::{self, Appearance, Material};
use crate::error::{self, internal, AppError, CmdResult, ErrorCode};
use crate::files::KnownFiles;
use crate::notify::Receipts;
use crate::prefs::{DesktopPrefs, NotificationPrefs, PrefsStore};
use crate::reveal::{self, Opened};
use crate::shortcuts::{self, ShortcutErrors};
use crate::startup::Gate;
use crate::updater::{InstallOutcome, UpdateStatus, Updater};
use crate::views::{ConfigView, ShareView, View};
use crate::window::{self, EarlyShows, PopupToggle};
use crate::{events, quick_send, validate, win_context_menu};
use chrono::Utc;
use lightning_core::{
    AppConfig, BridgeStatus, ConnectionTest, HotkeyConfig, Invite, InviteDetails, IosSetup,
    LightningService, NetworkStatus, PairLink, PhonePairing, ProxyCredentials, RelayTokenState,
    ShortcutCredentials, StartupNotice, StorageBackendConfig, StorageCheck, StorageSettings,
};
use lightning_proto::{
    ArchiveEncryption, ClipboardItem, Contact, ContactPresence, DevicePlatform, DevicePresence,
    LinkDescription, OutboxItem, PairKind, PairedPeer, ShareMode, TransferProgressEvent,
    TrustedDevice,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_autostart::ManagerExt;
use uuid::Uuid;

mod app;
mod clipboard;
mod network;
mod offers;
mod people;
mod phone;
mod settings;
mod shares;
mod storage;
mod transfers;

pub use app::*;
pub use clipboard::*;
pub use network::*;
pub use offers::*;
pub use people::*;
pub use phone::*;
pub use settings::*;
pub use shares::*;
pub use storage::*;
pub use transfers::*;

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

    fn applied(&self) -> ConfigApplied {
        let native = self.native.lock().unwrap();
        ConfigApplied {
            material: native.material,
            shortcut_errors: native.shortcut_errors.clone(),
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
        self.applied()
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

/// Run blocking work (file system, the system's file manager) off the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CmdResult<T> + Send + 'static,
) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(error::core)?
}

const NO_LOCAL_FILE: &str = "this transfer has no file on this computer";
