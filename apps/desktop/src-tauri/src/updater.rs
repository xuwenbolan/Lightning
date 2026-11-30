//! In-app updates: check, download in the background, install when the user says so.
//!
//! The state is one [`UpdateStatus`] that the frontend can read at any time and that is sent
//! to every window whenever it changes. A downloaded package is installed by
//! [`Updater::install`] (the "Restart to Update" button), which waits for running transfers
//! unless forced, or on the way out when the user quits from the tray menu.
//!
//! What may be installed is decided by the updater plugin alone: the package must be signed
//! with the key in `tauri.conf.json` and signed *as* the version the manifest announces
//! (`requireSignedVersion`), and that version must be newer than the running one. The
//! manifest address is a user setting (mirror, custom endpoint), so nothing it says is
//! trusted beyond that. A build whose key is still the placeholder never checks at all.

use crate::{commands::DesktopState, events, startup, window};
use base64::Engine;
use chrono::{DateTime, Utc};
use lightning_core::{LightningService, UpdaterConfig};
use serde::Serialize;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};
use tracing::{error, info, warn};
use url::Url;

pub const DEFAULT_UPDATE_MANIFEST: &str =
    "https://github.com/xuwenbolan/Lightning/releases/latest/download/latest.json";

/// Update packages are published for these systems only (`bundle.targets` in tauri.conf.json).
const PLATFORM_HAS_UPDATES: bool = cfg!(any(target_os = "macos", target_os = "windows"));

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 3600);
/// The manifest is a small JSON file; an endpoint that takes longer is treated as down.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// No data for this long ends a download. A total time limit would cut off slow links.
const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(60);
const PROGRESS_EVENT_INTERVAL: Duration = Duration::from_millis(250);
/// How often a deferred install looks whether the transfers have ended.
const IDLE_POLL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// This build cannot update itself; nothing is ever checked or downloaded.
    Unavailable,
    Idle,
    Checking,
    Downloading,
    /// Downloaded and verified, waiting to be installed.
    Ready,
    Installing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    /// The public key in tauri.conf.json is missing or still the placeholder.
    NotConfigured,
    /// No update packages are published for this operating system.
    UnsupportedPlatform,
    /// Running under `tauri dev`: there is no installed app to replace.
    DevBuild,
}

impl UnavailableReason {
    fn message(self) -> &'static str {
        match self {
            Self::NotConfigured => "updates are not available: this build has no update key",
            Self::UnsupportedPlatform => {
                "updates are not available: no packages are published for this system"
            }
            Self::DevBuild => "updates are not available in a development build",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// An updater setting (address, mirror, proxy) is unusable.
    Settings,
    Check,
    Download,
    Install,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateError {
    pub kind: ErrorKind,
    /// English, for a details view and the log.
    pub message: String,
}

impl UpdateError {
    fn new(kind: ErrorKind, message: impl std::fmt::Display) -> Self {
        Self {
            kind,
            message: message.to_string(),
        }
    }
}

/// Everything the frontend knows about updates. Mirrored by hand in `lib/tauri/types.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateStatus {
    pub phase: Phase,
    pub unavailable_reason: Option<UnavailableReason>,
    /// The update being downloaded, ready or installing.
    pub version: Option<String>,
    pub notes: Option<String>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    /// Ready, and to be installed as soon as no transfer is running.
    pub install_deferred: bool,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_error: Option<UpdateError>,
}

impl Default for UpdateStatus {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            unavailable_reason: None,
            version: None,
            notes: None,
            downloaded_bytes: 0,
            total_bytes: None,
            install_deferred: false,
            last_checked_at: None,
            last_error: None,
        }
    }
}

impl UpdateStatus {
    /// The version that can be installed right now.
    pub fn ready_version(&self) -> Option<String> {
        (self.phase == Phase::Ready)
            .then(|| self.version.clone())
            .flatten()
    }

    fn show_ready(&mut self, version: &str, notes: Option<String>) {
        self.phase = Phase::Ready;
        self.version = Some(version.to_string());
        self.notes = notes;
        self.downloaded_bytes = 0;
        self.total_bytes = None;
    }

