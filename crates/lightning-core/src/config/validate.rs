//! Which settings can be saved.
//!
//! Settings come from free-text fields, hand edits and older versions. A value that cannot
//! work is refused when it is saved, with `invalid_config` and the dotted key of the setting
//! (`AppError::field`) so the UI can point at it; before this, such values were accepted and
//! then failed, or kept the app from starting, the next time they were used.

use super::AppConfig;
use crate::error::{AppError, ErrorCode};
use std::path::Path;

/// Longest device name: it becomes an mDNS label and a certificate name, and other people
/// see it in their device lists.
pub const MAX_DEVICE_NAME_CHARS: usize = 64;
/// Bounds of `clipboard.max_history`. Zero would empty the history on every copy.
pub const CLIPBOARD_HISTORY_RANGE: std::ops::RangeInclusive<usize> = 1..=5000;
/// Bounds of `bridge.port`. Port 0 picks a new random port on every start (phones lose the
/// desktop), and ports below 1024 need administrator rights on macOS and Linux.
pub const BRIDGE_PORT_RANGE: std::ops::RangeInclusive<u16> = 1024..=65535;

const LOCALES: &[&str] = &["auto", "zh-CN", "en-US"];
const THEMES: &[&str] = &["system", "light", "dark"];

/// One setting that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigIssue {
    /// Dotted key, as in the file: `network.custom_relay_url`.
    pub field: &'static str,
    /// English, for logs and as the UI's fallback text.
    pub message: String,
}

impl ConfigIssue {
    fn new(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }

    fn into_error(self) -> AppError {
        AppError::new(ErrorCode::InvalidConfig, self.message).for_field(self.field)
    }
}

impl AppConfig {
    /// Every setting of this config that cannot be used. Does not touch the network and
    /// creates nothing on disk.
    pub fn issues(&self) -> Vec<ConfigIssue> {
        let mut issues = Vec::new();
        let mut check = |issue: Option<ConfigIssue>| issues.extend(issue);

        check(device_name_issue(&self.device_name));
        check(one_of("locale", &self.locale, LOCALES));
        check(one_of("theme", &self.theme, THEMES));
        check(download_dir_issue(&self.download_dir));
        if !BRIDGE_PORT_RANGE.contains(&self.bridge.port) {
            check(Some(ConfigIssue::new(
                "bridge.port",
                format!(
                    "the LAN bridge port must be between {} and {}",
                    BRIDGE_PORT_RANGE.start(),
                    BRIDGE_PORT_RANGE.end()
                ),
            )));
        }
        if !CLIPBOARD_HISTORY_RANGE.contains(&self.clipboard.max_history) {
            check(Some(ConfigIssue::new(
                "clipboard.max_history",
                format!(
                    "the clipboard history must keep between {} and {} entries",
                    CLIPBOARD_HISTORY_RANGE.start(),
                    CLIPBOARD_HISTORY_RANGE.end()
                ),
            )));
        }
        check(
            self.network
                .relay_url()
                .err()
                .map(|err| ConfigIssue::new("network.custom_relay_url", err.message)),
        );
        check(telemetry_endpoint_issue(
            self.telemetry.endpoint_url.as_deref(),
        ));
        check(url_issue(
            "updater.custom_endpoint_url",
            self.updater.custom_endpoint_url.as_deref(),
            &["https", "http"],
        ));
        check(url_issue(
            "updater.mirror_prefix",
            self.updater.mirror_prefix.as_deref(),
            &["https", "http"],
        ));
        check(url_issue(
            "updater.proxy_url",
            self.updater.proxy_url.as_deref(),
            PROXY_SCHEMES,
        ));
        check(openlist_issue(self));
        issues
    }

    /// Refuse settings that cannot work before they are saved, with `invalid_config` and the
    /// key of the first unusable setting.
    pub fn validate(&self) -> Result<(), AppError> {
        match self.issues().into_iter().next() {
            Some(issue) => Err(issue.into_error()),
            None => Ok(()),
        }
    }

