//! Starting the core without blocking the UI thread.
//!
//! `LightningService::start` opens the database, binds the P2P endpoint and the LAN bridge and
//! catches up on expired shares, which can take seconds. It therefore runs on the async
//! runtime while the event loop keeps serving the webviews; commands wait on a [`Gate`] until
//! the service exists, and a failure ends in a native dialog instead of a silent crash.

use crate::{i18n, window};
use std::{
    ffi::OsString,
    path::Path,
    time::{Duration, SystemTime},
};
use tokio::sync::watch;
use tracing::error;

/// Passed by the login item so a launch at login starts in the background.
pub const AUTOSTART_ARG: &str = "--autostart";

/// When startup takes longer than this the window is shown anyway, with the frontend's loading
/// state, so a slow start does not look like the app failed to launch.
pub const SLOW_START_REVEAL: Duration = Duration::from_millis(1500);

#[derive(Clone)]
enum Phase<T> {
    Starting,
    Ready(T),
    Failed(String),
}

/// A value that becomes available once, or fails once; waiters are released either way.
pub struct Gate<T> {
    phase: watch::Sender<Phase<T>>,
}

impl<T: Clone> Gate<T> {
    pub fn new() -> Self {
        Self {
            phase: watch::Sender::new(Phase::Starting),
        }
    }

    /// The value, waiting for it while startup is still running. Fails with the startup error.
    pub async fn get(&self) -> Result<T, String> {
        let mut rx = self.phase.subscribe();
        let phase = rx
            .wait_for(|phase| !matches!(phase, Phase::Starting))
            .await
            .map_err(|_| "Lightning is shutting down".to_string())?;
        match &*phase {
            Phase::Ready(value) => Ok(value.clone()),
            Phase::Failed(reason) => Err(reason.clone()),
            Phase::Starting => unreachable!("wait_for only returns once startup has ended"),
        }
    }

    /// The value if startup has already succeeded.
    pub fn ready(&self) -> Option<T> {
        match &*self.phase.borrow() {
            Phase::Ready(value) => Some(value.clone()),
            _ => None,
        }
    }

    pub fn has_failed(&self) -> bool {
        matches!(&*self.phase.borrow(), Phase::Failed(_))
    }

    pub fn open(&self, value: T) {
        self.phase.send_replace(Phase::Ready(value));
    }

    pub fn fail(&self, reason: String) {
        self.phase.send_replace(Phase::Failed(reason));
    }
}

/// Why this process was started, read from its command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launch {
    /// Started by the login item: stay in the menu bar / tray.
    pub autostart: bool,
    /// Files handed over by Explorer's "Send with Lightning".
    pub paths: Vec<String>,
    /// Files dropped onto the Dock icon started the app (macOS). They arrive as
    /// `RunEvent::Opened` after the command line was read, straight into the Quick Send inbox.
    pub opened_files: bool,
}

impl Launch {
    /// The windows this launch opens once the core is running, in the order they are shown.
    pub fn windows(&self, onboarding_completed: bool) -> Vec<&'static str> {
        let mut labels = Vec::new();
        // First-run setup cannot be skipped, however the app was started.
        if !onboarding_completed || (!self.autostart && !self.sends_files()) {
            labels.push(window::MAIN);
        }
        if self.sends_files() {
            labels.push(window::QUICK_SEND);
        }
        labels
    }

    /// The launch brought files to send.
    pub fn sends_files(&self) -> bool {
        !self.paths.is_empty() || self.opened_files
    }

    pub fn detect(args: impl IntoIterator<Item = OsString>, data_dir: &Path) -> Self {
        let args = utf8_args(args);
        // The updater restarts the app with the command line of the process it replaces. That
        // launch was asked for in Settings, so it opens the main window whatever the original
        // one was for; in particular it must not offer the same files for sending again.
        if take_relaunch_mark(data_dir) {
            return Self::default();
        }
        Self {
            autostart: is_autostart(&args),
            paths: send_paths(&args),
            opened_files: false,
        }
    }
}

/// Arguments that are not valid UTF-8 cannot be paths the frontend could hand back, so they
/// are dropped rather than aborting (`std::env::args` would panic on them).
pub fn utf8_args(args: impl IntoIterator<Item = OsString>) -> Vec<String> {
    args.into_iter()
        .filter_map(|arg| arg.into_string().ok())
        .collect()
}

pub fn is_autostart(args: &[String]) -> bool {
    args.iter().skip(1).any(|arg| arg == AUTOSTART_ARG)
}