    fn show_nothing(&mut self) {
        self.phase = Phase::Idle;
        self.version = None;
        self.notes = None;
        self.downloaded_bytes = 0;
        self.total_bytes = None;
        self.install_deferred = false;
    }
}

/// What asking for an install led to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallOutcome {
    /// Started; the process restarts within seconds.
    Installing,
    /// Transfers are running; it starts by itself when they have ended.
    Deferred,
    NothingPending,
}

/// A package that passed the plugin's signature check, held in memory until it is installed.
struct Downloaded {
    update: Update,
    bytes: Vec<u8>,
}

/// Counts commands that are still working on a transfer (hashing files for a share, a
/// receive in flight), which the core's own transfer counter does not all cover.
#[derive(Default)]
pub struct Operations(AtomicUsize);

impl Operations {
    pub fn begin(&self) -> OperationGuard<'_> {
        self.0.fetch_add(1, Ordering::SeqCst);
        OperationGuard(&self.0)
    }

    fn any(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }
}

/// Ends the operation when dropped, also when the command fails or is cancelled.
pub struct OperationGuard<'a>(&'a AtomicUsize);

impl Drop for OperationGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
pub struct Updater {
    /// Lock order: `status` before `downloaded`.
    status: Mutex<UpdateStatus>,
    downloaded: Mutex<Option<Downloaded>>,
    /// One check or download at a time, whoever asked for it.
    checking: tokio::sync::Mutex<()>,
    /// Ends the wait of the background loop early.
    check_now: tokio::sync::Notify,
    pub operations: Operations,
}

/// Set by the hook the Windows installer path runs before it ends the process: from then on
/// the core is shut down, whatever happens next.
static CORE_SHUT_DOWN_FOR_INSTALLER: AtomicBool = AtomicBool::new(false);

impl Updater {
    pub fn status(&self) -> UpdateStatus {
        self.status.lock().unwrap().clone()
    }

    /// Decide whether this build can update itself. Called once, before anything else here.
    pub fn init(&self, app: &AppHandle) {
        let reason = unavailable_reason(
            configured_public_key(app).as_deref(),
            PLATFORM_HAS_UPDATES,
            tauri::is_dev(),
        );
        if let Some(reason) = reason {
            info!(?reason, "the in-app updater is disabled");
            self.change(app, |status| {
                status.phase = Phase::Unavailable;
                status.unavailable_reason = Some(reason);
            });
        }
    }

    /// The manifest address a connection test should reach: `None` when this build does
    /// not update itself.
    pub fn manifest_to_test(&self, settings: &UpdaterConfig) -> Option<String> {
        if self.unavailable().is_some() {
            return None;
        }
        Some(settings.resolve_manifest_url(DEFAULT_UPDATE_MANIFEST))
    }

    fn unavailable(&self) -> Option<UnavailableReason> {
        self.status.lock().unwrap().unavailable_reason
    }

    /// Change the status and tell every window, in the order the changes were made.
    fn change(&self, app: &AppHandle, change: impl FnOnce(&mut UpdateStatus)) {
        let mut status = self.status.lock().unwrap();
        let before = status.clone();
        change(&mut status);
        if *status != before {
            let _ = app.emit(events::UPDATE_STATUS, &*status);
        }
    }

    /// The "download updates automatically" switch was turned on: do not wait for the timer.
    pub fn check_soon(&self) {
        self.check_now.notify_one();
    }

