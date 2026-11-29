//! File names that came from somewhere else, made safe to create on this machine.
//!
//! Every receive path (P2P collections, OpenList archives, zip entries, bridge uploads) gets
//! its names from the other side, and none of them may be trusted: a name can try to climb
//! out of the download folder, can be something Windows cannot create or silently rewrites
//! (`NUL.txt`, `report.pdf:hidden`, `evil.exe.`), can be longer than the file system allows,
//! or can simply be the name of a file the user already has.
//!
//! The helpers here are the one place that knows those rules:
//!
//! - [`sanitize_file_name`] turns one name into one that can be created as it is written;
//! - [`sanitize_relative_path`] does the same for a `/`-separated relative path and refuses
//!   absolute paths and `..`;
//! - [`unique_destination`] picks a name that is not taken yet (`report (2).pdf`). It reserves
//!   nothing: create the result with `create_new` (or `create_dir`) and ask again when that
//!   reports that the name exists;
//! - [`temp_sibling`] names the temporary file a download is written to before it is renamed
//!   into place, so a partial file never sits under a final name.
//!
//! The rules depend on the platform ([`NameRules`]). Both sets are compiled everywhere and
//! take the platform as a parameter, so the Windows rules are tested on every machine.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use thiserror::Error;
use uuid::Uuid;

/// Which platform's file-name rules apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameRules {
    /// Windows: reserved characters and device names, no trailing dot or space, at most 255
    /// UTF-16 units.
    Windows,
    /// Linux and macOS: anything but `/` and NUL, at most 255 bytes.
    Unix,
}

impl NameRules {
    /// The rules of the platform this build runs on.
    pub const LOCAL: NameRules = if cfg!(windows) {
        NameRules::Windows
    } else {
        NameRules::Unix
    };

    /// The length of `name` in the unit the platform limits: UTF-16 units on Windows (NTFS),
    /// bytes elsewhere. A name of 100 CJK characters is 100 units on Windows and 300 on Linux.
    fn units(self, name: &str) -> usize {
        match self {
            NameRules::Windows => name.encode_utf16().count(),
            NameRules::Unix => name.len(),
        }
    }

    fn char_units(self, c: char) -> usize {
        match self {
            NameRules::Windows => c.len_utf16(),
            NameRules::Unix => c.len_utf8(),
        }
    }
}

/// The longest name any supported file system takes, in the platform's unit.
pub const MAX_NAME_UNITS: usize = 255;

/// How many folders deep a relative path may go. Nothing real comes close; a path of
/// thousands of components is an attempt to exhaust something.
pub const MAX_PATH_DEPTH: usize = 128;

/// An extension longer than this is treated as part of the name when a name has to be
/// shortened or numbered: `notes.a very long sentence` has no extension worth keeping.
const MAX_EXTENSION_UNITS: usize = 16;

/// Why a relative path from the other side was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum UnsafePath {
    #[error("the path is empty")]
    Empty,
    #[error("the path is absolute")]
    Absolute,
    #[error("the path leaves its folder")]
    Traversal,
    #[error("the path is nested too deeply")]
    TooDeep,
}

/// One file or folder name, safe to create on this machine exactly as returned.
///
/// Nothing is ever refused: what cannot be used is replaced (`_`), so a transfer does not
/// fail after all its bytes arrived because of one awkward name. The result is never empty,
/// never `.` or `..`, has no path separator, fits the file system's name limit, and never
/// looks like a temporary name of an unfinished receive ([`is_temp_name`]), which a sweep
/// would delete. Applying it twice changes nothing.
pub fn sanitize_file_name(name: &str) -> String {
    sanitize_file_name_for(name, NameRules::LOCAL)
}

/// [`sanitize_file_name`] for input that names ONE file but may carry the path it came
/// from: a phone's upload (`C:\\fakepath\\photo.jpg`), the file name in a link. Only the
/// last component counts, whichever separator was used. Collections and archives, whose
/// names are relative paths on purpose, use [`sanitize_relative_path`] instead.
pub fn sanitize_leaf_name(name: &str) -> String {
    let leaf = name
        .split(['/', '\\'])
        .rev()
        .find(|part| !part.is_empty() && *part != "." && *part != "..")
        .unwrap_or_default();
    sanitize_file_name(leaf)
}

/// [`sanitize_file_name`] under the rules of a given platform.
pub fn sanitize_file_name_for(name: &str, rules: NameRules) -> String {
    let mut clean: String = name
        .chars()
        .map(|c| if is_unusable(c, rules) { '_' } else { c })
        .collect();
    if rules == NameRules::Windows {
        // Win32 drops trailing dots and spaces itself, so `evil.exe.` would be created as
        // `evil.exe`: a different name than the one that was checked and shown.
        clean.truncate(clean.trim_end_matches(['.', ' ']).len());
    }
    if clean.is_empty() {
        clean.push('_');
    } else if clean == "." || clean == ".." {
        clean = "_".repeat(clean.len());
    }
    if rules == NameRules::Windows && is_windows_device_name(&clean) {
        clean.insert(0, '_');
    }
    // A name that looks like an unfinished receive (`temp_sibling`) would be deleted by the
    // next sweep of the folder it is saved in.
    if is_temp_name(&clean) {
        clean.insert(0, '_');
    }
    fit(&clean, "", rules)
}

/// A relative path from the other side (`/`-separated, as collections and archives write it)
/// as a path that stays inside whatever folder it is joined to.
///
/// An absolute path or one with a `..` component is refused: there is no honest reason for
/// either, and guessing what was meant is how files end up outside the download folder.
/// Every remaining component goes through [`sanitize_file_name`]; `.` and empty components
/// are dropped.
pub fn sanitize_relative_path(raw: &str) -> Result<PathBuf, UnsafePath> {
    sanitize_relative_path_for(raw, NameRules::LOCAL)
}

