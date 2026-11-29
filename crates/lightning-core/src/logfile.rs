//! The log files and the console log.
//!
//! Logs record what remote peers send (names, reasons, error texts), so both writers here
//! are built to survive hostile input:
//! - a day's file stops growing at [`MAX_FILE_BYTES`] (one marker line says so), and an
//!   event longer than [`MAX_EVENT_BYTES`] is replaced by a fixed line, so a peer that
//!   floods the log costs at most a bounded amount of disk;
//! - the console writer escapes control characters, so a newline or a terminal escape in
//!   a remote string cannot forge log lines or repaint the terminal. The file is JSON,
//!   whose encoder already escapes them.
//!
//! Old files are removed by age and total size ([`prune_logs`]), at startup and by the
//! housekeeping loop.

use chrono::{NaiveDate, Utc};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// File names are `lightning.log.YYYY-MM-DD` (UTC), as the earlier appender wrote them.
pub const LOG_FILE_PREFIX: &str = "lightning.log";
/// The most one day's file grows to.
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Longer events are dropped (and the drop is recorded).
pub const MAX_EVENT_BYTES: usize = 16 * 1024;
/// Files older than this are removed.
pub const MAX_LOG_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// All log files together are kept under this, oldest removed first.
pub const MAX_TOTAL_LOG_BYTES: u64 = 64 * 1024 * 1024;

/// Bytes kept free at the end of a day's file for the "limit reached" line.
const MARKER_ROOM: u64 = 512;

/// A log file per UTC day, with the size limits above. One event per `write` call, which is
/// how `tracing_appender::non_blocking` hands them over.
pub(crate) struct DailyLogFile {
    dir: PathBuf,
    today: Option<NaiveDate>,
    file: Option<File>,
    written: u64,
    full: bool,
}

impl DailyLogFile {
    pub(crate) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            today: None,
            file: None,
            written: 0,
            full: false,
        }
    }

    fn roll_to(&mut self, today: NaiveDate) -> io::Result<()> {
        if self.today == Some(today) && self.file.is_some() {
            return Ok(());
        }
        let path = log_file_path(&self.dir, today);
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        // Another process (the CLI next to the app) may be writing the same day's file.
        self.written = file.metadata().map(|m| m.len()).unwrap_or(0);
        self.full = self.written >= MAX_FILE_BYTES;
        self.file = Some(file);
        self.today = Some(today);
        Ok(())
    }

    fn write_event(&mut self, event: &[u8], today: NaiveDate) -> io::Result<()> {
        self.roll_to(today)?;
        if self.full {
            return Ok(());
        }
        let replacement;
        let mut line = event;
        if line.len() > MAX_EVENT_BYTES {
            replacement = format!(
                "{{\"timestamp\":\"{}\",\"level\":\"WARN\",\"fields\":{{\"message\":\"log event dropped: too long\",\"bytes\":{}}},\"target\":\"lightning_core::logfile\"}}\n",
                Utc::now().to_rfc3339(),
                line.len()
            );
            line = replacement.as_bytes();
        }
        let marker;
        // Room is kept for the marker itself, so the file never ends up over the limit.
        if self.written + line.len() as u64 + MARKER_ROOM > MAX_FILE_BYTES {
            self.full = true;
            marker = format!(
                "{{\"timestamp\":\"{}\",\"level\":\"WARN\",\"fields\":{{\"message\":\"log file size limit reached; nothing more is logged today\"}},\"target\":\"lightning_core::logfile\"}}\n",
                Utc::now().to_rfc3339()
            );
            line = marker.as_bytes();
        }
        let file = self.file.as_mut().expect("opened by roll_to");
        file.write_all(line)?;
        self.written += line.len() as u64;
        Ok(())
    }
}

impl Write for DailyLogFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_event(buf, Utc::now().date_naive())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.file.as_mut() {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

fn log_file_path(dir: &Path, day: NaiveDate) -> PathBuf {
    dir.join(format!("{LOG_FILE_PREFIX}.{}", day.format("%Y-%m-%d")))
}

/// The day of a log file from its name; `None` for files that are not log files.
fn log_file_day(name: &str) -> Option<NaiveDate> {
    let date = name.strip_prefix(LOG_FILE_PREFIX)?.strip_prefix('.')?;
    NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()
}

/// Remove log files older than `max_age` and, oldest first, as many more as it takes to
/// keep them all under `max_total` bytes. Today's file is never removed: it is open for
/// writing, and on Unix removing it would make everything logged after that vanish.
/// Returns how many files were removed.
pub fn prune_logs(dir: &Path, now: SystemTime, max_age: Duration, max_total: u64) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let today = chrono::DateTime::<Utc>::from(now).date_naive();
    let oldest_kept =
        chrono::DateTime::<Utc>::from(now.checked_sub(max_age).unwrap_or(SystemTime::UNIX_EPOCH))
            .date_naive();
    let mut logs: Vec<(NaiveDate, PathBuf, u64)> = entries
        .flatten()
        .filter_map(|entry| {
            let day = log_file_day(entry.file_name().to_str()?)?;
            let meta = entry.metadata().ok().filter(|m| m.is_file())?;
            Some((day, entry.path(), meta.len()))
        })
        .collect();
    logs.sort();

    let mut total: u64 = logs.iter().map(|(_, _, len)| len).sum();
    let mut removed = 0;
    for (day, path, len) in logs {
        if day >= today {
            break;
        }
        if day >= oldest_kept && total <= max_total {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
            removed += 1;
        }
    }
    removed
}

