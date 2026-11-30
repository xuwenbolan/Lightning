//! Reading and writing `config.toml`.
//!
//! The app cannot start without a config, and the file is edited by hand, written by older and
//! newer versions, and (0.1.0 wrote it in place) may have been cut short by a crash. So
//! [`AppConfig::load`] never fails on what the file contains:
//!
//! - missing fields take their defaults and unknown fields are ignored;
//! - a file that does not read as a whole is salvaged value by value, the original is kept
//!   next to it as `config.toml.bad-<time>`, and the caller is told what happened;
//! - a privacy switch the file does not state is off. Loading an existing file never turns
//!   clipboard recording, clipboard sync or telemetry on by default.
//!
//! Writes go to a temp file that is renamed into place, so they can no longer leave half a
//! file behind.

use super::{AppConfig, PRIVACY_TOGGLES};
use crate::util::write_private_atomic;
use chrono::Utc;
use serde::Serialize;
use std::path::{Path, PathBuf};
use tracing::warn;

const CONFIG_FILE: &str = "config.toml";

/// A damaged file larger than this is not searched for salvageable lines: each attempt
/// re-parses the text, and a real config has a few dozen lines.
const MAX_SALVAGE_LINES: usize = 1000;

/// A config as loaded, and what had to be done to get it.
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: AppConfig,
    /// `Some` when the file was damaged and the config is a reconstruction.
    pub recovery: Option<ConfigRecovery>,
}

/// What loading a damaged `config.toml` did. For the UI to tell the user: settings may have
/// changed, and privacy switches that could not be read are off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigRecovery {
    /// The file as it was found, kept for recovering values by hand. `None` when there was
    /// nothing worth keeping (an empty file) or the copy failed.
    pub backup_path: Option<PathBuf>,
    /// Settings whose value was there but unusable, as dotted keys (`bridge.port`). They are
    /// back at their defaults. Lines lost to a syntax error are not listed.
    pub reset_keys: Vec<String>,
    /// Nothing could be read: every setting is at its default and setup starts over.
    pub full_reset: bool,
}

/// How a file's text turned into a config.
struct Reading {
    config: AppConfig,
    /// `Some` when the file was damaged.
    damage: Option<Damage>,
    /// The file on disk lacks a value that was generated for it (an id), which has to be
    /// written down to stay the same.
    rewrite: bool,
}

struct Damage {
    reset_keys: Vec<String>,
    full_reset: bool,
}

impl AppConfig {
    /// Load the config, creating the file on first run. Never fails on the file's contents;
    /// see the module docs. The `Result` is kept for existing callers.
    pub fn load_or_default(data_dir: &Path) -> anyhow::Result<Self> {
        Ok(Self::load(data_dir).config)
    }

    /// Load the config, creating the file on first run, and report whether it had to be
    /// recovered from a damaged file.
    pub fn load(data_dir: &Path) -> LoadedConfig {
        let path = data_dir.join(CONFIG_FILE);
        let raw = match std::fs::read(&path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let config = Self::default();
                config.save_or_warn(data_dir);
                return LoadedConfig {
                    config,
                    recovery: None,
                };
            }
            Err(err) => return Self::load_unreadable(data_dir, &path, &err),
        };

        let Reading {
            config,
            damage,
            rewrite,
        } = read_config(&raw);
        let Some(damage) = damage else {
            if rewrite {
                // Otherwise an id that was generated for a missing field would be a
                // different one on every launch.
                config.save_or_warn(data_dir);
            } else {
                restrict_to_owner(&path);
            }
            return LoadedConfig {
                config,
                recovery: None,
            };
        };