/// [`sanitize_relative_path`] under the rules of a given platform.
pub fn sanitize_relative_path_for(raw: &str, rules: NameRules) -> Result<PathBuf, UnsafePath> {
    Ok(relative_components(raw)?
        .into_iter()
        .map(|component| sanitize_file_name_for(component, rules))
        .collect())
}

/// The components of a `/`-separated relative path, checked but not yet sanitised: refuses
/// what [`sanitize_relative_path`] refuses. For callers that need the sender's own spelling
/// of each folder, to tell two folders apart that sanitise to the same name.
pub fn relative_components(raw: &str) -> Result<Vec<&str>, UnsafePath> {
    if raw.starts_with('/') {
        return Err(UnsafePath::Absolute);
    }
    let mut components = Vec::new();
    for component in raw.split('/') {
        match component {
            "" | "." => {}
            // Checked on the raw text, before anything is replaced: a sanitiser that turned
            // `..` into something harmless would hide the attempt instead of refusing it.
            ".." => return Err(UnsafePath::Traversal),
            other => components.push(other),
        }
    }
    if components.is_empty() {
        return Err(UnsafePath::Empty);
    }
    if components.len() > MAX_PATH_DEPTH {
        return Err(UnsafePath::TooDeep);
    }
    Ok(components)
}

/// A path in `dir` for a file called `file_name` that nothing occupies yet: the name itself,
/// or `name (2).ext`, `name (3).ext`, ...
///
/// Nothing is reserved. Another writer can take the name a moment later, so create the
/// result with `create_new` (or link / rename without replacing) and call this again when
/// that fails with `AlreadyExists`. A symlink at a candidate counts as taken even when it
/// dangles, so a receive is never written through a link.
pub fn unique_destination(dir: &Path, file_name: &str) -> PathBuf {
    first_free(dir, &sanitize_file_name(file_name), true)
}

/// [`unique_destination`] for a folder: the number goes after the whole name (`v1.2 (2)`),
/// because a dot in a folder name does not start an extension.
pub fn unique_dir_destination(dir: &Path, dir_name: &str) -> PathBuf {
    first_free(dir, &sanitize_file_name(dir_name), false)
}

/// `name` as the `n`-th of several things with that name: `report (2).pdf`, or `photos (2)`
/// for a folder. For telling same-named items apart before anything touches the disk (two
/// selected files called `report.pdf`); [`unique_destination`] does it against a real folder.
pub fn numbered_name(name: &str, n: u32, is_dir: bool) -> String {
    let rules = NameRules::LOCAL;
    let suffix = format!(" ({n})");
    if is_dir {
        fit_parts(name, &suffix, "", rules)
    } else {
        fit(name, &suffix, rules)
    }
}

const TEMP_PREFIX: &str = ".lightning-";
const TEMP_SUFFIX: &str = ".part";
const TEMP_ID_LEN: usize = 12;

/// The temporary path to write `final_path` to before renaming it into place: in the same
/// folder (so the rename is atomic and never crosses volumes), hidden on Unix, different on
/// every call, and recognisable ([`is_temp_name`]) so leftovers of a crash can be found.
pub fn temp_sibling(final_path: &Path) -> PathBuf {
    let name = final_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let id = Uuid::new_v4().simple().to_string();
    let prefix = format!("{TEMP_PREFIX}{}-", &id[..TEMP_ID_LEN]);
    let rules = NameRules::LOCAL;
    let room = MAX_NAME_UNITS - rules.units(&prefix) - rules.units(TEMP_SUFFIX);
    let name = sanitize_file_name(&name);
    let kept = truncate_units(&name, room, rules);
    let temp_name = format!("{prefix}{kept}{TEMP_SUFFIX}");
    match final_path.parent() {
        Some(parent) => parent.join(temp_name),
        None => PathBuf::from(temp_name),
    }
}

/// Whether `name` is one [`temp_sibling`] made.
pub fn is_temp_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(TEMP_PREFIX) else {
        return false;
    };
    let Some(rest) = rest.strip_suffix(TEMP_SUFFIX) else {
        return false;
    };
    rest.len() > TEMP_ID_LEN
        && rest.is_char_boundary(TEMP_ID_LEN)
        && rest[..TEMP_ID_LEN].chars().all(|c| c.is_ascii_hexdigit())
        && rest[TEMP_ID_LEN..].starts_with('-')
}

/// Whether `path` is named like something [`temp_sibling`] returned: a download or upload
/// that was never finished. For sweeping up what a crash left behind.
pub fn is_temp_sibling(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_temp_name)
}

/// Remove what crashed receives left in `dir`: entries named by [`temp_sibling`] that nothing
/// has touched for `max_age`. Returns how many were removed. Best effort: whatever cannot be
/// read or removed is left for another time.
///
/// The age is what keeps this from deleting a temporary file another receive is writing
/// right now; pick it far longer than a write can pause (a day, not a minute).
pub fn sweep_stale_temps(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_temp_name) {
            continue;
        }
        let path = entry.path();
        // Never through a link: what is examined and removed is the entry itself.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let stale = meta
            .modified()
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age >= max_age);
        if !stale {
            continue;
        }
        let gone = if meta.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if gone.is_ok() {
            removed += 1;
        }
    }
    removed
}

fn is_unusable(c: char, rules: NameRules) -> bool {
    // Control characters are legal on Unix and never wanted: a newline in a file name breaks
    // every script and listing that meets it.
    if c == '/' || c.is_control() || is_direction_control(c) {
        return true;
    }
    rules == NameRules::Windows && matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*')
}