/// Console writer: one event per `write`, control characters escaped (the final newline
/// kept), long events cut.
pub(crate) struct SanitizedStderr;

/// The most of one event shown on the console.
const MAX_CONSOLE_EVENT_CHARS: usize = 4096;

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SanitizedStderr {
    type Writer = SanitizingWriter;

    fn make_writer(&'a self) -> Self::Writer {
        SanitizingWriter
    }
}

pub(crate) struct SanitizingWriter;

impl Write for SanitizingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let line = sanitize_console_event(&String::from_utf8_lossy(buf));
        io::stderr().lock().write_all(line.as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stderr().flush()
    }
}

/// One console event made safe to print: every control character other than tab becomes a
/// visible escape (`\n`, `\u{1b}`), then a single newline ends it.
pub(crate) fn sanitize_console_event(event: &str) -> String {
    let body = event.strip_suffix('\n').unwrap_or(event);
    let mut out = String::with_capacity(body.len() + 1);
    for (count, c) in body.chars().enumerate() {
        if count >= MAX_CONSOLE_EVENT_CHARS {
            out.push_str(" [cut]");
            break;
        }
        if c == '\t' || !c.is_control() {
            out.push(c);
        } else {
            out.extend(c.escape_default());
        }
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn a_remote_string_cannot_forge_console_lines_or_escape_sequences() {
        let attack = "peer said: ok\n2026-11-29T10:00:00Z  INFO trusted device added\x1b[2J\r\n";
        let shown = sanitize_console_event(attack);
        assert_eq!(shown.matches('\n').count(), 1, "{shown}");
        assert!(shown.ends_with('\n'));
        assert!(!shown.contains('\x1b'));
        assert!(!shown.contains('\r'));
        assert!(shown.contains("\\n2026-11-29"));
        assert!(shown.contains("\\u{1b}[2J"));

        let long = sanitize_console_event(&"x".repeat(100_000));
        assert!(long.len() < MAX_CONSOLE_EVENT_CHARS + 16);
    }

    #[test]
    fn a_flood_stops_at_the_daily_limit_and_oversized_events_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = DailyLogFile::new(dir.path());
        let today = day("2026-11-29");

        let huge = vec![b'a'; 16 * 1024 * 1024];
        file.write_event(&huge, today).unwrap();
        let path = log_file_path(dir.path(), today);
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("log event dropped: too long"));
        assert!(content.len() < 1024);

        let event = format!("{{\"fields\":{{\"message\":\"{}\"}}}}\n", "b".repeat(8000));
        for _ in 0..(MAX_FILE_BYTES as usize / event.len() + 100) {
            file.write_event(event.as_bytes(), today).unwrap();
        }
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(len <= MAX_FILE_BYTES, "{len}");
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.matches("size limit reached").count(), 1);
        // Every line is still one JSON object.
        for line in content.lines() {
            serde_json::from_str::<serde_json::Value>(line).unwrap();
        }

        // Small events fill the file to the brim; the marker still fits under the limit.
        let small_day = day("2026-12-01");
        let small = format!("{{\"fields\":{{\"message\":\"{}\"}}}}\n", "c".repeat(100));
        for _ in 0..(MAX_FILE_BYTES as usize / small.len() + 10) {
            file.write_event(small.as_bytes(), small_day).unwrap();
        }
        let small_path = log_file_path(dir.path(), small_day);
        let len = std::fs::metadata(&small_path).unwrap().len();
        assert!(len <= MAX_FILE_BYTES, "{len}");
        let content = std::fs::read_to_string(&small_path).unwrap();
        assert!(content.ends_with(
            "nothing more is logged today\"},\"target\":\"lightning_core::logfile\"}\n"
        ));

        // The next day starts a new file with room again.
        let tomorrow = day("2026-11-30");
        file.write_event(b"{\"fields\":{}}\n", tomorrow).unwrap();
        assert_eq!(
            std::fs::read_to_string(log_file_path(dir.path(), tomorrow)).unwrap(),
            "{\"fields\":{}}\n"
        );
    }

    #[test]
    fn old_and_excess_logs_are_pruned_but_never_today() {
        let dir = tempfile::tempdir().unwrap();
        let now: SystemTime = chrono::DateTime::parse_from_rfc3339("2026-11-29T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
            .into();
        let write = |name: &str, len: usize| std::fs::write(dir.path().join(name), vec![b'x'; len]);
        write("lightning.log.2026-11-01", 10).unwrap();
        write("lightning.log.2026-11-21", 10).unwrap();
        write("lightning.log.2026-11-25", 600).unwrap();
        write("lightning.log.2026-11-28", 300).unwrap();
        write("lightning.log.2026-11-29", 5000).unwrap();
        write("unrelated.txt", 10).unwrap();

        let listing = || {
            let mut names: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };

        // By age: the two older than seven days go.
        assert_eq!(prune_logs(dir.path(), now, MAX_LOG_AGE, u64::MAX), 2);
        assert_eq!(
            listing(),
            [
                "lightning.log.2026-11-25",
                "lightning.log.2026-11-28",
                "lightning.log.2026-11-29",
                "unrelated.txt"
            ]
        );
        // By size: oldest first until under the cap, but today's file stays even though
        // it alone is over it.
        assert_eq!(prune_logs(dir.path(), now, MAX_LOG_AGE, 1000), 2);
        assert_eq!(listing(), ["lightning.log.2026-11-29", "unrelated.txt"]);
    }
}