        // An empty file holds nothing to go back to.
        let worth_keeping = !raw.trim().is_empty();
        let backup_path = if worth_keeping {
            back_up(&path, BackUp::Copy)
        } else {
            None
        };
        // Key names only. The parser's own message quotes the offending line, and lines in
        // this file hold credentials.
        warn!(
            full_reset = damage.full_reset,
            reset_keys = ?damage.reset_keys,
            backup = ?backup_path,
            "config.toml was damaged; recovered what could be read, privacy switches it does not state are off"
        );
        // The damaged file is the only copy of whatever could not be salvaged: replace it
        // only once it is safe elsewhere. Failing that, this run uses the recovered config
        // and the next start tries again.
        if backup_path.is_some() || !worth_keeping {
            config.save_or_warn(data_dir);
        }
        LoadedConfig {
            config,
            recovery: Some(ConfigRecovery {
                backup_path,
                reset_keys: damage.reset_keys,
                full_reset: damage.full_reset,
            }),
        }
    }

    /// The file exists but cannot be read at all (permissions, a failing disk). Its contents
    /// may be fine, so it is moved aside rather than overwritten, and the app starts from
    /// defaults.
    fn load_unreadable(data_dir: &Path, path: &Path, err: &std::io::Error) -> LoadedConfig {
        let backup_path = back_up(path, BackUp::Move);
        warn!(%err, backup = ?backup_path, "config.toml cannot be read; starting from defaults");
        let config = Self::recovery_defaults();
        if backup_path.is_some() {
            config.save_or_warn(data_dir);
        }
        LoadedConfig {
            config,
            recovery: Some(ConfigRecovery {
                backup_path,
                reset_keys: Vec::new(),
                full_reset: true,
            }),
        }
    }

    /// The config as it would load, without writing anything: no file is created, repaired
    /// or completed. For tools that look at a data directory another process owns (`lightning
    /// status` next to the running app).
    pub fn peek(data_dir: &Path) -> Self {
        match std::fs::read(data_dir.join(CONFIG_FILE)) {
            Ok(bytes) => read_config(&String::from_utf8_lossy(&bytes)).config,
            Err(_) => Self::recovery_defaults(),
        }
    }

    pub fn save(&self, data_dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(data_dir)?;
        let raw = toml::to_string_pretty(self)?;
        write_private_atomic(&data_dir.join(CONFIG_FILE), raw.as_bytes())?;
        Ok(())
    }

    /// Loading must not fail because the result could not be written back: the config in
    /// memory is good, and the next save tries again.
    fn save_or_warn(&self, data_dir: &Path) {
        if let Err(err) = self.save(data_dir) {
            warn!(%err, "could not write config.toml");
        }
    }
}

fn read_config(raw: &str) -> Reading {
    // What a crash in the middle of an in-place write leaves behind.
    if raw.trim().is_empty() {
        return Reading {
            config: AppConfig::recovery_defaults(),
            damage: Some(Damage {
                reset_keys: Vec::new(),
                full_reset: true,
            }),
            rewrite: true,
        };
    }

    if let (Ok(mut config), Ok(file)) =
        (toml::from_str::<AppConfig>(raw), raw.parse::<toml::Table>())
    {
        turn_off_unstated_privacy_toggles(&mut config, &file);
        let rewrite = !states_every_key(&file, &generated_keys());
        return Reading {
            config,
            damage: None,
            rewrite,
        };
    }

    // Not valid as a whole: bad syntax somewhere, or a value of the wrong type. Keep the
    // lines that parse, then the values that fit.
    let file = parse_what_parses(raw);
    let (config, reset_keys) = salvage(&file);
    Reading {
        config,
        damage: Some(Damage {
            reset_keys,
            full_reset: file.is_empty(),
        }),
        rewrite: true,
    }
}

fn to_table(config: &AppConfig) -> toml::Table {
    toml::Table::try_from(config).expect("the config serializes to a TOML table")
}

fn turn_off_unstated_privacy_toggles(config: &mut AppConfig, file: &toml::Table) {
    for toggle in PRIVACY_TOGGLES {
        let stated = file
            .get(toggle.section)
            .and_then(toml::Value::as_table)
            .is_some_and(|section| section.contains_key(toggle.key));
        if !stated {
            (toggle.turn_off)(config);
        }
    }
}

/// The keys whose default is made up on the spot (the ids). A file without one is completed,
/// or the value would be a different one on every launch. Any other key the file lacks reads
/// as the same default every time, so the file is left as it is: rewriting it from this
/// version's settings would drop whatever a newer version wrote into it.
fn generated_keys() -> toml::Table {
    fn differing(a: &toml::Table, b: &toml::Table) -> toml::Table {
        a.iter()
            .filter_map(|(key, ours)| match (ours, b.get(key)) {
                (toml::Value::Table(ours), Some(toml::Value::Table(theirs))) => {
                    let inner = differing(ours, theirs);
                    (!inner.is_empty()).then(|| (key.clone(), toml::Value::Table(inner)))
                }
                (ours, theirs) if Some(ours) != theirs => Some((key.clone(), ours.clone())),
                _ => None,
            })
            .collect()
    }
    differing(
        &to_table(&AppConfig::default()),
        &to_table(&AppConfig::default()),
    )
}

/// Whether `file` has a value for every key `canonical` has. Keys only in `file` (from a
/// newer version, or hand-written) do not matter, so such a file is left as it is.
fn states_every_key(file: &toml::Table, canonical: &toml::Table) -> bool {
    canonical
        .iter()
        .all(|(key, expected)| match (file.get(key), expected) {
            (Some(toml::Value::Table(found)), toml::Value::Table(expected)) => {
                states_every_key(found, expected)
            }
            (found, _) => found.is_some(),
        })
}