    /// Check the endpoint and download a newer version if there is one.
    ///
    /// Returns the version that is ready to install, `None` when up to date.
    pub async fn check_and_download(
        &self,
        app: &AppHandle,
        service: &Arc<LightningService>,
    ) -> Result<Option<String>, String> {
        if let Some(reason) = self.unavailable() {
            return Err(reason.message().into());
        }
        let _one_at_a_time = self.checking.lock().await;

        let status = self.status();
        if status.phase == Phase::Installing {
            return Ok(status.version);
        }
        // The user has asked for this version to be installed once the transfers end. A
        // newer one found now would take its place unannounced, and the wait for the install
        // ends as soon as the phase leaves "ready".
        if status.install_deferred {
            return Ok(status.ready_version());
        }
        // A version that is already downloaded stays on offer while the endpoint is asked
        // again; only a fresh start shows "checking".
        let held = status.ready_version();
        self.change(app, |status| {
            if status.phase == Phase::Idle {
                status.phase = Phase::Checking;
            }
        });

        let settings = service.config().updater;
        let found = match self.check(app, service, &settings).await {
            Ok(found) => found,
            Err(err) => return Err(self.failed(app, err)),
        };
        self.change(app, |status| {
            status.last_checked_at = Some(Utc::now());
            status.last_error = None;
        });

        let Some(mut update) = found else {
            // Nothing newer than the running version. That also withdraws a version that was
            // downloaded earlier: the publisher no longer offers it.
            self.change(app, |status| {
                if matches!(status.phase, Phase::Checking | Phase::Ready) {
                    self.downloaded.lock().unwrap().take();
                    status.show_nothing();
                }
            });
            return Ok(None);
        };

        let version = update.version.clone();
        if held.as_deref() == Some(version.as_str()) {
            return Ok(held);
        }

        info!(%version, "downloading a new Lightning release");
        update.download_url = mirrored_download_url(&settings, &update.download_url);
        // The plugin copies the check's timeout into the update and applies it to the whole
        // download request, body included: on a slow link (or a busy mirror) every package
        // would fail after `CHECK_TIMEOUT`. A download is ended by the stall watchdog instead.
        update.timeout = None;
        self.change(app, |status| {
            if status.phase != Phase::Installing {
                status.phase = Phase::Downloading;
                status.version = Some(version.clone());
                status.notes = update.body.clone();
                status.downloaded_bytes = 0;
                status.total_bytes = None;
            }
        });
        let bytes = match self.download(app, &update).await {
            Ok(bytes) => bytes,
            Err(err) => return Err(self.failed(app, err)),
        };

        let mut status = self.status.lock().unwrap();
        if status.phase == Phase::Installing {
            // The older package is being installed; the next launch finds this one again.
            return Ok(None);
        }
        let notes = update.body.clone();
        *self.downloaded.lock().unwrap() = Some(Downloaded { update, bytes });
        status.show_ready(&version, notes);
        status.last_error = None;
        let _ = app.emit(events::UPDATE_STATUS, &*status);
        let _ = app.emit(events::UPDATE_READY, &version);
        Ok(Some(version))
    }