/// Characters that reorder the text around them when it is displayed. `photo<RLO>gpj.exe`
/// shows as `photoexe.jpg`; nothing legitimate needs them in a file name. The byte order
/// mark is invisible and makes two names look the same.
fn is_direction_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// Names Windows routes to a device whatever folder they are in and whatever extension
/// follows: `NUL`, `con.txt`, `COM1.tar.gz`, `aux .log`.
fn is_windows_device_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = base.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = upper.chars();
    let port: String = chars.by_ref().take(3).collect();
    let number = chars.next();
    (port == "COM" || port == "LPT")
        && chars.next().is_none()
        // The superscript digits count too: Windows treats `COM¹` like `COM1`.
        && number.is_some_and(|d| d.is_ascii_digit() || matches!(d, '\u{B9}' | '\u{B2}' | '\u{B3}'))
}

/// Where the extension of `name` starts, if it has one worth treating as such.
fn extension_start(name: &str, rules: NameRules) -> Option<usize> {
    let dot = name.rfind('.')?;
    // A leading dot makes a hidden file, not an extension.
    if dot == 0 || rules.units(&name[dot..]) > MAX_EXTENSION_UNITS {
        return None;
    }
    Some(dot)
}

/// The longest prefix of `text` that fits in `max` units, cut between characters.
fn truncate_units(text: &str, max: usize, rules: NameRules) -> &str {
    let mut used = 0;
    for (at, c) in text.char_indices() {
        used += rules.char_units(c);
        if used > max {
            return &text[..at];
        }
    }
    text
}

/// `name` with `suffix` put before its extension, shortened in the middle if the result
/// would be longer than a name may be. The extension survives, because it is what decides
/// how the file opens.
fn fit(name: &str, suffix: &str, rules: NameRules) -> String {
    let (stem, extension) = match extension_start(name, rules) {
        Some(dot) => name.split_at(dot),
        None => (name, ""),
    };
    fit_parts(stem, suffix, extension, rules)
}

fn fit_parts(stem: &str, suffix: &str, extension: &str, rules: NameRules) -> String {
    let fixed = rules.units(suffix) + rules.units(extension);
    let mut stem = truncate_units(stem, MAX_NAME_UNITS.saturating_sub(fixed), rules);
    if rules == NameRules::Windows && suffix.is_empty() && extension.is_empty() {
        // Cutting can expose a space or dot at the end, which Windows would drop.
        stem = stem.trim_end_matches(['.', ' ']);
    }
    if stem.is_empty() && suffix.is_empty() && extension.is_empty() {
        return "_".into();
    }
    format!("{stem}{suffix}{extension}")
}

fn occupied(path: &Path) -> bool {
    // `symlink_metadata`, not `exists`: a dangling link is something, and writing "to" it
    // would create its target somewhere else. When the answer cannot be had (no permission
    // to look), the name is treated as taken.
    !matches!(std::fs::symlink_metadata(path), Err(err) if err.kind() == std::io::ErrorKind::NotFound)
}

fn first_free(dir: &Path, name: &str, has_extension: bool) -> PathBuf {
    let mut probes = usize::MAX;
    pick_free(dir, name, has_extension, 2, &mut probes).0
}

/// The highest number a taken name is counted up to before a random one is used instead.
const MAX_NUMBER: u32 = 10_000;

/// The first name in `dir` that nothing occupies: `name` itself, else `name (n)` counting
/// from `from`. Each look at the file system uses up one of `probes`; when they are gone,
/// or the count reaches [`MAX_NUMBER`], a name with a random number is returned unchecked
/// (no one else has it, and the caller's `create_new` is the check). Returns the path and
/// the number to count from the next time this name is asked for in this folder.
fn pick_free(
    dir: &Path,
    name: &str,
    has_extension: bool,
    from: u32,
    probes: &mut usize,
) -> (PathBuf, u32) {
    let rules = NameRules::LOCAL;
    let candidate = dir.join(name);
    if probe_free(&candidate, probes) {
        return (candidate, from);
    }
    let numbered = |suffix: &str| {
        if has_extension {
            fit(name, suffix, rules)
        } else {
            fit_parts(name, suffix, "", rules)
        }
    };
    let mut n = from.max(2);
    while n < MAX_NUMBER {
        let candidate = dir.join(numbered(&format!(" ({n})")));
        n += 1;
        if probe_free(&candidate, probes) {
            return (candidate, n);
        }
        if *probes == 0 {
            break;
        }
    }
    // Ten thousand copies of one name: stop counting and use something that cannot be taken.
    let id = Uuid::new_v4().simple().to_string();
    (dir.join(numbered(&format!(" ({})", &id[..TEMP_ID_LEN]))), n)
}

/// Whether nothing occupies `candidate`, at the cost of one of `probes`; with none left the
/// answer is no, without looking.
fn probe_free(candidate: &Path, probes: &mut usize) -> bool {
    if *probes == 0 {
        return false;
    }
    *probes -= 1;
    !occupied(candidate)
}

/// How many looks at the file system one [`NamePicker`] may take, in all. Generous for any
/// real share (each item normally needs one or two) and a few seconds of work at most.
pub const NAME_PICKER_PROBES: usize = 1_000_000;

/// [`unique_destination`] for many items placed one after another, such as the entries of
/// one share or archive, at a cost that the other side cannot blow up.
///
/// Asked for the same name again and again, `unique_destination` counts from `(2)` every
/// time: a share of a hundred thousand entries called `a` costs billions of file-system
/// calls. The picker remembers, per folder and name, where it stopped counting, and it has
/// a budget ([`NAME_PICKER_PROBES`]) for the cases memory cannot help with (names that a
/// case-blind file system takes for one another). Once that is spent, every name gets a
/// random number without looking. Like `unique_destination`, it reserves nothing.
#[derive(Debug)]
pub struct NamePicker {
    /// Where counting resumes, per folder, name, and whether the number goes before an
    /// extension (a file) or at the end (a folder): `a.b (2)` says nothing about `a (2).b`.
    next: HashMap<(PathBuf, String, bool), u32>,
    probes_left: usize,
}