    /// [`AppConfig::validate`] for a change from `previous`, as Settings saves it.
    ///
    /// - The ids are not settings: a payload that would change `device_id` or
    ///   `telemetry.install_id` is refused. A partial payload filled in with defaults carries
    ///   new random ids, and saving it would make this desktop a stranger to every device
    ///   that trusts it.
    /// - A setting the change leaves as it was is not judged again: a value an earlier
    ///   version accepted (an `http://` OpenList address on the internet, a relay without a
    ///   scheme) must not keep the user from saving every other setting. Using that value
    ///   still fails, or is ignored and reported at startup.
    pub fn validate_change(&self, previous: &AppConfig) -> Result<(), AppError> {
        if self.device_id != previous.device_id {
            return Err(identity_changed("device_id"));
        }
        if self.telemetry.install_id != previous.telemetry.install_id {
            return Err(identity_changed("telemetry.install_id"));
        }
        // A config that cannot be written as JSON (a download folder that is not UTF-8)
        // cannot be compared key by key: then every key counts as changed.
        let new = serde_json::to_value(self).ok();
        let old = serde_json::to_value(previous).ok();
        let changed = |field: &str| {
            let pointer = format!("/{}", field.replace('.', "/"));
            match (&new, &old) {
                (Some(new), Some(old)) => new.pointer(&pointer) != old.pointer(&pointer),
                _ => true,
            }
        };
        match self.issues().into_iter().find(|issue| changed(issue.field)) {
            Some(issue) => Err(issue.into_error()),
            None => Ok(()),
        }
    }
}

fn identity_changed(field: &'static str) -> AppError {
    AppError::new(
        ErrorCode::InvalidConfig,
        "this id identifies the installation and cannot be changed; send the settings as \
         returned by the app, or only the keys that change",
    )
    .for_field(field)
}

const PROXY_SCHEMES: &[&str] = &["http", "https", "socks5", "socks5h"];

fn device_name_issue(name: &str) -> Option<ConfigIssue> {
    let trimmed = name.trim();
    let message = if trimmed.is_empty() {
        "the device name cannot be empty".to_owned()
    } else if trimmed.chars().count() > MAX_DEVICE_NAME_CHARS {
        format!("the device name can have at most {MAX_DEVICE_NAME_CHARS} characters")
    } else if trimmed.chars().any(char::is_control) {
        "the device name cannot contain control characters".to_owned()
    } else {
        return None;
    };
    Some(ConfigIssue::new("device_name", message))
}

fn one_of(field: &'static str, value: &str, allowed: &[&str]) -> Option<ConfigIssue> {
    (!allowed.contains(&value))
        .then(|| ConfigIssue::new(field, format!("must be one of {}", allowed.join(", "))))
}

fn download_dir_issue(dir: &Path) -> Option<ConfigIssue> {
    let message = if dir.as_os_str().is_empty() || !dir.is_absolute() {
        // A relative folder would depend on wherever the app happened to be started from.
        "the download folder must be a full path"
    } else if dir.exists() && !dir.is_dir() {
        "the download folder is a file, not a folder"
    } else if !dir.exists()
        && !dir
            .ancestors()
            .skip(1)
            .find(|ancestor| ancestor.exists())
            .is_some_and(Path::is_dir)
    {
        "the download folder cannot be created there"
    } else {
        return None;
    };
    Some(ConfigIssue::new("download_dir", message))
}

/// An optional address: blank means unset; anything else is a URL with one of `schemes`, a
/// host, and no user name or password in it (those would end up in logs and bundles).
fn url_issue(field: &'static str, value: Option<&str>, schemes: &[&str]) -> Option<ConfigIssue> {
    let raw = value.map(str::trim).filter(|s| !s.is_empty())?;
    let usable = reqwest::Url::parse(raw).is_ok_and(|url| {
        schemes.contains(&url.scheme())
            && url.host_str().is_some_and(|h| !h.is_empty())
            && url.username().is_empty()
            && url.password().is_none()
    });
    (!usable).then(|| {
        ConfigIssue::new(
            field,
            format!(
                "must be a {} URL with a host and without a user name or password",
                schemes.join("/")
            ),
        )
    })
}

