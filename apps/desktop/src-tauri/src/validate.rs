//! Checks on what the webviews send.
//!
//! The frontend is the only caller today, but a command is reachable by whatever runs in a
//! webview, so a value is only acted on once it has the shape the core expects: no share that
//! is used up before its first download, no arithmetic that overflows, no relative path.
//!
//! Every failure carries the code the core's `ErrorCode` uses for the same condition, so that
//! the commands can return `{ code, message }` unchanged once they stop returning strings.

use chrono::{DateTime, TimeDelta, Utc};
use lightning_core::{AppConfig, CopyKind};
use lightning_proto::{DevicePlatform, ShareMode, SharePolicy};
use std::path::{Path, PathBuf};
use url::Url;

/// One year. A share that should live longer has no expiry at all.
pub const MAX_TTL_HOURS: i64 = 8760;
pub const MAX_PASSWORD_CHARS: usize = 256;
/// A ticket carries a name, a few ids and a blob ticket or a URL; far below this.
pub const MAX_TICKET_BYTES: usize = 64 * 1024;
/// An invite carries a node id, a name, a secret and a time; far below this.
pub const MAX_INVITE_BYTES: usize = 4 * 1024;
pub const MAX_NAME_CHARS: usize = 64;
/// Text typed or pasted into the clipboard page. Syncing stops at 1 MiB; this only keeps a
/// runaway value out of the system clipboard and the database.
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_CLIPBOARD_HISTORY: usize = 5000;
/// Mirrors `lightning_secrets::MAX_SECRET_LEN`: the longest proxy password or relay token.
pub const MAX_SECRET_BYTES: usize = 2048;
/// The longest relay address a token is set for.
pub const MAX_URL_BYTES: usize = 2048;

/// Why an argument was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid {
    /// `lightning_core::ErrorCode` string for this condition.
    pub code: &'static str,
    /// English; the frontend localizes by `code`.
    pub message: String,
}

impl Invalid {
    fn input(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_input",
            message: message.into(),
        }
    }

    fn config(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_config",
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Every `code` this module refuses with; a test checks that each is a core `ErrorCode`.
#[cfg(test)]
pub const CODES: &[&str] = &[
    "invalid_input",
    "invalid_config",
    "invalid_ticket",
    "invalid_invite",
    "device_kind_mismatch",
    "file_not_found",
];

/// Longest path the webview may ask about (`is_folder`).
pub const MAX_PROBE_PATH_BYTES: usize = 4096;

/// A folder the Open dialog may start in: absolute, of a sane length. Whether it exists is
/// for the caller to find out.
pub fn start_folder(path: &str) -> Result<PathBuf, Invalid> {
    if path.len() > MAX_PROBE_PATH_BYTES || path.contains('\0') {
        return Err(Invalid::input("not a usable folder path"));
    }
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(Invalid::input("the folder path is not absolute"));
    }
    Ok(path)
}

/// The files or folders to send: at least one, each an absolute path that exists.
pub fn source_paths(paths: Vec<String>) -> Result<Vec<PathBuf>, Invalid> {
    if paths.is_empty() {
        return Err(Invalid::input("nothing to send"));
    }
    paths
        .into_iter()
        .map(|raw| {
            let path = PathBuf::from(&raw);
            if !path.is_absolute() {
                return Err(Invalid::input(format!("not an absolute path: {raw}")));
            }
            // `symlink_metadata`: a dangling link is still something the user picked, and the
            // core reports what it cannot read.
            if std::fs::symlink_metadata(&path).is_err() {
                return Err(Invalid {
                    code: "file_not_found",
                    message: format!("no such file or folder: {raw}"),
                });
            }
            Ok(path)
        })
        .collect()
}

/// A password as typed; empty means none.
pub fn password(password: Option<String>) -> Result<Option<String>, Invalid> {
    match password.filter(|p| !p.is_empty()) {
        Some(p) if p.chars().count() > MAX_PASSWORD_CHARS => Err(Invalid::input(format!(
            "the password is longer than {MAX_PASSWORD_CHARS} characters"
        ))),
        other => Ok(other),
    }
}