impl Default for NamePicker {
    fn default() -> Self {
        Self::with_budget(NAME_PICKER_PROBES)
    }
}

impl NamePicker {
    pub fn new() -> Self {
        Self::default()
    }

    /// A picker that looks at the file system at most `probes` times.
    pub fn with_budget(probes: usize) -> Self {
        Self {
            next: HashMap::new(),
            probes_left: probes,
        }
    }

    /// A free path in `dir` for a file called `file_name`, as [`unique_destination`].
    pub fn file(&mut self, dir: &Path, file_name: &str) -> PathBuf {
        self.pick(dir, file_name, true)
    }

    /// A free path in `dir` for a folder called `dir_name`, as [`unique_dir_destination`].
    pub fn dir(&mut self, dir: &Path, dir_name: &str) -> PathBuf {
        self.pick(dir, dir_name, false)
    }

    fn pick(&mut self, dir: &Path, name: &str, has_extension: bool) -> PathBuf {
        let name = sanitize_file_name(name);
        let key = (dir.to_path_buf(), name, has_extension);
        let from = self.next.get(&key).copied().unwrap_or(2);
        let (path, next) = pick_free(dir, &key.1, has_extension, from, &mut self.probes_left);
        self.next.insert(key, next);
        path
    }
}

#[cfg(test)]
mod tests {
    use super::NameRules::{Unix, Windows};
    use super::*;
    use tempfile::tempdir;

    fn win(name: &str) -> String {
        sanitize_file_name_for(name, Windows)
    }

    fn unix(name: &str) -> String {
        sanitize_file_name_for(name, Unix)
    }

    #[test]
    fn ordinary_names_are_left_alone() {
        for name in [
            "report.pdf",
            "IMG_0001.JPG",
            "archive.tar.gz",
            ".gitignore",
            "My Documents",
            "résumé (final).docx",
            "年度报告 2026.xlsx",
            "🎉 party.png",
            "a-b_c+d=e,f;g'h!i@j#k$l%m^n&o(p)q[r]s{t}u~v`w",
        ] {
            assert_eq!(win(name), name, "Windows rules changed {name:?}");
            assert_eq!(unix(name), name, "Unix rules changed {name:?}");
        }
    }

    #[test]
    fn characters_windows_cannot_store_are_replaced_there_only() {
        let cases = [
            ("What is this?.pdf", "What is this_.pdf"),
            ("a:b.txt", "a_b.txt"),
            ("report.pdf:hidden", "report.pdf_hidden"),
            ("a*b", "a_b"),
            ("say \"hi\"", "say _hi_"),
            ("<tag>", "_tag_"),
            ("pipe|line", "pipe_line"),
            ("back\\slash", "back_slash"),
            ("C:\\Windows\\system32", "C__Windows_system32"),
        ];
        for (name, expected) in cases {
            assert_eq!(win(name), expected);
            // All of these are ordinary names on Linux and macOS and stay what they were.
            assert_eq!(unix(name), name);
        }
    }

    #[test]
    fn separators_and_control_characters_are_replaced_everywhere() {
        for rules in [Windows, Unix] {
            let clean = |name| sanitize_file_name_for(name, rules);
            assert_eq!(clean("a/b"), "a_b");
            assert_eq!(clean("../../etc/passwd"), ".._.._etc_passwd");
            assert_eq!(clean("line\nbreak.txt"), "line_break.txt");
            assert_eq!(clean("nul\0byte"), "nul_byte");
            assert_eq!(clean("tab\there"), "tab_here");
            assert_eq!(clean("bell\u{7}"), "bell_");
            assert_eq!(clean("c1\u{85}control"), "c1_control");
        }
    }

    #[test]
    fn text_direction_overrides_cannot_disguise_an_extension() {
        // Displays as "photoexe.jpg" while being an .exe.
        let disguised = "photo\u{202E}gpj.exe";
        for rules in [Windows, Unix] {
            let clean = sanitize_file_name_for(disguised, rules);
            assert_eq!(clean, "photo_gpj.exe");
            assert!(!clean.chars().any(is_direction_control));
        }
        assert_eq!(unix("a\u{2066}b\u{2069}c"), "a_b_c");
        assert_eq!(unix("\u{FEFF}bom.txt"), "_bom.txt");
        // Joiners that scripts and emoji need are not touched.
        let family = "👨\u{200D}👩\u{200D}👧.png";
        assert_eq!(unix(family), family);
    }

    #[test]
    fn windows_device_names_are_defused_with_or_without_an_extension() {
        for name in [
            "CON",
            "con",
            "PRN",
            "AUX",
            "NUL",
            "nul.txt",
            "NUL.tar.gz",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt5.txt",
            "COM\u{B9}",
            "LPT\u{B3}.txt",
            "CONIN$",
            "conout$",
            "aux .txt",
        ] {
            let clean = win(name);
            assert!(!is_windows_device_name(&clean), "{name:?} -> {clean:?}");
            assert!(clean.starts_with('_'), "{name:?} -> {clean:?}");
            assert_eq!(
                unix(name),
                name,
                "a device name is an ordinary name on Unix"
            );
        }
        // Only the exact names are devices.
        for name in [
            "CONSOLE",
            "COM10",
            "COM",
            "LPT",
            "nullable.rs",
            "aux_data",
            "con-fig",
        ] {
            assert_eq!(win(name), name);
        }
    }