/// The files to send that a command line (program name first) carries.
///
/// Only absolute paths that exist count. The login item's command line is written unquoted on
/// Windows, so an install path with a space arrives split into fragments that must not be
/// mistaken for files; a login launch never carries files at all.
pub fn send_paths(args: &[String]) -> Vec<String> {
    if is_autostart(args) {
        return Vec::new();
    }
    args.iter()
        .skip(1)
        .filter(|arg| {
            let path = Path::new(arg);
            path.is_absolute() && path.exists()
        })
        .cloned()
        .collect()
}

/// The local paths among the URLs the system asked the app to open (`RunEvent::Opened`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn opened_paths(urls: &[url::Url]) -> Vec<String> {
    urls.iter()
        .filter(|url| url.scheme() == "file")
        .filter_map(|url| url.to_file_path().ok())
        .filter(|path| path.is_absolute())
        // A folder's URL ends in a slash; the path is written without it, like any other.
        .map(|path| path.components().collect::<std::path::PathBuf>())
        .filter_map(|path| path.into_os_string().into_string().ok())
        .collect()
}

const RELAUNCH_MARK: &str = "relaunch-after-update";
/// An update restart follows the mark within seconds. Anything older is left over from an
/// install that never restarted the app and must not swallow a later launch's arguments.
const RELAUNCH_MARK_MAX_AGE: Duration = Duration::from_secs(600);

/// Leave a note for the process the updater is about to start (see [`Launch::detect`]).
pub fn mark_relaunch(data_dir: &Path) {
    if let Err(err) = std::fs::write(data_dir.join(RELAUNCH_MARK), b"") {
        tracing::warn!(%err, "could not mark the restart after the update");
    }
}

pub fn clear_relaunch_mark(data_dir: &Path) {
    let _ = std::fs::remove_file(data_dir.join(RELAUNCH_MARK));
}

fn take_relaunch_mark(data_dir: &Path) -> bool {
    let mark = data_dir.join(RELAUNCH_MARK);
    let Ok(written) = std::fs::metadata(&mark).and_then(|meta| meta.modified()) else {
        return false;
    };
    let _ = std::fs::remove_file(&mark);
    SystemTime::now()
        .duration_since(written)
        .is_ok_and(|age| age <= RELAUNCH_MARK_MAX_AGE)
}