/// When a share created `now` with this lifetime expires.
pub fn expiry(
    ttl_hours: Option<i64>,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, Invalid> {
    let Some(hours) = ttl_hours else {
        return Ok(None);
    };
    if !(1..=MAX_TTL_HOURS).contains(&hours) {
        return Err(Invalid::input(format!(
            "the lifetime must be between 1 and {MAX_TTL_HOURS} hours"
        )));
    }
    TimeDelta::try_hours(hours)
        .and_then(|ttl| now.checked_add_signed(ttl))
        .map(Some)
        .ok_or_else(|| Invalid::input("the lifetime is out of range"))
}

/// A download limit; none means unlimited. Zero would be a share that is used up at birth.
pub fn max_downloads(max_downloads: Option<u32>) -> Result<Option<u32>, Invalid> {
    match max_downloads {
        Some(0) => Err(Invalid::input("the download limit must be at least 1")),
        other => Ok(other),
    }
}

/// The policy of a new share, with the password still in the clear (hashing is slow and is
/// only done once everything else has been accepted).
pub fn share_policy(
    mode: ShareMode,
    ttl_hours: Option<i64>,
    downloads: Option<u32>,
    burn_after_read: bool,
    plain_password: Option<String>,
    now: DateTime<Utc>,
) -> Result<(SharePolicy, Option<String>), Invalid> {
    let plain_password = password(plain_password)?;
    // Nothing checks a password when an OpenList link is redeemed; accepting one would
    // record protection that does not exist.
    if mode == ShareMode::CloudArchive && plain_password.is_some() {
        return Err(Invalid::input(
            "OpenList links cannot be protected with a password",
        ));
    }
    let policy = SharePolicy {
        expires_at: expiry(ttl_hours, now)?,
        max_downloads: max_downloads(downloads)?,
        password_hash: None,
        burn_after_read,
    };
    Ok((policy, plain_password))
}

pub fn ticket(ticket: &str) -> Result<(), Invalid> {
    if ticket.trim().is_empty() {
        return Err(Invalid {
            code: "invalid_ticket",
            message: "the link is empty".into(),
        });
    }
    if ticket.len() > MAX_TICKET_BYTES {
        return Err(Invalid {
            code: "invalid_ticket",
            message: "the link is too long to be a Lightning link".into(),
        });
    }
    Ok(())
}

/// An invite code as pasted: the core reads it (and finds the code in the text around it);
/// this only keeps a runaway value away from it.
pub fn invite_code(code: &str) -> Result<(), Invalid> {
    if code.trim().is_empty() {
        return Err(Invalid {
            code: "invalid_invite",
            message: "the invite is empty".into(),
        });
    }
    if code.len() > MAX_INVITE_BYTES {
        return Err(Invalid {
            code: "invalid_invite",
            message: "the text is too long to be an invite".into(),
        });
    }
    Ok(())
}

/// A name for a phone that is about to be paired. Blank is allowed: the core then takes the
/// name the phone gives itself.
pub fn optional_name(name: &str) -> Result<String, Invalid> {
    if name.trim().is_empty() {
        Ok(String::new())
    } else {
        display_name(name)
    }
}

/// A device name as shown in lists: trimmed, not empty, of a length a row can show.
pub fn display_name(name: &str) -> Result<String, Invalid> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Invalid::input("the name is empty"));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(Invalid::input(format!(
            "the name is longer than {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(name.to_string())
}

/// An optional name ("Your name"): blank is "not set", anything else is checked like a name.
pub fn your_name(name: Option<&str>) -> Result<Option<String>, Invalid> {
    match name.map(str::trim) {
        None | Some("") => Ok(None),
        Some(name) => display_name(name).map(Some),
    }
}

/// Only phones pair through the LAN bridge; desktops use invites.
pub fn bridge_platform(platform: DevicePlatform) -> Result<DevicePlatform, Invalid> {
    match platform {
        DevicePlatform::Ios | DevicePlatform::Android => Ok(platform),
        other => Err(Invalid {
            code: "device_kind_mismatch",
            message: format!("{other:?} devices are not paired through the phone bridge"),
        }),
    }
}

pub fn clipboard_text(text: &str) -> Result<(), Invalid> {
    if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return Err(Invalid::input("the text is too large for the clipboard"));
    }
    Ok(())
}

/// What the text `copy_text` is given is. Absent: private, which is never recorded or synced.
/// Only the names below are taken; the core checks that a share link really is one.
pub fn copy_kind(kind: Option<&str>) -> Result<CopyKind, Invalid> {
    match kind {
        None | Some("private") => Ok(CopyKind::Private),
        Some("own_share_link") => Ok(CopyKind::OwnShareLink),
        Some(_) => Err(Invalid::input("unknown kind of copied text")),
    }
}

pub fn locale(locale: &str) -> Result<(), Invalid> {
    match locale {
        "auto" | "zh-CN" | "en-US" => Ok(()),
        other => Err(Invalid::config(format!("unknown language: {other}"))),
    }
}

/// Where the diagnostics archive may be written: a `.zip` in an existing folder, outside the
/// data folder (the archive is built from files in there).
pub fn diagnostics_destination(dest: &str, data_dir: &Path) -> Result<PathBuf, Invalid> {
    let path = PathBuf::from(dest);
    if !path.is_absolute() {
        return Err(Invalid::input("the destination is not an absolute path"));
    }
    let is_zip = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
    if !is_zip {
        return Err(Invalid::input("the destination must be a .zip file"));
    }
    let parent = path.parent().filter(|parent| parent.is_dir());
    let Some(parent) = parent else {
        return Err(Invalid {
            code: "file_not_found",
            message: "the destination folder does not exist".into(),
        });
    };
    // Compare resolved locations, so a link into the data folder does not get around it.
    let resolved_parent = parent.canonicalize().unwrap_or_else(|_| parent.into());
    let resolved_data = data_dir.canonicalize().unwrap_or_else(|_| data_dir.into());
    if resolved_parent.starts_with(&resolved_data) {
        return Err(Invalid::input(
            "the destination is inside Lightning's own data folder",
        ));
    }
    if path.is_dir() {
        return Err(Invalid::input("the destination is a folder"));
    }
    Ok(path)
}

/// A setting that holds an address the updater talks to: empty (not set) or `https://`.
/// A proxy password or relay token as typed: `None` or empty removes the saved one.
pub fn secret(what: &str, value: Option<String>) -> Result<Option<String>, Invalid> {
    match value {
        Some(v) if v.len() > MAX_SECRET_BYTES => Err(Invalid::input(format!(
            "the {what} is longer than {MAX_SECRET_BYTES} bytes"
        ))),
        Some(v) if v.trim().is_empty() => Ok(None),
        other => Ok(other),
    }
}

/// The address of a relay of `network.relays` (the core checks that it is listed).
pub fn relay_url(url: &str) -> Result<(), Invalid> {
    if url.len() > MAX_URL_BYTES {
        return Err(Invalid::input("the relay address is too long"));
    }
    match Url::parse(url.trim()) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.has_host() => Ok(()),
        _ => Err(Invalid::input("the relay address must be an https:// URL")),
    }
}