    /// Record a failed check or download, and fall back to what was on offer before it.
    fn failed(&self, app: &AppHandle, err: UpdateError) -> String {
        warn!(kind = ?err.kind, message = %err.message, "update check failed");
        let message = err.message.clone();
        self.change(app, |status| {
            if status.phase != Phase::Installing {
                let held = self
                    .downloaded
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|held| (held.update.version.clone(), held.update.body.clone()));
                match held {
                    Some((version, notes)) => status.show_ready(&version, notes),
                    None => status.show_nothing(),
                }
            }
            status.last_error = Some(err);
        });
        message
    }

    async fn check(
        &self,
        app: &AppHandle,
        service: &Arc<LightningService>,
        settings: &UpdaterConfig,
    ) -> Result<Option<Update>, UpdateError> {
        let manifest = https_url(
            "the update address",
            &settings.resolve_manifest_url(DEFAULT_UPDATE_MANIFEST),
        )?;
        let mut builder = app
            .updater_builder()
            .timeout(CHECK_TIMEOUT)
            .endpoints(vec![manifest.clone()])
            .map_err(|err| UpdateError::new(ErrorKind::Settings, err))?;
        // An unusable `updater.proxy_url` is reported as before; the route itself comes from
        // the core, like every other request's: the manual or system proxy, this setting as
        // the updater's own override, or direct. Never the plugin's own reading of the
        // environment, hence `no_proxy`.
        proxy_url(settings)?;
        let route = service.updater_route(manifest.as_str());
        if route.socks_unsupported {
            info!("the proxy is SOCKS, which the updater cannot use; checking directly");
        }
        builder = match route.proxy {
            Some(proxy) => builder.proxy(proxy),
            None => builder.no_proxy(),
        };
        // Windows: the plugin ends the process itself once the installer is started, so the
        // graceful shutdown that normally follows `RunEvent::Exit` has to happen in this hook.
        // It replaces the plugin's own hook, which only removes the tray icon.
        let (hook_app, hook_service) = (app.clone(), service.clone());
        builder = builder.on_before_exit(move || {
            CORE_SHUT_DOWN_FOR_INSTALLER.store(true, Ordering::SeqCst);
            tauri::async_runtime::block_on(hook_service.shutdown());
            hook_app.cleanup_before_exit();
        });
        let updater = builder
            .build()
            .map_err(|err| UpdateError::new(ErrorKind::Check, err))?;
        updater
            .check()
            .await
            .map_err(|err| UpdateError::new(ErrorKind::Check, err))
    }

    /// Download and verify the package, reporting progress and giving up when it stalls.
    async fn download(&self, app: &AppHandle, update: &Update) -> Result<Vec<u8>, UpdateError> {
        // The plugin only warns about this. The signature would still protect the package,
        // but there is no reason to fetch it in the clear.
        if update.download_url.scheme() != "https" {
            return Err(UpdateError::new(
                ErrorKind::Download,
                "the update package is not served over https",
            ));
        }
        let last_data = Arc::new(Mutex::new(Instant::now()));
        let stalled = {
            let last_data = last_data.clone();
            async move {
                loop {
                    tokio::time::sleep(DOWNLOAD_STALL_TIMEOUT / 4).await;
                    if last_data.lock().unwrap().elapsed() >= DOWNLOAD_STALL_TIMEOUT {
                        return;
                    }
                }
            }
        };
        let mut received = 0u64;
        let mut reported_at: Option<Instant> = None;
        let on_chunk = |len: usize, total: Option<u64>| {
            received += len as u64;
            let now = Instant::now();
            *last_data.lock().unwrap() = now;
            if reported_at.is_none_or(|at| now.duration_since(at) >= PROGRESS_EVENT_INTERVAL) {
                reported_at = Some(now);
                self.change(app, |status| {
                    if status.phase == Phase::Downloading {
                        status.downloaded_bytes = received;
                        status.total_bytes = total;
                    }
                });
            }
        };
        tokio::select! {
            downloaded = update.download(on_chunk, || {}) => {
                downloaded.map_err(|err| UpdateError::new(ErrorKind::Download, err))
            }
            () = stalled => Err(UpdateError::new(
                ErrorKind::Download,
                "the download stopped receiving data",
            )),
        }
    }

    /// Install the downloaded update and restart. Unless `force`d, running transfers come
    /// first: the install is then remembered and starts when they have ended.
    pub fn install(
        &self,
        app: &AppHandle,
        service: &Arc<LightningService>,
        force: bool,
    ) -> InstallOutcome {
        let mut status = self.status.lock().unwrap();
        match status.phase {
            Phase::Installing => return InstallOutcome::Installing,
            Phase::Ready => {}
            _ => return InstallOutcome::NothingPending,
        }
        if !force && self.is_busy(service) {
            if !status.install_deferred {
                status.install_deferred = true;
                let _ = app.emit(events::UPDATE_STATUS, &*status);
                install_when_idle(app.clone());
            }
            return InstallOutcome::Deferred;
        }
        let Some(downloaded) = self.downloaded.lock().unwrap().take() else {
            status.show_nothing();
            let _ = app.emit(events::UPDATE_STATUS, &*status);
            return InstallOutcome::NothingPending;
        };
        status.phase = Phase::Installing;
        status.install_deferred = false;
        let _ = app.emit(events::UPDATE_STATUS, &*status);
        drop(status);
        run_installer(app.clone(), downloaded, AfterInstall::Relaunch);
        InstallOutcome::Installing
    }

    /// Forget a deferred install; the update stays ready.
    pub fn cancel_deferred_install(&self, app: &AppHandle) {
        self.change(app, |status| status.install_deferred = false);
    }

    /// Transfers that an install would cut off. The core counts receives and uploads (and,
    /// once it reports them, downloads served to other devices); `operations` adds the
    /// commands that are still preparing or running one.
    fn is_busy(&self, service: &LightningService) -> bool {
        service.has_active_transfers() || self.operations.any()
    }

    /// What quitting does to the update: install it on the way out if one is ready and
    /// nothing would be cut off.
    fn on_quit(&self, app: &AppHandle, service: &LightningService) -> QuitWith {
        let mut status = self.status.lock().unwrap();
        if status.phase == Phase::Installing {
            return QuitWith::InstallUnderWay;
        }
        if status.phase != Phase::Ready || self.is_busy(service) {
            return QuitWith::Nothing;
        }
        let Some(downloaded) = self.downloaded.lock().unwrap().take() else {
            return QuitWith::Nothing;
        };
        status.phase = Phase::Installing;
        status.install_deferred = false;
        let _ = app.emit(events::UPDATE_STATUS, &*status);
        QuitWith::Install(Box::new(downloaded))
    }

    /// The installer could not do its work: offer the package again.
    fn install_failed(&self, app: &AppHandle, downloaded: Downloaded, err: UpdateError) {
        let mut status = self.status.lock().unwrap();
        let (version, notes) = (
            downloaded.update.version.clone(),
            downloaded.update.body.clone(),
        );
        *self.downloaded.lock().unwrap() = Some(downloaded);
        status.show_ready(&version, notes);
        status.last_error = Some(err);
        let _ = app.emit(events::UPDATE_STATUS, &*status);
    }
}