/// The settings that can still be read from text that is not valid TOML: drop the line the
/// parser stops at and try again, until what is left parses.
fn parse_what_parses(raw: &str) -> toml::Table {
    let mut lines: Vec<&str> = raw.lines().collect();
    if lines.len() > MAX_SALVAGE_LINES {
        return toml::Table::new();
    }
    while !lines.is_empty() {
        let text = lines.join("\n");
        let err = match text.parse::<toml::Table>() {
            Ok(table) => return table,
            Err(err) => err,
        };
        let Some(span) = err.span() else {
            break;
        };
        let at = span.start.min(text.len());
        let bad_line = text.as_bytes()[..at]
            .iter()
            .filter(|b| **b == b'\n')
            .count();
        let bad_line = bad_line.min(lines.len() - 1);
        // Without its `[section]` header the keys below it would be read as part of the
        // section above, so they go with it.
        let is_header = lines[bad_line].trim_start().starts_with('[');
        let mut end = bad_line + 1;
        if is_header {
            while end < lines.len() && !lines[end].trim_start().starts_with('[') {
                end += 1;
            }
        }
        lines.drain(bad_line..end);
    }
    toml::Table::new()
}

/// Build a config from a table that does not deserialize as a whole: start from the recovery
/// defaults and take over each value of `file` that the config accepts. Returns the config
/// and the dotted keys of the values that were refused.
fn salvage(file: &toml::Table) -> (AppConfig, Vec<String>) {
    let base = AppConfig::recovery_defaults();
    let mut working = to_table(&base);
    let mut leaves = Vec::new();
    collect_leaves(file, &working, &mut Vec::new(), &mut leaves);

    let mut refused = Vec::new();
    for (path, value) in leaves {
        let mut candidate = working.clone();
        set_at(&mut candidate, &path, value);
        if candidate.clone().try_into::<AppConfig>().is_ok() {
            working = candidate;
        } else {
            refused.push(path.join("."));
        }
    }
    refused.sort();
    // Every step above was checked, so this cannot fail; `base` is only there for the type.
    (working.try_into().unwrap_or(base), refused)
}

/// Every value in `file`, with its path. Tables are descended into only where the config has
/// a table too; anything else in that place is a single (wrong) value.
fn collect_leaves(
    file: &toml::Table,
    shape: &toml::Table,
    path: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, toml::Value)>,
) {
    for (key, value) in file {
        path.push(key.clone());
        match (value, shape.get(key)) {
            (toml::Value::Table(sub), Some(toml::Value::Table(sub_shape))) => {
                collect_leaves(sub, sub_shape, path, out);
            }
            _ => out.push((path.clone(), value.clone())),
        }
        path.pop();
    }
}

fn set_at(table: &mut toml::Table, path: &[String], value: toml::Value) {
    match path {
        [] => {}
        [key] => {
            table.insert(key.clone(), value);
        }
        [key, rest @ ..] => {
            if let Some(toml::Value::Table(sub)) = table.get_mut(key) {
                set_at(sub, rest, value);
            }
        }
    }
}

/// The copy of `config.toml` kept the first time 0.2.0 moves 0.1.0's `[openlist]` section
/// (and its password) out of the file. Restoring it (with 0.2.0 quit) gives the file back as
/// 0.1.0 wrote it, for going back to 0.1.0. Holds the password in clear text, so it is
/// owner-only like the config itself.
pub const PRE_MIGRATION_BACKUP: &str = "config.toml.0.1.bak";

/// Keep `config.toml` as it is now as [`PRE_MIGRATION_BACKUP`], once: an existing backup (or
/// anything else by that name) is never replaced, so it stays the file 0.1.0 wrote. `Ok(None)`
/// when there is no `config.toml` to copy (the config was handed over in memory).
pub(crate) fn back_up_before_migration(data_dir: &Path) -> std::io::Result<Option<PathBuf>> {
    let backup = data_dir.join(PRE_MIGRATION_BACKUP);
    // `symlink_metadata`: whatever is there, even a link, is left alone.
    if std::fs::symlink_metadata(&backup).is_ok() {
        return Ok(Some(backup));
    }
    let original = match std::fs::read(data_dir.join(CONFIG_FILE)) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    write_private_atomic(&backup, &original)?;
    Ok(Some(backup))
}

enum BackUp {
    /// Leave the original where it is until the repaired file replaces it.
    Copy,
    /// The original cannot be read, so it cannot be copied either.
    Move,
}