/// Telemetry carries the install id, so it only goes over https (or to this machine, which
/// is what a local collector and the tests use).
fn telemetry_endpoint_issue(value: Option<&str>) -> Option<ConfigIssue> {
    const FIELD: &str = "telemetry.endpoint_url";
    if let Some(issue) = url_issue(FIELD, value, &["https", "http"]) {
        return Some(issue);
    }
    let url = reqwest::Url::parse(value.map(str::trim).filter(|s| !s.is_empty())?).ok()?;
    let host = url.host_str()?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    (url.scheme() == "http" && !loopback).then(|| {
        ConfigIssue::new(
            FIELD,
            "the telemetry server must use https:// (http:// only for this computer)",
        )
    })
}

impl super::TelemetryConfig {
    /// The server to send telemetry to: the configured address if it passes the settings
    /// check, otherwise none (a value from a hand-edited file is not trusted either).
    pub fn usable_endpoint(&self) -> Option<reqwest::Url> {
        let raw = self
            .endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        if telemetry_endpoint_issue(Some(raw)).is_some() {
            return None;
        }
        reqwest::Url::parse(raw).ok()
    }
}

/// The OpenList checks live with the backend; this only says which field they are about.
fn openlist_issue(config: &AppConfig) -> Option<ConfigIssue> {
    let openlist = &config.openlist;
    let message = |err: lightning_storage::StorageError| err.to_string();
    let err = openlist.validate().err()?;
    let without_proxy = lightning_storage::OpenListConfig {
        proxy_url: None,
        ..openlist.clone()
    };
    if without_proxy.validate().is_ok() {
        return Some(ConfigIssue::new("openlist.proxy_url", message(err)));
    }
    let without_site = lightning_storage::OpenListConfig {
        public_base_url: None,
        ..without_proxy
    };
    let field = if without_site.validate().is_ok() {
        "openlist.public_base_url"
    } else {
        "openlist.endpoint_url"
    };
    Some(ConfigIssue::new(field, message(err)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A config that passes, rooted in a real folder so the download folder check holds.
    fn valid(dir: &Path) -> AppConfig {
        AppConfig {
            device_name: "Desk".into(),
            download_dir: dir.join("Lightning"),
            ..Default::default()
        }
    }

    fn field_of(config: &AppConfig) -> Option<String> {
        config.validate().err().map(|err| {
            assert_eq!(err.code, ErrorCode::InvalidConfig);
            err.field.expect("every refusal names its field")
        })
    }

    #[test]
    fn every_unusable_setting_is_refused_with_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let base = valid(dir.path());
        assert_eq!(field_of(&base), None);
        let file = dir.path().join("a-file");
        std::fs::write(&file, b"x").unwrap();

        type Breakage = Box<dyn Fn(&mut AppConfig)>;
        let cases: Vec<(&str, Breakage)> = vec![
            ("device_name", Box::new(|c| c.device_name = "   ".into())),
            ("device_name", Box::new(|c| c.device_name = "a".repeat(65))),
            (
                "device_name",
                Box::new(|c| c.device_name = "Desk\nINFO".into()),
            ),
            ("locale", Box::new(|c| c.locale = "fr".into())),
            ("theme", Box::new(|c| c.theme = "neon".into())),
            (
                "download_dir",
                Box::new(|c| c.download_dir = "downloads".into()),
            ),
            (
                "download_dir",
                Box::new(|c| c.download_dir = PathBuf::new()),
            ),
            ("download_dir", {
                let file = file.clone();
                Box::new(move |c| c.download_dir = file.clone())
            }),
            ("download_dir", {
                let below_file = file.join("sub");
                Box::new(move |c| c.download_dir = below_file.clone())
            }),
            ("bridge.port", Box::new(|c| c.bridge.port = 0)),
            ("bridge.port", Box::new(|c| c.bridge.port = 80)),
            (
                "clipboard.max_history",
                Box::new(|c| c.clipboard.max_history = 0),
            ),
            (
                "clipboard.max_history",
                Box::new(|c| c.clipboard.max_history = 1_000_000),
            ),
            (
                "network.custom_relay_url",
                Box::new(|c| c.network.custom_relay_url = Some("relay.example.com".into())),
            ),
            (
                "telemetry.endpoint_url",
                Box::new(|c| c.telemetry.endpoint_url = Some("http://t.example.com".into())),
            ),
            (
                "telemetry.endpoint_url",
                Box::new(|c| c.telemetry.endpoint_url = Some("ftp://t.example.com".into())),
            ),
            (
                "updater.custom_endpoint_url",
                Box::new(|c| c.updater.custom_endpoint_url = Some("latest.json".into())),
            ),
            (
                "updater.mirror_prefix",
                Box::new(|c| {
                    c.updater.mirror_prefix = Some("https://user:pw@mirror.example.com".into())
                }),
            ),
            (
                "updater.proxy_url",
                Box::new(|c| c.updater.proxy_url = Some("127.0.0.1:7890".into())),
            ),
            (
                "openlist.endpoint_url",
                Box::new(|c| c.openlist.endpoint_url = "nas.local:5244/dav".into()),
            ),
            (
                "openlist.public_base_url",
                Box::new(|c| {
                    c.openlist.endpoint_url = "https://nas.example.com/dav".into();
                    c.openlist.public_base_url = Some("http://nas.example.com".into());
                }),
            ),
            (
                "openlist.proxy_url",
                Box::new(|c| {
                    c.openlist.endpoint_url = "https://nas.example.com/dav".into();
                    c.openlist.proxy_url = Some("::not a proxy::".into());
                }),
            ),
        ];
        for (field, break_it) in cases {
            let mut config = base.clone();
            break_it(&mut config);
            assert_eq!(field_of(&config).as_deref(), Some(field), "{config:?}");
        }

        // What these fields are allowed to be.
        let mut fine = base.clone();
        fine.locale = "zh-CN".into();
        fine.theme = "dark".into();
        fine.bridge.port = 1024;
        fine.clipboard.max_history = 1;
        fine.network.custom_relay_url = Some("  ".into());
        fine.telemetry.endpoint_url = Some("http://127.0.0.1:9000/collect".into());
        fine.updater.custom_endpoint_url = Some("https://example.com/latest.json".into());
        fine.updater.proxy_url = Some("socks5://127.0.0.1:1080".into());
        // A folder that does not exist yet is created on first use.
        fine.download_dir = dir.path().join("not/yet/there");
        assert_eq!(field_of(&fine), None);
    }

    #[test]
    fn a_change_may_not_touch_the_ids() {
        let dir = tempfile::tempdir().unwrap();
        let current = valid(dir.path());

        let mut new_device = current.clone();
        new_device.device_id = uuid::Uuid::new_v4();
        let err = new_device.validate_change(&current).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("device_id"));

        let mut new_install = current.clone();
        new_install.telemetry.install_id = uuid::Uuid::new_v4();
        let err = new_install.validate_change(&current).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("telemetry.install_id"));

        current.validate_change(&current).unwrap();
    }

    /// A download folder whose name is not UTF-8 cannot be put into JSON; the comparison
    /// must not then conclude that nothing changed.
    #[cfg(unix)]
    #[test]
    fn a_config_that_is_not_json_is_still_checked() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let mut previous = valid(dir.path());
        previous.download_dir = dir
            .path()
            .join(std::ffi::OsStr::from_bytes(b"Lightning-\xff"));
        let mut broken = previous.clone();
        broken.bridge.port = 0;
        let err = broken.validate_change(&previous).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("bridge.port"));
    }

    #[test]
    fn an_unusable_value_from_before_only_blocks_a_change_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut previous = valid(dir.path());
        previous.network.custom_relay_url = Some("relay.example.com".into());
        previous.bridge.port = 0;

        let mut other_setting = previous.clone();
        other_setting.theme = "dark".into();
        other_setting.validate_change(&previous).unwrap();

        let mut other_typo = previous.clone();
        other_typo.network.custom_relay_url = Some("relay2.example.com".into());
        let err = other_typo.validate_change(&previous).unwrap_err();
        assert_eq!(err.field.as_deref(), Some("network.custom_relay_url"));

        let mut fixed = previous.clone();
        fixed.bridge.port = 53318;
        fixed.validate_change(&previous).unwrap();
    }
}