/// Check in the background for as long as the app runs: shortly after startup, then every few
/// hours, and at once when the automatic-download switch is turned on. The switch is read
/// before every check, so turning it off takes effect without a restart.
pub fn spawn_background_checks(app: AppHandle, service: Arc<LightningService>) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<DesktopState>();
        let updater = &state.updater;
        if updater.unavailable().is_some() {
            return;
        }
        let mut wait = FIRST_CHECK_DELAY;
        loop {
            // Waiting again after each round (rather than ticking on a fixed schedule) means a
            // machine that slept through several periods checks once, not once per period.
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = updater.check_now.notified() => {}
            }
            wait = CHECK_INTERVAL;
            if !service.config().updater.auto_check_and_download {
                continue;
            }
            // The outcome is in the status either way.
            let _ = updater.check_and_download(&app, &service).await;
        }
    });
}

/// Start a deferred install once nothing is transferring any more.
fn install_when_idle(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(IDLE_POLL).await;
            let state = app.state::<DesktopState>();
            let Some(service) = state.service_if_ready() else {
                return;
            };
            let updater = &state.updater;
            let status = updater.status();
            if status.phase != Phase::Ready || !status.install_deferred {
                // Cancelled, withdrawn or already under way.
                return;
            }
            // `install` looks again: a transfer that started since then defers it once
            // more, and only this loop would ever notice that it has ended.
            if !updater.is_busy(&service)
                && updater.install(&app, &service, false) != InstallOutcome::Deferred
            {
                return;
            }
        }
    });
}

/// "Quit" from the tray menu. An update that is ready is put in place first, so that the next
/// launch is the new version even if the user never clicked "Restart to Update".
pub fn quit(app: &AppHandle) {
    let state = app.state::<DesktopState>();
    let pending = match state.service_if_ready() {
        Some(service) => state.updater.on_quit(app, &service),
        None => QuitWith::Nothing,
    };
    match pending {
        // Ending the process now could stop the installer halfway through replacing the
        // app; it restarts or exits by itself when it is done.
        QuitWith::InstallUnderWay => {
            info!("quit ignored: an update is being installed");
        }
        QuitWith::Install(downloaded) => {
            // The user asked to quit: nothing of the app stays on screen while the package
            // is unpacked.
            for label in window::LABELS {
                if let Some(win) = app.get_webview_window(label) {
                    let _ = win.hide();
                }
            }
            run_installer(app.clone(), *downloaded, AfterInstall::Exit);
        }
        QuitWith::Nothing => app.exit(0),
    }
}