/// Tell the user why Lightning cannot start. Blocks until the dialog is dismissed.
///
/// Uses the dialog toolkit directly rather than the Tauri plugin: this also has to work when
/// the Tauri app itself could not be built. The language follows the system, because the
/// config (and its language setting) may be the very thing that failed to load.
pub fn report_fatal(reason: &str, data_dir: &Path) {
    error!(%reason, "Lightning could not start");
    let strings = i18n::strings(i18n::Lang::resolve("auto"));
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(strings.startup_failed_title)
        .set_description(fatal_message(strings, reason, data_dir))
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

fn fatal_message(strings: &i18n::NativeStrings, reason: &str, data_dir: &Path) -> String {
    format!(
        "{reason}\n\n{}{}\n{}",
        strings.startup_failed_data_dir,
        data_dir.display(),
        strings.startup_failed_logs_hint,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::PathBuf, sync::Arc};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lightning-shell-test-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn commands_wait_for_the_gate_instead_of_failing() {
        let gate = Arc::new(Gate::<u32>::new());
        assert_eq!(gate.ready(), None);

        let waiter = tokio::spawn({
            let gate = gate.clone();
            async move { gate.get().await }
        });
        // Still starting: the waiter must be parked, not rejected.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());

        gate.open(7);
        assert_eq!(waiter.await.unwrap(), Ok(7));
        // Later callers get it at once.
        assert_eq!(gate.get().await, Ok(7));
        assert_eq!(gate.ready(), Some(7));
        assert!(!gate.has_failed());
    }

    #[tokio::test]
    async fn a_failed_start_releases_waiters_with_the_reason() {
        let gate = Arc::new(Gate::<u32>::new());
        let waiter = tokio::spawn({
            let gate = gate.clone();
            async move { gate.get().await }
        });
        gate.fail("config.toml is not valid TOML".into());
        assert_eq!(
            waiter.await.unwrap(),
            Err("config.toml is not valid TOML".to_string())
        );
        assert!(gate.has_failed());
        assert_eq!(gate.ready(), None);
    }

    #[test]
    fn only_existing_absolute_paths_are_sent() {
        let dir = scratch_dir("paths");
        let file = dir.join("report final.pdf");
        std::fs::write(&file, b"x").unwrap();
        let file = file.to_string_lossy().to_string();
        let folder = dir.to_string_lossy().to_string();
        let missing = dir.join("gone.txt").to_string_lossy().to_string();

        let sent = send_paths(&args(&[
            "lightning",
            &file,
            "--some-flag",
            "relative/file.txt",
            &missing,
            &folder,
        ]));
        assert_eq!(sent, vec![file, folder]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_program_name_is_never_a_path_to_send() {
        // argv[0] is an existing absolute path (the executable itself).
        let exe = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(send_paths(&args(&[&exe])).is_empty());
    }

    #[test]
    fn a_login_launch_carries_no_paths_even_when_fragments_exist() {
        // An unquoted `C:\Users\John Smith\...\Lightning.exe --autostart` splits at the space;
        // the first fragment can be an existing directory.
        let dir = scratch_dir("autostart");
        let fragment = dir.to_string_lossy().to_string();
        let argv = args(&["lightning", &fragment, AUTOSTART_ARG]);
        assert!(is_autostart(&argv));
        assert!(send_paths(&argv).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn launch_reads_autostart_and_paths() {
        let dir = scratch_dir("launch");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"x").unwrap();

        let plain = Launch::detect([OsString::from("lightning")], &dir);
        assert_eq!(plain, Launch::default());

        let login = Launch::detect(
            [OsString::from("lightning"), OsString::from(AUTOSTART_ARG)],
            &dir,
        );
        assert!(login.autostart);
        assert!(login.paths.is_empty());

        let explorer = Launch::detect([OsString::from("lightning"), file.clone().into()], &dir);
        assert!(!explorer.autostart);
        assert_eq!(explorer.paths, vec![file.to_string_lossy().to_string()]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn each_kind_of_launch_opens_the_right_windows() {
        let normal = Launch::default();
        let login = Launch {
            autostart: true,
            ..Launch::default()
        };
        let explorer = Launch {
            paths: vec!["/a/file.txt".into()],
            ..Launch::default()
        };
        let dock = Launch {
            opened_files: true,
            ..Launch::default()
        };
        assert_eq!(normal.windows(true), [window::MAIN]);
        // A launch at login stays in the tray: no window flashes up.
        assert!(login.windows(true).is_empty());
        // "Send with Lightning" opens Quick Send only, not the main window behind it.
        assert_eq!(explorer.windows(true), [window::QUICK_SEND]);
        // So does a drop onto the Dock icon that starts the app.
        assert_eq!(dock.windows(true), [window::QUICK_SEND]);
        assert_eq!(dock.windows(false), [window::MAIN, window::QUICK_SEND]);

        // Until onboarding is done the main window always opens.
        assert_eq!(normal.windows(false), [window::MAIN]);
        assert_eq!(login.windows(false), [window::MAIN]);
        assert_eq!(explorer.windows(false), [window::MAIN, window::QUICK_SEND]);
    }

    #[test]
    fn files_opened_by_the_system_become_paths() {
        let dir = scratch_dir("opened");
        let file = dir.join("photo one.jpg");
        std::fs::write(&file, b"x").unwrap();
        let urls = [
            url::Url::from_file_path(&file).unwrap(),
            url::Url::from_directory_path(&dir).unwrap(),
            url::Url::parse("https://example.com/a.txt").unwrap(),
            url::Url::parse("lightning://v3/abc").unwrap(),
        ];
        let paths = opened_paths(&urls);
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], file.to_string_lossy());
        // Without the slash a folder's URL ends in.
        assert_eq!(paths[1], dir.to_string_lossy());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_restart_after_an_update_ignores_the_replayed_command_line() {
        let dir = scratch_dir("relaunch");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let argv = || {
            [
                OsString::from("lightning"),
                file.clone().into(),
                OsString::from(AUTOSTART_ARG),
            ]
        };

        mark_relaunch(&dir);
        assert_eq!(Launch::detect(argv(), &dir), Launch::default());
        // The mark is consumed: the next launch is an ordinary one again.
        assert!(Launch::detect(argv(), &dir).autostart);

        mark_relaunch(&dir);
        clear_relaunch_mark(&dir);
        assert!(Launch::detect(argv(), &dir).autostart);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_failure_message_names_the_reason_and_the_data_folder() {
        for lang in [i18n::Lang::En, i18n::Lang::Zh] {
            let strings = i18n::strings(lang);
            let text = fatal_message(strings, "missing field `clipboard`", Path::new("/data/dir"));
            assert!(text.starts_with("missing field `clipboard`\n\n"));
            assert!(text.contains("/data/dir"));
            assert!(text.contains(strings.startup_failed_data_dir));
            assert!(text.ends_with(strings.startup_failed_logs_hint));
        }
    }
}