/// Keep the damaged file as `config.toml.bad-<time>` next to the original.
fn back_up(path: &Path, how: BackUp) -> Option<PathBuf> {
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let backup = path.with_file_name(format!("{CONFIG_FILE}.bad-{stamp}"));
    let done = match how {
        BackUp::Copy => std::fs::copy(path, &backup).map(drop),
        BackUp::Move => std::fs::rename(path, &backup),
    };
    match done {
        Ok(()) => {
            restrict_to_owner(&backup);
            Some(backup)
        }
        Err(err) => {
            warn!(%err, "could not keep a copy of the damaged config.toml");
            None
        }
    }
}

/// Files written by 0.1.0 are readable by everyone, and hold the OpenList password until it
/// has been moved into the secret store.
fn restrict_to_owner(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if meta.permissions().mode() & 0o077 != 0 {
            let owner_only = std::fs::Permissions::from_mode(0o600);
            if let Err(err) = std::fs::set_permissions(path, owner_only) {
                warn!(%err, "could not restrict config.toml to its owner");
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::LazyLock;
    use tempfile::tempdir;

    /// Exactly what 0.1.0 wrote: one with every optional setting filled in, one from a fresh
    /// install. Frozen; do not regenerate.
    fn baseline_full() -> &'static str {
        static TEXT: LazyLock<String> =
            LazyLock::new(|| unix_newlines(include_str!("fixtures/baseline_full.toml")));
        &TEXT
    }

    fn baseline_fresh() -> &'static str {
        static TEXT: LazyLock<String> =
            LazyLock::new(|| unix_newlines(include_str!("fixtures/baseline_fresh.toml")));
        &TEXT
    }

    /// A Windows checkout may hand the fixture files over with CRLF line endings. The tests
    /// edit the text by line, so they work on the form 0.1.0 actually wrote.
    fn unix_newlines(text: &str) -> String {
        text.replace("\r\n", "\n")
    }

    fn write(dir: &Path, text: &str) {
        std::fs::write(dir.join(CONFIG_FILE), text).unwrap();
    }

    fn on_disk(dir: &Path) -> String {
        std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap()
    }

    fn backups(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                name.starts_with("config.toml.bad-")
            })
            .collect()
    }

    #[test]
    fn files_written_by_0_1_0_load_unchanged() {
        let dir = tempdir().unwrap();

        write(dir.path(), baseline_full());
        let loaded = AppConfig::load(dir.path());
        assert_eq!(loaded.recovery, None);
        let cfg = loaded.config;
        assert_eq!(
            cfg.device_id.to_string(),
            "10000000-0000-4000-8000-000000000009"
        );
        assert_eq!(cfg.device_name, "Alice-PC");
        assert_eq!(cfg.locale, "zh-CN");
        assert!(cfg.onboarding_completed);
        assert_eq!(cfg.theme, "dark");
        assert_eq!(cfg.bridge.port, 53318);
        assert_eq!(
            cfg.network.custom_relay_url.as_deref(),
            Some("https://relay.example.com")
        );
        assert_eq!(
            cfg.legacy_openlist.as_ref().unwrap().endpoint_url,
            "https://alist.example.com/dav"
        );
        assert_eq!(cfg.legacy_openlist.as_ref().unwrap().password, "s3cret");
        assert_eq!(
            cfg.legacy_openlist.as_ref().unwrap().base_dir,
            "lightning-drop"
        );
        assert!(cfg.telemetry.enabled);
        assert_eq!(
            cfg.telemetry.install_id.to_string(),
            "10000000-0000-4000-8000-00000000000c"
        );
        assert!(cfg.clipboard.enabled);
        assert!(!cfg.clipboard.sync_with_trusted_devices);
        assert_eq!(cfg.clipboard.max_history, 50);
        // Added after 0.1.0 and privacy-sensitive: off until the user turns it on.
        assert!(!cfg.privacy.share_identity);
        // Presence for People stays as 0.1.0 had it: it already answered contacts' pings.
        assert!(cfg.privacy.share_presence);
        assert_eq!(cfg.display_name, None);
        // Nothing generated was missing, so the file is left exactly as it was.
        assert_eq!(on_disk(dir.path()), baseline_full());

        write(dir.path(), baseline_fresh());
        let loaded = AppConfig::load(dir.path());
        assert_eq!(loaded.recovery, None);
        assert!(!loaded.config.onboarding_completed);
        assert!(loaded.config.clipboard.enabled);
        assert!(loaded.config.clipboard.sync_with_trusted_devices);
        assert!(!loaded.config.telemetry.enabled);
        assert_eq!(loaded.config.network.custom_relay_url, None);
        assert!(loaded.config.privacy.share_presence);
        assert_eq!(on_disk(dir.path()), baseline_fresh());
    }

    #[test]
    fn peek_reads_without_writing() {
        let dir = tempdir().unwrap();
        let config = AppConfig::peek(dir.path());
        assert!(!config.clipboard.enabled, "nothing stated, nothing shared");
        assert!(backups(dir.path()).is_empty());
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());

        let damaged = "device_name = \"Peeked\"\nbridge = [broken\n";
        write(dir.path(), damaged);
        assert_eq!(AppConfig::peek(dir.path()).device_name, "Peeked");
        assert_eq!(on_disk(dir.path()), damaged);
        assert!(backups(dir.path()).is_empty());
    }

    #[test]
    fn first_run_creates_the_file() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("not-there-yet");
        let first = AppConfig::load(&data_dir);
        assert_eq!(first.recovery, None);
        // A new install starts with the ordinary defaults.
        assert!(first.config.clipboard.enabled);
        assert!(first.config.privacy.share_identity);

        let second = AppConfig::load(&data_dir);
        assert_eq!(second.recovery, None);
        assert_eq!(second.config.device_id, first.config.device_id);
        assert_eq!(
            second.config.telemetry.install_id,
            first.config.telemetry.install_id
        );
    }

    #[test]
    fn unknown_fields_are_ignored_and_kept_in_the_file() {
        let dir = tempdir().unwrap();
        let newer = format!(
            "{}future_flag = true\n\n[appearance]\naccent = \"teal\"\n",
            baseline_full()
        )
        .replace("[bridge]\n", "[bridge]\nupnp = true\n");
        write(dir.path(), &newer);

        let loaded = AppConfig::load(dir.path());
        assert_eq!(loaded.recovery, None);
        assert_eq!(loaded.config.device_name, "Alice-PC");
        assert_eq!(loaded.config.bridge.port, 53318);
        // Merely opening a newer version's file must not strip that version's settings.
        assert_eq!(on_disk(dir.path()), newer);
    }

    /// `clipboard.sync_via_openlist` was in 0.1.0's file but never did anything and is gone.
    /// A file that has it, even switched on, still loads as it is, and a save drops it.
    #[test]
    fn the_removed_openlist_clipboard_switch_is_ignored() {
        let dir = tempdir().unwrap();
        let old = baseline_full().replace("sync_via_openlist = false", "sync_via_openlist = true");
        assert_ne!(old, baseline_full());
        write(dir.path(), &old);

        let loaded = AppConfig::load(dir.path());
        assert_eq!(loaded.recovery, None);
        assert_eq!(loaded.config.device_name, "Alice-PC");
        assert!(loaded.config.clipboard.enabled);
        assert!(!loaded.config.clipboard.sync_with_trusted_devices);
        assert_eq!(on_disk(dir.path()), old);

        loaded.config.save(dir.path()).unwrap();
        assert!(!on_disk(dir.path()).contains("sync_via_openlist"));
        assert_eq!(AppConfig::load(dir.path()).recovery, None);
    }

    #[test]
    fn a_file_missing_fields_loads_and_is_completed_once() {
        let dir = tempdir().unwrap();
        // As if written before `native_vibrancy`, the updater and the ids existed.
        let older: String = baseline_full()
            .lines()
            .filter(|l| {
                !l.starts_with("native_vibrancy")
                    && !l.starts_with("device_id")
                    && !l.starts_with("install_id")
                    && !l.starts_with("[updater]")
                    && !l.starts_with("auto_check_and_download")
            })
            .map(|l| format!("{l}\n"))
            .collect();
        write(dir.path(), &older);

        let first = AppConfig::load(dir.path());
        assert_eq!(first.recovery, None, "a missing field is not damage");
        assert_eq!(first.config.device_name, "Alice-PC");
        assert!(first.config.native_vibrancy);
        assert!(first.config.updater.auto_check_and_download);
        // What the file does say is kept.
        assert!(first.config.telemetry.enabled);
        assert!(first.config.clipboard.enabled);
        assert_eq!(first.config.clipboard.max_history, 50);

        // The generated ids were written back, so they are the same next time.
        let second = AppConfig::load(dir.path());
        assert_eq!(second.config.device_id, first.config.device_id);
        assert_eq!(
            second.config.telemetry.install_id,
            first.config.telemetry.install_id
        );
        assert!(on_disk(dir.path()).contains("native_vibrancy = true"));
        assert!(backups(dir.path()).is_empty());
    }

    #[test]
    fn a_partial_openlist_section_keeps_the_usual_folder() {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "[openlist]\nendpoint_url = \"https://alist.example.com/dav\"\n",
        );
        let cfg = AppConfig::load(dir.path()).config;
        assert_eq!(
            cfg.legacy_openlist.as_ref().unwrap().endpoint_url,
            "https://alist.example.com/dav"
        );
        // Not the empty string, which would mean the WebDAV root.
        assert_eq!(
            cfg.legacy_openlist.as_ref().unwrap().base_dir,
            "lightning-drop"
        );
    }

    #[test]
    fn an_empty_file_is_a_full_reset_with_privacy_switches_off() {
        let dir = tempdir().unwrap();
        write(dir.path(), "");

        let loaded = AppConfig::load(dir.path());
        let recovery = loaded.recovery.expect("an empty file is damage");
        assert!(recovery.full_reset);
        assert_eq!(recovery.backup_path, None);
        assert!(recovery.reset_keys.is_empty());
        let cfg = loaded.config;
        assert!(!cfg.clipboard.enabled);
        assert!(!cfg.clipboard.sync_with_trusted_devices);
        assert!(!cfg.telemetry.enabled);
        assert!(!cfg.onboarding_completed);

        // The repaired file is healthy and says the same thing next time.
        let again = AppConfig::load(dir.path());
        assert_eq!(again.recovery, None);
        assert_eq!(again.config.device_id, cfg.device_id);
        assert!(!again.config.clipboard.enabled);
        assert!(!again.config.clipboard.sync_with_trusted_devices);
    }

    #[test]
    fn a_file_cut_short_keeps_what_was_written() {
        let dir = tempdir().unwrap();
        // Cut in the middle of the OpenList password line.
        let cut = baseline_full().find("password = \"s3").unwrap() + "password = \"s3".len();
        let truncated = &baseline_full()[..cut];
        write(dir.path(), truncated);

        let loaded = AppConfig::load(dir.path());
        let recovery = loaded.recovery.expect("a truncated file is damage");
        assert!(!recovery.full_reset);
        let cfg = loaded.config;
        // Everything before the cut survived, including the identity.
        assert_eq!(
            cfg.device_id.to_string(),
            "10000000-0000-4000-8000-000000000009"
        );
        assert_eq!(cfg.device_name, "Alice-PC");
        assert!(cfg.onboarding_completed);
        assert_eq!(cfg.bridge.port, 53318);
        assert_eq!(cfg.legacy_openlist.as_ref().unwrap().username, "alice");
        // The half-written line and everything after it are gone ...
        assert_eq!(cfg.legacy_openlist.as_ref().unwrap().password, "");
        // ... and the switches that were there are off, not back at "on".
        assert!(!cfg.clipboard.enabled);
        assert!(!cfg.clipboard.sync_with_trusted_devices);
        assert!(!cfg.telemetry.enabled);

        // The original is kept, byte for byte.
        let backup = recovery.backup_path.expect("backup written");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), truncated);
        assert_eq!(backups(dir.path()), vec![backup]);
        assert_eq!(AppConfig::load(dir.path()).recovery, None);
    }

    /// 0.1.0 wrote the file in place, so a crash could cut it anywhere. Wherever that is, the
    /// text still reads, and a switch is only ever on because its own line survived.
    #[test]
    fn a_file_cut_at_any_point_reads_and_never_turns_a_privacy_switch_on() {
        let full = baseline_full();
        let stated = |cut: usize, line: &str| {
            let end = full.find(line).unwrap() + line.len();
            cut >= end
        };
        for cut in (0..=full.len()).filter(|cut| full.is_char_boundary(*cut)) {
            let reading = read_config(&full[..cut]);
            let cfg = &reading.config;

            assert_eq!(
                cfg.clipboard.enabled,
                stated(cut, "[clipboard]\nenabled = true"),
                "clipboard recording at cut {cut}"
            );
            assert_eq!(
                cfg.telemetry.enabled,
                stated(cut, "[telemetry]\nenabled = true"),
                "telemetry at cut {cut}"
            );
            // Off in the file; the defaults (on) must never show through.
            assert!(!cfg.clipboard.sync_with_trusted_devices, "cut {cut}");

            // The identity survives as soon as its line is whole.
            if stated(cut, "device_id = \"10000000-0000-4000-8000-000000000009\"") {
                assert_eq!(
                    cfg.device_id.to_string(),
                    "10000000-0000-4000-8000-000000000009",
                    "cut {cut}"
                );
            }
        }
    }

    #[test]
    fn one_bad_line_costs_only_that_line() {
        let dir = tempdir().unwrap();
        let broken = baseline_full().replace("theme = \"dark\"", "theme = \"dark");
        write(dir.path(), &broken);

        let loaded = AppConfig::load(dir.path());
        assert!(loaded.recovery.is_some());
        let cfg = loaded.config;
        assert_eq!(cfg.theme, "system");
        assert_eq!(cfg.device_name, "Alice-PC");
        // Everything after the bad line is still read: these come last in the file.
        assert!(cfg.telemetry.enabled);
        assert!(cfg.clipboard.enabled);
        assert_eq!(cfg.clipboard.max_history, 50);
        assert_eq!(cfg.legacy_openlist.as_ref().unwrap().password, "s3cret");
    }

    #[test]
    fn a_broken_section_header_drops_that_section_only() {
        let dir = tempdir().unwrap();
        let broken = baseline_full().replace("[bridge]", "[bridge");
        write(dir.path(), &broken);

        let cfg = AppConfig::load(dir.path()).config;
        // The section's keys are not read into the section above it.
        assert_eq!(cfg.bridge.port, AppConfig::default().bridge.port);
        assert_eq!(cfg.shortcuts.quick_send, "Ctrl+Shift+L");
        assert_eq!(cfg.legacy_openlist.as_ref().unwrap().username, "alice");
        assert!(cfg.telemetry.enabled);
    }

    #[test]
    fn unusable_values_are_reset_one_by_one() {
        let dir = tempdir().unwrap();
        let bad_values = baseline_full()
            .replace("port = 53318", "port = \"lots\"")
            .replace(
                "device_id = \"10000000-0000-4000-8000-000000000009\"",
                "device_id = \"not-a-uuid\"",
            )
            .replace(
                "[clipboard]\nenabled = true",
                "[clipboard]\nenabled = \"yes\"",
            )
            // `updater` as a number instead of a section.
            .replace("[updater]\nauto_check_and_download = true\n\n", "")
            .replace("[shortcuts]", "updater = 5\n\n[shortcuts]");
        assert_ne!(bad_values, baseline_full());
        write(dir.path(), &bad_values);

        let loaded = AppConfig::load(dir.path());
        let recovery = loaded.recovery.expect("bad values are damage");
        assert!(!recovery.full_reset);
        assert_eq!(
            recovery.reset_keys,
            ["bridge.port", "clipboard.enabled", "device_id", "updater"]
        );
        let cfg = loaded.config;
        assert_eq!(cfg.bridge.port, AppConfig::default().bridge.port);
        assert!(cfg.updater.auto_check_and_download);
        // A privacy switch that cannot be read is off, whatever its normal default.
        assert!(!cfg.clipboard.enabled);
        // The rest of each section, and every other section, is untouched.
        assert!(cfg.bridge.enable_tls);
        assert_eq!(cfg.clipboard.max_history, 50);
        assert_eq!(cfg.device_name, "Alice-PC");
        assert!(cfg.telemetry.enabled);
        assert_eq!(cfg.legacy_openlist.as_ref().unwrap().password, "s3cret");

        let backup = recovery.backup_path.unwrap();
        assert_eq!(std::fs::read_to_string(backup).unwrap(), bad_values);
    }

    #[test]
    fn garbage_is_a_full_reset_and_never_fatal() {
        for garbage in [
            "\u{0}\u{1}\u{2}binary",
            "{ \"json\": true }",
            "= = =\n[[[\n",
            "   \n\t\n",
        ] {
            let dir = tempdir().unwrap();
            write(dir.path(), garbage);
            let loaded = AppConfig::load(dir.path());
            let recovery = loaded.recovery.expect("garbage is damage");
            assert!(recovery.full_reset, "{garbage:?}");
            assert!(!loaded.config.clipboard.enabled);
            assert!(!loaded.config.telemetry.enabled);
            assert!(AppConfig::load_or_default(dir.path()).is_ok());
        }

        // Not even valid UTF-8.
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(CONFIG_FILE), [0xff, 0xfe, 0x00, 0x80]).unwrap();
        assert!(AppConfig::load(dir.path()).recovery.unwrap().full_reset);
    }

    #[test]
    fn privacy_switches_the_file_does_not_state_are_off() {
        let dir = tempdir().unwrap();
        // A valid file whose clipboard and telemetry sections are simply not there.
        let without: String = baseline_full()
            .split("[telemetry]")
            .next()
            .unwrap()
            .to_string();
        write(dir.path(), &without);

        let loaded = AppConfig::load(dir.path());
        assert_eq!(loaded.recovery, None);
        assert!(!loaded.config.clipboard.enabled);
        assert!(!loaded.config.clipboard.sync_with_trusted_devices);
        assert!(!loaded.config.telemetry.enabled);
        // Non-privacy settings still get their ordinary defaults.
        assert_eq!(loaded.config.clipboard.max_history, 100);

        // What the user did choose is of course kept, on or off.
        write(dir.path(), baseline_full());
        let cfg = AppConfig::load(dir.path()).config;
        assert!(cfg.clipboard.enabled && cfg.telemetry.enabled);
        assert!(!cfg.clipboard.sync_with_trusted_devices);
    }

    #[test]
    fn save_replaces_the_file_whole_and_leaves_nothing_behind() {
        let dir = tempdir().unwrap();
        let mut cfg = AppConfig {
            device_name: "First".into(),
            ..Default::default()
        };
        cfg.save(dir.path()).unwrap();
        cfg.device_name = "Second".into();
        let backend = crate::StorageBackendConfig {
            id: uuid::Uuid::new_v4(),
            endpoint_url: "https://pan.example.com/dav".into(),
            ..Default::default()
        };
        cfg.storage.backends.push(backend.clone());
        cfg.storage.default = Some(backend.id);
        cfg.save(dir.path()).unwrap();

        let loaded = AppConfig::load(dir.path());
        assert_eq!(loaded.recovery, None);
        assert_eq!(loaded.config.device_name, "Second");
        assert_eq!(loaded.config.storage, cfg.storage);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [CONFIG_FILE], "no temp file left behind");
    }

    #[test]
    fn a_save_that_fails_leaves_the_previous_file_intact() {
        let dir = tempdir().unwrap();
        let mut cfg = AppConfig {
            device_name: "Good".into(),
            ..Default::default()
        };
        cfg.save(dir.path()).unwrap();
        let before = on_disk(dir.path());

        // Something is in the way of the temp file, so the write cannot even begin.
        std::fs::create_dir(dir.path().join("config.toml.tmp")).unwrap();
        cfg.device_name = "Never written".into();
        assert!(cfg.save(dir.path()).is_err());

        assert_eq!(on_disk(dir.path()), before);
        assert_eq!(AppConfig::load(dir.path()).config.device_name, "Good");
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let dir = tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE);

        AppConfig::default().save(dir.path()).unwrap();
        assert_eq!(mode(&path), 0o600);

        // A file 0.1.0 created is world-readable; loading it tightens it ...
        write(dir.path(), baseline_full());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        AppConfig::load(dir.path());
        assert_eq!(mode(&path), 0o600);

        // ... and so are the repaired file and the backup of a damaged one.
        write(
            dir.path(),
            &baseline_full().replace("port = 53318", "port = -1"),
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let recovery = AppConfig::load(dir.path()).recovery.unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&recovery.backup_path.unwrap()), 0o600);
    }

    /// Before 0.1.0's `[openlist]` section leaves the file, the file is kept once, owner-only,
    /// byte for byte; a backup that exists is never replaced.
    #[test]
    fn the_file_0_1_0_wrote_is_kept_once_before_the_migration() {
        let dir = tempdir().unwrap();
        // Nothing on disk: nothing to keep.
        assert_eq!(back_up_before_migration(dir.path()).unwrap(), None);

        write(dir.path(), baseline_full());
        let backup = back_up_before_migration(dir.path()).unwrap().unwrap();
        assert_eq!(backup, dir.path().join(PRE_MIGRATION_BACKUP));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), baseline_full());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // A later start (or a second migration after a crash) does not replace it with the
        // file as 0.2.0 rewrote it.
        AppConfig::default().save(dir.path()).unwrap();
        assert_eq!(
            back_up_before_migration(dir.path()).unwrap(),
            Some(backup.clone())
        );
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), baseline_full());
        assert!(!dir
            .path()
            .join(format!("{PRE_MIGRATION_BACKUP}.tmp"))
            .exists());
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_is_moved_aside_not_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE);
        write(dir.path(), baseline_full());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&path).is_ok() {
            // Running as root: permissions do not stop us, so there is nothing to test.
            return;
        }

        let loaded = AppConfig::load(dir.path());
        let recovery = loaded.recovery.expect("an unreadable file is damage");
        assert!(recovery.full_reset);
        assert!(!loaded.config.clipboard.enabled);

        // The original still exists, under the backup name, with its contents.
        let backup = recovery.backup_path.expect("moved aside");
        std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), baseline_full());
        assert_eq!(AppConfig::load(dir.path()).recovery, None);
    }
}