enum QuitWith {
    Nothing,
    Install(Box<Downloaded>),
    InstallUnderWay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterInstall {
    Relaunch,
    Exit,
}

/// Hand the package to the platform installer, on a thread of its own: unpacking takes
/// seconds, macOS may ask for an administrator password through the main thread, and the
/// Windows path shuts the core down with a blocking call.
fn run_installer(app: AppHandle, downloaded: Downloaded, then: AfterInstall) {
    std::thread::spawn(move || {
        let data_dir = app.state::<DesktopState>().data_dir.clone();
        let Downloaded { update, bytes } = downloaded;
        let update = match then {
            // The new process is started with this one's command line (on Windows by the
            // installer), so say beforehand that those arguments no longer apply.
            AfterInstall::Relaunch => {
                startup::mark_relaunch(&data_dir);
                update
            }
            // Windows: without this the installer would start the app the user just quit.
            AfterInstall::Exit => update.restart_after_install(false),
        };

        // Verifies the signature once more before anything is touched. On Windows a
        // successful call does not return: the installer runs and the process has ended.
        //
        // A panic in there is caught and handled like a failed install: the phase is
        // "installing" until this thread says otherwise, and while it is, Quit is ignored.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            update.install(&bytes).map_err(|err| err.to_string())
        }))
        .unwrap_or_else(|_| Err("the installer stopped unexpectedly".to_string()));
        match (result, then) {
            (Ok(()), AfterInstall::Relaunch) => {
                info!(version = %update.version, "update installed; restarting");
                // Off the main thread this goes through `RunEvent::Exit`, which closes the
                // core gracefully.
                app.restart();
            }
            (Ok(()), AfterInstall::Exit) => app.exit(0),
            (Err(err), then) => {
                error!(%err, "could not install the update");
                startup::clear_relaunch_mark(&data_dir);
                match then {
                    AfterInstall::Exit => app.exit(0),
                    // The core was closed for an installer that then failed to start. A
                    // restart is the only way back to a working app.
                    AfterInstall::Relaunch
                        if CORE_SHUT_DOWN_FOR_INSTALLER.load(Ordering::SeqCst) =>
                    {
                        app.restart()
                    }
                    AfterInstall::Relaunch => {
                        let failure = UpdateError::new(ErrorKind::Install, err);
                        let downloaded = Downloaded { update, bytes };
                        app.state::<DesktopState>()
                            .updater
                            .install_failed(&app, downloaded, failure);
                    }
                }
            }
        }
    });
}

/// The updater's public key as configured in tauri.conf.json.
fn configured_public_key(app: &AppHandle) -> Option<String> {
    app.config()
        .plugins
        .0
        .get("updater")?
        .get("pubkey")?
        .as_str()
        .map(str::to_string)
}

fn unavailable_reason(
    public_key: Option<&str>,
    platform_has_updates: bool,
    dev_build: bool,
) -> Option<UnavailableReason> {
    // The key first: it is the one condition the publisher has to act on.
    if !public_key.is_some_and(signing_key_is_usable) {
        Some(UnavailableReason::NotConfigured)
    } else if !platform_has_updates {
        Some(UnavailableReason::UnsupportedPlatform)
    } else if dev_build {
        Some(UnavailableReason::DevBuild)
    } else {
        None
    }
}

/// Whether `public_key` is a key the updater plugin can verify a package with, decoded the
/// way the plugin decodes it. The placeholder that ships until a key pair exists is not, and
/// with it every download would be fetched in full only to fail verification.
fn signing_key_is_usable(public_key: &str) -> bool {
    base64::engine::general_purpose::STANDARD
        .decode(public_key.trim())
        .ok()
        .and_then(|decoded| String::from_utf8(decoded).ok())
        .is_some_and(|text| minisign_verify::PublicKey::decode(&text).is_ok())
}

fn https_url(what: &str, value: &str) -> Result<Url, UpdateError> {
    match Url::parse(value.trim()) {
        Ok(url) if url.scheme() == "https" && url.has_host() => Ok(url),
        _ => Err(UpdateError::new(
            ErrorKind::Settings,
            format!("{what} is not an https:// URL"),
        )),
    }
}