    #[test]
    fn trailing_dots_and_spaces_go_on_windows() {
        assert_eq!(win("evil.exe."), "evil.exe");
        assert_eq!(win("evil.exe "), "evil.exe");
        assert_eq!(win("name. . ."), "name");
        assert_eq!(win("trailing   "), "trailing");
        // What is left after trimming must not be a device name either.
        assert_eq!(win("NUL."), "_NUL");
        assert_eq!(win("con  "), "_con");
        // Leading ones are fine on Windows, and all of them are fine on Unix.
        assert_eq!(win("  leading"), "  leading");
        assert_eq!(win(".hidden"), ".hidden");
        assert_eq!(unix("evil.exe."), "evil.exe.");
        assert_eq!(unix("trailing "), "trailing ");
    }

    #[test]
    fn empty_and_dot_names_become_real_names() {
        for rules in [Windows, Unix] {
            let clean = |name| sanitize_file_name_for(name, rules);
            assert_eq!(clean(""), "_");
            assert_eq!(clean("."), "_");
        }
        assert_eq!(unix(".."), "__");
        // Only dots and spaces: nothing is left on Windows.
        assert_eq!(win(".."), "_");
        assert_eq!(win("..."), "_");
        assert_eq!(win(" . "), "_");
        assert_eq!(unix("..."), "...");
    }

    #[test]
    fn over_long_names_are_cut_by_bytes_or_utf16_units_and_keep_their_extension() {
        // 300 ASCII characters: too long everywhere.
        let ascii = format!("{}.pdf", "a".repeat(300));
        for rules in [Windows, Unix] {
            let clean = sanitize_file_name_for(&ascii, rules);
            assert_eq!(rules.units(&clean), MAX_NAME_UNITS);
            assert!(clean.ends_with(".pdf"));
        }

        // 100 CJK characters are 100 UTF-16 units and 300 bytes: fine on NTFS, too long for
        // Linux and macOS. Counting characters would let this through and the create fails.
        let cjk = format!("{}.txt", "报".repeat(100));
        assert_eq!(win(&cjk), cjk);
        let cut = unix(&cjk);
        assert!(cut.len() <= MAX_NAME_UNITS, "{} bytes", cut.len());
        assert!(cut.ends_with(".txt"));
        assert_eq!(cut.chars().filter(|c| *c == '报').count(), 83);

        // Emoji are four bytes and two UTF-16 units; a cut never lands inside one.
        let emoji = "🎉".repeat(200);
        let cut = unix(&emoji);
        assert_eq!(cut.chars().count(), 63);
        assert!(cut.chars().all(|c| c == '🎉'));
        let cut = win(&emoji);
        assert_eq!(cut.encode_utf16().count(), 254);

        // An "extension" that is really a sentence is not kept at the cost of the name.
        let no_extension = format!("{}.{}", "x".repeat(250), "y".repeat(50));
        assert_eq!(unix(&no_extension).len(), MAX_NAME_UNITS);

        // A cut that exposes a trailing space does not leave it there on Windows.
        let spaced = format!("{} {}", "a".repeat(254), "b".repeat(10));
        let cut = win(&spaced);
        assert_eq!(cut, "a".repeat(254));
    }

    #[test]
    fn sanitising_twice_changes_nothing() {
        let long = "长".repeat(400);
        for name in [
            "",
            ".",
            "..",
            "NUL",
            "nul.txt",
            "a?b*c",
            "evil.exe. ",
            "x\u{202E}y",
            "a/b\\c",
            long.as_str(),
            "COM1 .txt",
            "   ",
        ] {
            for rules in [Windows, Unix] {
                let once = sanitize_file_name_for(name, rules);
                assert_eq!(
                    sanitize_file_name_for(&once, rules),
                    once,
                    "{name:?} under {rules:?}"
                );
                assert!(!once.is_empty());
                assert!(once != "." && once != "..");
                assert!(!once.contains('/'));
                assert!(rules.units(&once) <= MAX_NAME_UNITS);
            }
        }
    }

    #[test]
    fn relative_paths_keep_their_folders() {
        let path = |raw| sanitize_relative_path_for(raw, Unix).unwrap();
        assert_eq!(path("a/b/c.txt"), PathBuf::from("a/b/c.txt"));
        assert_eq!(path("./a//b/./c.txt"), PathBuf::from("a/b/c.txt"));
        assert_eq!(path("folder/"), PathBuf::from("folder"));
        assert_eq!(
            sanitize_relative_path_for("docs/What?.pdf", Windows).unwrap(),
            PathBuf::from("docs").join("What_.pdf")
        );
        assert_eq!(
            sanitize_relative_path_for("docs/a:b.txt", Windows).unwrap(),
            PathBuf::from("docs").join("a_b.txt")
        );
    }

    #[test]
    fn traversal_and_absolute_paths_are_refused_not_repaired() {
        for rules in [Windows, Unix] {
            let path = |raw| sanitize_relative_path_for(raw, rules);
            assert_eq!(path("../escape.txt"), Err(UnsafePath::Traversal));
            assert_eq!(path("a/../../escape.txt"), Err(UnsafePath::Traversal));
            assert_eq!(path("a/b/.."), Err(UnsafePath::Traversal));
            assert_eq!(path(".."), Err(UnsafePath::Traversal));
            assert_eq!(path("/etc/passwd"), Err(UnsafePath::Absolute));
            assert_eq!(path("//server/share/x"), Err(UnsafePath::Absolute));
            assert_eq!(path(""), Err(UnsafePath::Empty));
            assert_eq!(path("."), Err(UnsafePath::Empty));
            assert_eq!(path(".//"), Err(UnsafePath::Empty));
        }
    }