fn https_setting(name: &str, value: Option<&str>) -> Result<(), Invalid> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    match Url::parse(value) {
        Ok(url) if url.scheme() == "https" && url.has_host() => Ok(()),
        _ => Err(Invalid::config(format!("{name} must be an https:// URL"))),
    }
}

fn proxy_setting(name: &str, value: Option<&str>) -> Result<(), Invalid> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    match Url::parse(value) {
        Ok(url)
            if matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
                && url.has_host() =>
        {
            Ok(())
        }
        _ => Err(Invalid::config(format!(
            "{name} must be an http://, https:// or socks5:// URL"
        ))),
    }
}

/// A config as sent by Settings, against the one in force.
///
/// Only values that differ from the stored ones are judged: a value that is already saved
/// (written by an older version, or by hand) must not make every later save fail. And only
/// what the shell relies on, or what must never change from a webview, is checked here; the
/// core validates its own fields when it saves.
pub fn config(incoming: &AppConfig, stored: &AppConfig) -> Result<(), Invalid> {
    // The identities other devices and the telemetry opt-out know this install by.
    if incoming.device_id != stored.device_id {
        return Err(Invalid::config("the device id cannot be changed"));
    }
    if incoming.telemetry.install_id != stored.telemetry.install_id {
        return Err(Invalid::config("the install id cannot be changed"));
    }
    if incoming.device_name != stored.device_name {
        display_name(&incoming.device_name).map_err(|invalid| Invalid::config(invalid.message))?;
    }
    if incoming.display_name != stored.display_name {
        if let Some(name) = &incoming.display_name {
            display_name(name).map_err(|invalid| Invalid::config(invalid.message))?;
        }
    }
    if incoming.locale != stored.locale {
        locale(&incoming.locale)?;
    }
    if incoming.theme != stored.theme
        && !matches!(incoming.theme.as_str(), "system" | "light" | "dark")
    {
        return Err(Invalid::config(format!(
            "unknown theme: {}",
            incoming.theme
        )));
    }
    if incoming.download_dir != stored.download_dir && !incoming.download_dir.is_absolute() {
        return Err(Invalid::config(
            "the download folder must be an absolute path",
        ));
    }
    if incoming.clipboard.max_history != stored.clipboard.max_history
        && !(1..=MAX_CLIPBOARD_HISTORY).contains(&incoming.clipboard.max_history)
    {
        return Err(Invalid::config(format!(
            "the clipboard history size must be between 1 and {MAX_CLIPBOARD_HISTORY}"
        )));
    }
    let (new, old) = (&incoming.updater, &stored.updater);
    if new.custom_endpoint_url != old.custom_endpoint_url {
        https_setting("the update address", new.custom_endpoint_url.as_deref())?;
    }
    if new.mirror_prefix != old.mirror_prefix {
        https_setting("the update mirror", new.mirror_prefix.as_deref())?;
    }
    if new.proxy_url != old.proxy_url {
        proxy_setting("the update proxy", new.proxy_url.as_deref())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_optional_name_is_unset_when_blank_and_checked_otherwise() {
        assert_eq!(your_name(None).unwrap(), None);
        assert_eq!(your_name(Some("   ")).unwrap(), None);
        assert_eq!(your_name(Some(" Anna ")).unwrap().as_deref(), Some("Anna"));
        assert!(your_name(Some(&"x".repeat(MAX_NAME_CHARS + 1))).is_err());
    }

    #[test]
    fn secrets_are_bounded_and_empty_means_remove() {
        assert_eq!(secret("token", None).unwrap(), None);
        assert_eq!(secret("token", Some("  ".into())).unwrap(), None);
        assert_eq!(
            secret("token", Some("s3cret".into())).unwrap().as_deref(),
            Some("s3cret")
        );
        assert!(secret("token", Some("x".repeat(MAX_SECRET_BYTES))).is_ok());
        let err = secret("token", Some("x".repeat(MAX_SECRET_BYTES + 1))).unwrap_err();
        assert_eq!(err.code, "invalid_input");
    }

    #[test]
    fn relay_addresses_must_be_web_urls() {
        assert!(relay_url("https://relay.example.com/").is_ok());
        assert!(relay_url("http://192.168.1.2:3340").is_ok());
        for bad in ["", "relay.example.com", "socks5://h:1", "https://"] {
            assert!(relay_url(bad).is_err(), "{bad}");
        }
        assert!(relay_url(&format!("https://h/{}", "a".repeat(MAX_URL_BYTES))).is_err());
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lightning-validate-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_share_needs_existing_absolute_paths() {
        let dir = scratch_dir("paths");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let file = file.to_string_lossy().to_string();

        assert_eq!(source_paths(vec![]).unwrap_err().code, "invalid_input");
        assert_eq!(
            source_paths(vec!["relative/a.txt".into()])
                .unwrap_err()
                .code,
            "invalid_input"
        );
        let missing = dir.join("gone.txt").to_string_lossy().to_string();
        assert_eq!(
            source_paths(vec![file.clone(), missing]).unwrap_err().code,
            "file_not_found"
        );
        assert_eq!(
            source_paths(vec![file.clone()]).unwrap(),
            vec![PathBuf::from(file)]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_lifetime_is_between_an_hour_and_a_year() {
        let now = Utc::now();
        assert_eq!(expiry(None, now), Ok(None));
        assert_eq!(expiry(Some(24), now), Ok(Some(now + TimeDelta::hours(24))));
        assert!(expiry(Some(MAX_TTL_HOURS), now).is_ok());
        for hours in [0, -1, MAX_TTL_HOURS + 1, i64::MAX, i64::MIN] {
            // Never a panic, whatever the webview sends.
            assert_eq!(expiry(Some(hours), now).unwrap_err().code, "invalid_input");
        }
    }

    #[test]
    fn a_download_limit_of_zero_is_refused() {
        assert_eq!(max_downloads(None), Ok(None));
        assert_eq!(max_downloads(Some(1)), Ok(Some(1)));
        assert_eq!(max_downloads(Some(0)).unwrap_err().code, "invalid_input");
    }

    #[test]
    fn an_empty_password_means_none_and_a_huge_one_is_refused() {
        assert_eq!(password(None), Ok(None));
        assert_eq!(password(Some(String::new())), Ok(None));
        assert_eq!(password(Some("pw".into())), Ok(Some("pw".into())));
        // Characters, not bytes: a long passphrase in Chinese is fine.
        assert!(password(Some("密".repeat(MAX_PASSWORD_CHARS))).is_ok());
        assert!(password(Some("x".repeat(MAX_PASSWORD_CHARS + 1))).is_err());
    }

    #[test]
    fn an_openlist_share_takes_no_password() {
        let now = Utc::now();
        let refused = share_policy(
            ShareMode::CloudArchive,
            None,
            None,
            false,
            Some("pw".into()),
            now,
        );
        assert_eq!(refused.unwrap_err().code, "invalid_input");

        let (policy, plain) = share_policy(
            ShareMode::P2pSeeding,
            Some(1),
            Some(3),
            true,
            Some("pw".into()),
            now,
        )
        .unwrap();
        assert_eq!(policy.expires_at, Some(now + TimeDelta::hours(1)));
        assert_eq!(policy.max_downloads, Some(3));
        assert!(policy.burn_after_read);
        // Hashed by the caller, after validation.
        assert_eq!(policy.password_hash, None);
        assert_eq!(plain.as_deref(), Some("pw"));
    }

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(display_name("  Mia's iPhone "), Ok("Mia's iPhone".into()));
        assert!(display_name("   ").is_err());
        assert!(display_name(&"x".repeat(MAX_NAME_CHARS + 1)).is_err());
    }

    #[test]
    fn only_phones_pair_through_the_bridge() {
        assert!(bridge_platform(DevicePlatform::Ios).is_ok());
        assert!(bridge_platform(DevicePlatform::Android).is_ok());
        assert_eq!(
            bridge_platform(DevicePlatform::Windows).unwrap_err().code,
            "device_kind_mismatch"
        );
    }

    #[test]
    fn diagnostics_go_to_a_zip_outside_the_data_folder() {
        let dir = scratch_dir("diag");
        let data = dir.join("data");
        let out = dir.join("out");
        std::fs::create_dir_all(data.join("logs")).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let at = |path: PathBuf| diagnostics_destination(&path.to_string_lossy(), &data);

        assert_eq!(at(out.join("lightning.zip")), Ok(out.join("lightning.zip")));
        assert!(at(out.join("LIGHTNING.ZIP")).is_ok());
        assert!(diagnostics_destination("lightning.zip", &data).is_err());
        assert!(at(out.join("config.toml")).is_err());
        assert!(at(out.join("no-extension")).is_err());
        assert_eq!(
            at(dir.join("missing").join("a.zip")).unwrap_err().code,
            "file_not_found"
        );
        assert!(at(data.join("a.zip")).is_err());
        assert!(at(data.join("logs").join("a.zip")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn valid_config() -> AppConfig {
        AppConfig {
            device_name: "Studio".into(),
            download_dir: std::env::temp_dir(),
            ..Default::default()
        }
    }

    #[test]
    fn the_stored_config_is_valid_against_itself() {
        let stored = valid_config();
        assert_eq!(config(&stored.clone(), &stored), Ok(()));
    }

    #[test]
    fn a_value_that_is_already_saved_never_blocks_a_save() {
        // What a hand-edited or older config.toml may hold.
        let mut stored = valid_config();
        stored.device_name = "x".repeat(MAX_NAME_CHARS + 20);
        stored.locale = "fr-FR".into();
        stored.theme = "sepia".into();
        stored.download_dir = "./downloads".into();
        stored.clipboard.max_history = 0;
        stored.updater.mirror_prefix = Some("http://mirror.example/".into());
        stored.updater.proxy_url = Some("127.0.0.1:7890".into());

        let mut incoming = stored.clone();
        incoming.native_vibrancy = !stored.native_vibrancy;
        assert_eq!(config(&incoming, &stored), Ok(()));
    }

    #[test]
    fn identities_cannot_be_changed_from_a_webview() {
        let stored = valid_config();
        let mut changed = stored.clone();
        changed.device_id = uuid::Uuid::new_v4();
        assert_eq!(
            config(&changed, &stored).unwrap_err().code,
            "invalid_config"
        );

        let mut changed = stored.clone();
        changed.telemetry.install_id = uuid::Uuid::new_v4();
        assert!(config(&changed, &stored).is_err());
    }

    #[test]
    fn settings_with_unusable_values_are_refused() {
        let stored = valid_config();
        let refused = |change: fn(&mut AppConfig)| {
            let mut incoming = stored.clone();
            change(&mut incoming);
            config(&incoming, &stored).is_err()
        };
        assert!(refused(|c| c.device_name = "  ".into()));
        assert!(refused(|c| c.locale = "fr-FR".into()));
        assert!(refused(|c| c.theme = "sepia".into()));
        assert!(refused(|c| c.download_dir = "downloads".into()));
        assert!(refused(|c| c.clipboard.max_history = 0));
        assert!(refused(
            |c| c.clipboard.max_history = MAX_CLIPBOARD_HISTORY + 1
        ));
    }

    #[test]
    fn updater_addresses_must_be_https() {
        let stored = valid_config();
        let accepted = |change: fn(&mut AppConfig)| {
            let mut incoming = stored.clone();
            change(&mut incoming);
            config(&incoming, &stored).is_ok()
        };
        assert!(accepted(
            |c| c.updater.mirror_prefix = Some("https://ghproxy.example/".into())
        ));
        // Empty is how the settings page clears a field.
        assert!(accepted(|c| c.updater.mirror_prefix = Some("  ".into())));
        assert!(!accepted(
            |c| c.updater.mirror_prefix = Some("http://ghproxy.example/".into())
        ));
        assert!(!accepted(
            |c| c.updater.mirror_prefix = Some("ghproxy.example".into())
        ));
        assert!(!accepted(|c| {
            c.updater.custom_endpoint_url = Some("http://updates.example/latest.json".into())
        }));
        assert!(accepted(|c| {
            c.updater.custom_endpoint_url = Some("https://updates.example/latest.json".into())
        }));
        assert!(accepted(
            |c| c.updater.proxy_url = Some("socks5://127.0.0.1:1080".into())
        ));
        assert!(accepted(
            |c| c.updater.proxy_url = Some("http://127.0.0.1:7890".into())
        ));
        assert!(!accepted(
            |c| c.updater.proxy_url = Some("127.0.0.1:7890".into())
        ));
        assert!(!accepted(
            |c| c.updater.proxy_url = Some("file:///etc/passwd".into())
        ));
    }

    #[test]
    fn oversized_text_arguments_are_refused() {
        assert!(ticket("lightning://v2/abc").is_ok());
        assert_eq!(ticket("  ").unwrap_err().code, "invalid_ticket");
        assert!(ticket(&"x".repeat(MAX_TICKET_BYTES + 1)).is_err());
        assert!(invite_code("lightning://invite/v1/abc").is_ok());
        assert_eq!(invite_code(" ").unwrap_err().code, "invalid_invite");
        assert!(invite_code(&"x".repeat(MAX_INVITE_BYTES + 1)).is_err());
        assert_eq!(optional_name("  ").unwrap(), "");
        assert_eq!(optional_name(" Pixel ").unwrap(), "Pixel");
        assert!(optional_name(&"x".repeat(MAX_NAME_CHARS + 1)).is_err());
        assert!(clipboard_text("hello").is_ok());
        assert!(clipboard_text(&"x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1)).is_err());
        assert_eq!(copy_kind(None).unwrap(), CopyKind::Private);
        assert_eq!(copy_kind(Some("private")).unwrap(), CopyKind::Private);
        assert_eq!(
            copy_kind(Some("own_share_link")).unwrap(),
            CopyKind::OwnShareLink
        );
        // Nothing else, not even a near miss: a new caller cannot sync by guessing a name.
        for other in ["", "share_link", "OWN_SHARE_LINK", "token", "sync"] {
            assert_eq!(copy_kind(Some(other)).unwrap_err().code, "invalid_input");
        }
    }

    #[test]
    fn a_start_folder_is_an_absolute_path_of_a_sane_length() {
        let here = std::env::temp_dir();
        assert_eq!(start_folder(here.to_str().unwrap()).unwrap(), here);
        assert!(start_folder("relative/dir").is_err());
        assert!(start_folder("").is_err());
        assert!(start_folder(&"/a".repeat(MAX_PROBE_PATH_BYTES)).is_err());
        assert!(start_folder("/tmp/a\0b").is_err());
    }
}