fn proxy_url(settings: &UpdaterConfig) -> Result<Option<Url>, UpdateError> {
    let Some(proxy) = non_empty(&settings.proxy_url) else {
        return Ok(None);
    };
    Url::parse(proxy)
        .map(Some)
        .map_err(|_| UpdateError::new(ErrorKind::Settings, "the update proxy is not a URL"))
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// Where to fetch the package from, given where the manifest says it is.
///
/// The mirror setting exists for networks that cannot reach GitHub, and the manifest lists
/// github.com addresses, so the prefix has to apply to the package as well as to the manifest.
/// A custom manifest address is left alone: whoever serves it decides where its packages are.
fn mirrored_download_url(settings: &UpdaterConfig, announced: &Url) -> Url {
    let Some(prefix) = non_empty(&settings.mirror_prefix) else {
        return announced.clone();
    };
    if non_empty(&settings.custom_endpoint_url).is_some()
        || announced.host_str() != Some("github.com")
    {
        return announced.clone();
    }
    let prefix = prefix.trim_end_matches('/');
    Url::parse(&format!("{prefix}/{announced}")).unwrap_or_else(|_| announced.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A syntactically valid minisign public key in the form the Tauri CLI prints it.
    fn sample_public_key() -> String {
        base64::engine::general_purpose::STANDARD.encode(
            "untrusted comment: minisign public key: E7620F1842B4E81F\n\
             RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3\n",
        )
    }

    fn settings(mirror: Option<&str>, custom: Option<&str>) -> UpdaterConfig {
        UpdaterConfig {
            mirror_prefix: mirror.map(str::to_string),
            custom_endpoint_url: custom.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn the_placeholder_key_disables_the_updater() {
        assert!(!signing_key_is_usable(
            "REPLACE_WITH_TAURI_ED25519_PUBLIC_KEY"
        ));
        assert!(!signing_key_is_usable(""));
        // Valid base64, but not a key.
        assert!(!signing_key_is_usable("aGVsbG8gd29ybGQ="));
        assert!(signing_key_is_usable(&sample_public_key()));

        assert_eq!(
            unavailable_reason(Some("REPLACE_WITH_TAURI_ED25519_PUBLIC_KEY"), true, false),
            Some(UnavailableReason::NotConfigured)
        );
        assert_eq!(
            unavailable_reason(None, true, false),
            Some(UnavailableReason::NotConfigured)
        );
    }

    #[test]
    fn a_real_key_enables_the_updater_where_packages_exist() {
        let key = sample_public_key();
        assert_eq!(unavailable_reason(Some(&key), true, false), None);
        assert_eq!(
            unavailable_reason(Some(&key), false, false),
            Some(UnavailableReason::UnsupportedPlatform)
        );
        assert_eq!(
            unavailable_reason(Some(&key), true, true),
            Some(UnavailableReason::DevBuild)
        );
    }

    #[test]
    fn the_shipped_config_is_safe_until_a_key_is_provided() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &conf["plugins"]["updater"];
        // Rollback protection: the manifest's version must be the version that was signed.
        assert_eq!(updater["requireSignedVersion"], true);
        for relaxed in [
            "allowDowngrades",
            "dangerousInsecureTransportProtocol",
            "dangerousAcceptInvalidCerts",
            "dangerousAcceptInvalidHostnames",
        ] {
            assert!(updater.get(relaxed).is_none(), "{relaxed} must stay off");
        }
        assert_eq!(updater["endpoints"][0], DEFAULT_UPDATE_MANIFEST);
        // Whatever the key is, the code agrees with the plugin about whether it works.
        let key = updater["pubkey"].as_str().unwrap();
        assert_eq!(
            unavailable_reason(Some(key), true, false).is_none(),
            signing_key_is_usable(key)
        );
    }

    #[test]
    fn the_mirror_applies_to_the_package_as_well() {
        let package = Url::parse(
            "https://github.com/xuwenbolan/Lightning/releases/download/v1.2.0/Lightning_1.2.0_x64-setup.exe",
        )
        .unwrap();
        assert_eq!(
            mirrored_download_url(&settings(None, None), &package),
            package
        );
        assert_eq!(
            mirrored_download_url(&settings(Some("   "), None), &package),
            package
        );
        for prefix in ["https://mirror.example.com", "https://mirror.example.com/"] {
            assert_eq!(
                mirrored_download_url(&settings(Some(prefix), None), &package).as_str(),
                "https://mirror.example.com/https://github.com/xuwenbolan/Lightning/releases/download/v1.2.0/Lightning_1.2.0_x64-setup.exe"
            );
        }
    }

    #[test]
    fn the_mirror_leaves_other_hosts_and_custom_endpoints_alone() {
        let elsewhere = Url::parse("https://downloads.example.org/Lightning.app.tar.gz").unwrap();
        assert_eq!(
            mirrored_download_url(
                &settings(Some("https://mirror.example.com"), None),
                &elsewhere
            ),
            elsewhere
        );
        // A custom manifest may already point at mirrored packages.
        let github =
            Url::parse("https://github.com/o/r/releases/download/v1/Lightning.app.tar.gz").unwrap();
        let custom = settings(
            Some("https://mirror.example.com"),
            Some("https://updates.example.org/latest.json"),
        );
        assert_eq!(mirrored_download_url(&custom, &github), github);
    }

    #[test]
    fn update_addresses_must_be_https() {
        assert!(https_url("x", DEFAULT_UPDATE_MANIFEST).is_ok());
        for bad in ["http://updates.example.org/latest.json", "latest.json", ""] {
            assert_eq!(https_url("x", bad).unwrap_err().kind, ErrorKind::Settings);
        }
        // What `resolve_manifest_url` makes of an http mirror.
        let mirrored = settings(Some("http://mirror.example.com"), None)
            .resolve_manifest_url(DEFAULT_UPDATE_MANIFEST);
        assert!(https_url("x", &mirrored).is_err());
    }

    #[test]
    fn the_proxy_setting_is_optional_and_must_parse() {
        let mut settings = UpdaterConfig::default();
        assert_eq!(proxy_url(&settings).unwrap(), None);
        settings.proxy_url = Some("  ".into());
        assert_eq!(proxy_url(&settings).unwrap(), None);
        settings.proxy_url = Some("socks5://127.0.0.1:1080".into());
        assert!(proxy_url(&settings).unwrap().is_some());
        settings.proxy_url = Some("not a url".into());
        assert!(proxy_url(&settings).is_err());
    }

    #[test]
    fn a_running_operation_counts_until_it_ends_however_it_ends() {
        let operations = Operations::default();
        assert!(!operations.any());
        let first = operations.begin();
        {
            let _second = operations.begin();
            assert!(operations.any());
        }
        assert!(operations.any());
        drop(first);
        assert!(!operations.any());
    }

    #[test]
    fn the_status_has_the_shape_the_frontend_mirrors() {
        let status = UpdateStatus {
            phase: Phase::Ready,
            version: Some("1.2.0".into()),
            last_error: Some(UpdateError::new(ErrorKind::Download, "boom")),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            serde_json::json!({
                "phase": "ready",
                "unavailable_reason": null,
                "version": "1.2.0",
                "notes": null,
                "downloaded_bytes": 0,
                "total_bytes": null,
                "install_deferred": false,
                "last_checked_at": null,
                "last_error": { "kind": "download", "message": "boom" },
            })
        );
        assert_eq!(status.ready_version().as_deref(), Some("1.2.0"));
        assert_eq!(UpdateStatus::default().ready_version(), None);

        let unavailable = UpdateStatus {
            phase: Phase::Unavailable,
            unavailable_reason: Some(UnavailableReason::NotConfigured),
            ..Default::default()
        };
        let json = serde_json::to_value(&unavailable).unwrap();
        assert_eq!(json["phase"], "unavailable");
        assert_eq!(json["unavailable_reason"], "not_configured");
        assert_eq!(
            serde_json::to_value(InstallOutcome::NothingPending).unwrap(),
            "nothing_pending"
        );
    }
}