    /// Whatever the input, the result has only plain components: joined to a folder it can
    /// never name something outside of it. Windows-style escapes are text on Unix and are
    /// neutralised on Windows.
    #[test]
    fn a_sanitised_path_never_leaves_its_folder() {
        use std::path::Component;
        let hostile = [
            "..\\..\\Windows\\system32\\evil.dll",
            "C:\\Users\\victim\\evil.txt",
            "C:/Users/victim/evil.txt",
            "C:evil.txt",
            "\\\\server\\share\\evil.txt",
            "\\evil.txt",
            "a/.. /b",
            "a/... /b",
            "a/..\u{0}/b",
            "a/ ../b",
            "~/.ssh/authorized_keys",
            "a/./b/./c",
        ];
        for raw in hostile {
            for rules in [Windows, Unix] {
                // Unix rules leave a backslash as text, as a Unix file system does; parsed
                // as a path on Windows it is a separator, so this check means nothing there.
                // (Windows only ever applies Windows rules; see the host check below.)
                if rules == Unix && cfg!(windows) {
                    continue;
                }
                let Ok(clean) = sanitize_relative_path_for(raw, rules) else {
                    continue;
                };
                for component in clean.components() {
                    assert!(
                        matches!(component, Component::Normal(_)),
                        "{raw:?} under {rules:?} gave {clean:?}"
                    );
                }
                if rules == Windows {
                    let text = clean.to_string_lossy();
                    assert!(!text.contains(':'), "{raw:?} kept a drive or stream");
                    for part in text.split(['/', '\\']) {
                        assert!(!part.ends_with(['.', ' ']), "{raw:?} gave {text:?}");
                    }
                }
            }
        }
        // The same checks, on what this machine's own path parser makes of the result.
        let root = Path::new("download");
        for raw in hostile {
            if let Ok(clean) = sanitize_relative_path(raw) {
                assert!(root.join(&clean).starts_with(root), "{raw:?}");
            }
        }
    }

    #[test]
    fn paths_nested_too_deeply_are_refused() {
        let deep = vec!["d"; MAX_PATH_DEPTH + 1].join("/");
        assert_eq!(sanitize_relative_path(&deep), Err(UnsafePath::TooDeep));
        let fine = vec!["d"; MAX_PATH_DEPTH].join("/");
        assert!(sanitize_relative_path(&fine).is_ok());
    }

    #[test]
    fn one_name_from_outside_keeps_only_its_last_component() {
        for (input, leaf) in [
            ("report.pdf", "report.pdf"),
            ("../../escaped.txt", "escaped.txt"),
            ("/etc/passwd", "passwd"),
            ("..\\..\\Windows\\win.ini", "win.ini"),
            ("C:\\fakepath\\photo.jpg", "photo.jpg"),
            ("dir/", "dir"),
            ("a/b\\c", "c"),
        ] {
            assert_eq!(
                sanitize_leaf_name(input),
                sanitize_file_name(leaf),
                "{input:?}"
            );
        }
        for nothing in ["", ".", "..", "/", "\\", "../.."] {
            let safe = sanitize_leaf_name(nothing);
            assert!(
                !safe.is_empty() && safe != "." && safe != "..",
                "{nothing:?}"
            );
        }
    }

    #[test]
    fn a_taken_name_gets_a_number_before_the_extension() {
        let dir = tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);

        assert_eq!(
            unique_destination(dir.path(), "report.pdf"),
            at("report.pdf")
        );
        std::fs::write(at("report.pdf"), b"first").unwrap();
        assert_eq!(
            unique_destination(dir.path(), "report.pdf"),
            at("report (2).pdf")
        );
        std::fs::write(at("report (2).pdf"), b"second").unwrap();
        assert_eq!(
            unique_destination(dir.path(), "report.pdf"),
            at("report (3).pdf")
        );

        std::fs::write(at("archive.tar.gz"), b"x").unwrap();
        assert_eq!(
            unique_destination(dir.path(), "archive.tar.gz"),
            at("archive.tar (2).gz")
        );
        std::fs::write(at(".env"), b"x").unwrap();
        assert_eq!(unique_destination(dir.path(), ".env"), at(".env (2)"));
        std::fs::write(at("README"), b"x").unwrap();
        assert_eq!(unique_destination(dir.path(), "README"), at("README (2)"));

        // A folder occupies its name like a file does, and takes its number at the very end.
        std::fs::create_dir(at("photos")).unwrap();
        assert_eq!(unique_destination(dir.path(), "photos"), at("photos (2)"));
        std::fs::create_dir(at("release v1.2")).unwrap();
        assert_eq!(
            unique_dir_destination(dir.path(), "release v1.2"),
            at("release v1.2 (2)")
        );
    }

    #[test]
    fn numbering_a_name_without_a_folder_to_check() {
        assert_eq!(numbered_name("report.pdf", 2, false), "report (2).pdf");
        assert_eq!(
            numbered_name("archive.tar.gz", 3, false),
            "archive.tar (3).gz"
        );
        assert_eq!(numbered_name("photos", 2, true), "photos (2)");
        assert_eq!(numbered_name("v1.2", 2, true), "v1.2 (2)");
        assert_eq!(numbered_name(".env", 2, false), ".env (2)");
        let long = "n".repeat(MAX_NAME_UNITS);
        assert!(NameRules::LOCAL.units(&numbered_name(&long, 2, true)) <= MAX_NAME_UNITS);
    }

    #[test]
    fn a_numbered_name_still_fits_and_keeps_its_extension() {
        let dir = tempdir().unwrap();
        let long = format!("{}.pdf", "n".repeat(MAX_NAME_UNITS - 4));
        std::fs::write(dir.path().join(&long), b"x").unwrap();
        let next = unique_destination(dir.path(), &long);
        let name = next.file_name().unwrap().to_str().unwrap();
        assert!(NameRules::LOCAL.units(name) <= MAX_NAME_UNITS);
        assert!(name.ends_with(" (2).pdf"), "{name}");
        assert!(!next.exists());
    }

    #[test]
    fn an_unsafe_name_cannot_steer_the_destination_out_of_its_folder() {
        let dir = tempdir().unwrap();
        for name in ["../escape.txt", "/etc/passwd", "a/b.txt", ".."] {
            let dest = unique_destination(dir.path(), name);
            assert_eq!(dest.parent(), Some(dir.path()), "{name:?} -> {dest:?}");
        }
    }

    /// The same name many times over costs a look or two each, not one per earlier copy.
    #[test]
    fn a_picker_does_not_count_from_the_start_for_every_copy() {
        let dir = tempdir().unwrap();
        let mut picker = NamePicker::with_budget(3 * 300);
        let mut made = Vec::new();
        for _ in 0..300 {
            let path = picker.file(dir.path(), "a.txt");
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            made.push(path.file_name().unwrap().to_str().unwrap().to_owned());
        }
        // Counting from (2) each time would have needed some 45 000 looks.
        assert_eq!(made[0], "a.txt");
        assert_eq!(made[1], "a (2).txt");
        assert_eq!(made[299], "a (300).txt");
        assert!(picker.probes_left > 0);
        // Folders are counted on their own, and the number goes at the end.
        assert_eq!(picker.dir(dir.path(), "v1.2"), dir.path().join("v1.2"));
    }

    /// Names a case-blind file system takes for one another each start counting at (2);
    /// the budget is what bounds that, after which names are random and never looked at.
    #[test]
    fn a_spent_picker_still_gives_names_no_one_has() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("x.bin"), b"taken").unwrap();
        let mut picker = NamePicker::with_budget(0);
        let mut seen = std::collections::HashSet::new();
        for _ in 0..50 {
            let path = picker.file(dir.path(), "x.bin");
            assert_eq!(path.parent(), Some(dir.path()));
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            assert!(name.starts_with("x (") && name.ends_with(").bin"), "{name}");
            assert!(!path.exists());
            assert!(seen.insert(name));
        }
        // An unsafe name is made safe before anything else happens.
        let mut picker = NamePicker::new();
        let path = picker.file(dir.path(), "../escape.txt");
        assert_eq!(path.parent(), Some(dir.path()));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_occupies_its_name_even_when_it_dangles() {
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let link = dir.path().join("notes.txt");
        // Dangling: `Path::exists` says there is nothing here, and a plain create would
        // follow the link and write the file into the other folder.
        std::os::unix::fs::symlink(outside.path().join("target.txt"), &link).unwrap();
        assert!(!link.exists());
        assert_eq!(
            unique_destination(dir.path(), "notes.txt"),
            dir.path().join("notes (2).txt")
        );
    }

    /// The contract in the docs: the helper reserves nothing, `create_new` decides.
    #[test]
    fn create_new_and_ask_again_gives_every_writer_its_own_file() {
        let dir = tempdir().unwrap();
        let mut made = Vec::new();
        for n in 0..5u8 {
            let path = loop {
                let candidate = unique_destination(dir.path(), "same.bin");
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&candidate)
                {
                    Ok(_) => break candidate,
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(err) => panic!("{err}"),
                }
            };
            std::fs::write(&path, [n]).unwrap();
            made.push(path);
        }
        let names: Vec<_> = made
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            names,
            [
                "same.bin",
                "same (2).bin",
                "same (3).bin",
                "same (4).bin",
                "same (5).bin"
            ]
        );
        for (n, path) in made.iter().enumerate() {
            assert_eq!(std::fs::read(path).unwrap(), [n as u8]);
        }
    }

    /// File systems that ignore case (and, on macOS, the way accents are composed) decide
    /// for themselves what "the same name" is. Asking the file system, instead of comparing
    /// strings, gets that right on every one of them.
    #[test]
    fn names_the_file_system_considers_equal_count_as_taken() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("Readme.md"), b"x").unwrap();
        let case_blind = dir.path().join("README.MD").exists();
        let dest = unique_destination(dir.path(), "README.MD");
        if case_blind {
            assert_eq!(dest, dir.path().join("README (2).MD"));
        } else {
            assert_eq!(dest, dir.path().join("README.MD"));
        }

        // "é" precomposed and as "e" + combining accent: one name on APFS, two elsewhere.
        std::fs::write(dir.path().join("caf\u{e9}.txt"), b"x").unwrap();
        let decomposed = "cafe\u{301}.txt";
        let same_to_fs = dir.path().join(decomposed).exists();
        let dest = unique_destination(dir.path(), decomposed);
        assert_eq!(dest == dir.path().join(decomposed), !same_to_fs);
        assert!(!dest.exists());
    }

    #[test]
    fn a_received_name_never_looks_like_an_unfinished_receive() {
        let temp_like = ".lightning-0123456789ab-report.pdf.part";
        for rules in [NameRules::Unix, NameRules::Windows] {
            let clean = sanitize_file_name_for(temp_like, rules);
            assert_eq!(clean, format!("_{temp_like}"));
            assert!(!is_temp_name(&clean));
            assert_eq!(sanitize_file_name_for(&clean, rules), clean);
        }
        let inside = sanitize_relative_path(&format!("photos/{temp_like}")).unwrap();
        assert!(!is_temp_sibling(&inside));
        assert_eq!(
            sanitize_leaf_name(&format!("C:\\x\\{temp_like}")),
            format!("_{temp_like}")
        );
        // What a sweep must still find is untouched by this: the names temp_sibling makes.
        assert!(is_temp_sibling(&temp_sibling(Path::new("/d/report.pdf"))));
    }

    #[test]
    fn temp_names_are_siblings_recognisable_and_never_repeat() {
        let dir = tempdir().unwrap();
        let final_path = dir.path().join("movie.mkv");
        let first = temp_sibling(&final_path);
        let second = temp_sibling(&final_path);
        assert_ne!(first, second);
        for temp in [&first, &second] {
            assert_eq!(temp.parent(), final_path.parent());
            let name = temp.file_name().unwrap().to_str().unwrap();
            assert!(is_temp_name(name), "{name}");
            assert!(name.starts_with('.'));
            assert!(name.contains("movie.mkv"));
            assert_ne!(*temp, final_path);
        }

        // The longest possible final name still gives a temp name the file system takes.
        let long = dir.path().join("x".repeat(MAX_NAME_UNITS));
        let temp = temp_sibling(&long);
        let name = temp.file_name().unwrap().to_str().unwrap();
        assert!(NameRules::LOCAL.units(name) <= MAX_NAME_UNITS);
        std::fs::write(&temp, b"fits").unwrap();

        assert!(is_temp_name(".lightning-0123456789ab-report.pdf.part"));
        for not_ours in [
            "report.pdf",
            "report.pdf.part",
            ".lightning-report.pdf.part",
            ".lightning-0123456789ab.part",
            ".lightning-0123456789zz-report.pdf.part",
            ".lightning-0123456789ab-report.pdf",
            ".lightning-报报报报-x.part",
        ] {
            assert!(!is_temp_name(not_ours), "{not_ours}");
        }
    }

    #[test]
    fn only_old_leftovers_with_our_names_are_swept() {
        let dir = tempdir().unwrap();
        let stale_file = temp_sibling(&dir.path().join("crashed.bin"));
        std::fs::write(&stale_file, b"partial").unwrap();
        let stale_dir = temp_sibling(&dir.path().join("download"));
        std::fs::create_dir(&stale_dir).unwrap();
        std::fs::write(stale_dir.join("inner.bin"), b"partial").unwrap();
        let users_file = dir.path().join("holiday.part");
        std::fs::write(&users_file, b"the user's own").unwrap();

        // Nothing is old enough yet: a receive that is running right now is left alone.
        assert_eq!(sweep_stale_temps(dir.path(), Duration::from_secs(3600)), 0);
        assert!(stale_file.exists() && stale_dir.exists());

        assert_eq!(sweep_stale_temps(dir.path(), Duration::ZERO), 2);
        assert!(!stale_file.exists());
        assert!(!stale_dir.exists());
        assert_eq!(std::fs::read(&users_file).unwrap(), b"the user's own");
        // A folder that does not exist is nothing to sweep, not an error.
        assert_eq!(
            sweep_stale_temps(&dir.path().join("missing"), Duration::ZERO),
            0
        );
    }

    #[cfg(unix)]
    #[test]
    fn sweeping_removes_a_link_not_what_it_points_to() {
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let precious = outside.path().join("precious");
        std::fs::create_dir(&precious).unwrap();
        std::fs::write(precious.join("keep.txt"), b"keep").unwrap();
        let link = temp_sibling(&dir.path().join("download"));
        std::os::unix::fs::symlink(&precious, &link).unwrap();

        sweep_stale_temps(dir.path(), Duration::ZERO);
        assert_eq!(std::fs::read(precious.join("keep.txt")).unwrap(), b"keep");
    }
}

/// Cases from lane B's stand-in for this module (OpenList, zip and uploads were written
/// against it), kept where they hold for these rules too.
#[cfg(test)]
mod receive_path_cases {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn nothing_that_leaves_the_folder_survives_a_file_name() {
        for hostile in [
            "../../escaped.txt",
            "/etc/passwd",
            "..\\..\\Windows\\win.ini",
            "C:\\Users\\me\\run.bat",
            "a/..",
        ] {
            for rules in [NameRules::Unix, NameRules::Windows] {
                let safe = sanitize_file_name_for(hostile, rules);
                assert!(!safe.contains('/'), "{hostile:?} -> {safe:?}");
                assert_ne!(safe, "..");
                if rules == NameRules::Windows {
                    assert!(!safe.contains('\\') && !safe.contains(':'), "{safe:?}");
                }
            }
        }
        for name in ["report.pdf", ".bashrc", "照片 2026.jpg"] {
            assert_eq!(sanitize_file_name(name), name);
        }
    }

    #[test]
    fn a_taken_name_gets_a_number_before_the_extension() {
        let dir = tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        assert_eq!(unique_destination(dir.path(), "a.txt"), at("a.txt"));
        std::fs::write(at("a.txt"), b"1").unwrap();
        assert_eq!(unique_destination(dir.path(), "a.txt"), at("a (2).txt"));
        std::fs::write(at("a (2).txt"), b"2").unwrap();
        assert_eq!(unique_destination(dir.path(), "a.txt"), at("a (3).txt"));
        std::fs::create_dir(at("photos")).unwrap();
        assert_eq!(
            unique_dir_destination(dir.path(), "photos"),
            at("photos (2)")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_counts_as_taken() {
        let dir = tempdir().unwrap();
        let link = dir.path().join("a.txt");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &link).unwrap();
        assert!(!link.exists(), "the link points nowhere");
        assert_eq!(
            unique_destination(dir.path(), "a.txt"),
            dir.path().join("a (2).txt")
        );
    }

    #[test]
    fn temp_names_are_siblings_and_never_repeat() {
        let final_path = Path::new("/downloads/sub/movie.mkv");
        let first = temp_sibling(final_path);
        let second = temp_sibling(final_path);
        assert_eq!(first.parent(), final_path.parent());
        assert_ne!(first, second);
        let name = first.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(".lightning-") && name.ends_with(".part"));
        assert!(is_temp_name(name));
        // Lane C's bridge sweeps by path.
        assert!(is_temp_sibling(&first));
        assert!(!is_temp_sibling(Path::new("/downloads/photo.jpg")));
        assert!(!is_temp_sibling(Path::new("/downloads/.lightning-.part")));
        assert!(!is_temp_sibling(Path::new("/downloads/photo.part")));
    }
}
