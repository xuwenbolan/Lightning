//! The Windows clipboard, read through clipboard-win (the crate arboard itself uses).

use super::too_large;
use crate::clipboard::Snapshot;
use clipboard_win::{formats, raw, Clipboard};

/// How often to retry opening the clipboard while another program has it open (5 ms apart).
const OPEN_ATTEMPTS: usize = 10;

pub(super) struct Reader {
    /// Present: the content must not be looked at by clipboard tools at all.
    exclude: Option<u32>,
    /// DWORD 0: not for the clipboard history / the cloud clipboard.
    history: Option<u32>,
    cloud: Option<u32>,
}

impl Reader {
    pub(super) fn open() -> Option<Self> {
        let format = |name: &str| raw::register_format(name).map(|f| f.get());
        Some(Self {
            exclude: format("ExcludeClipboardContentFromMonitorProcessing"),
            history: format("CanIncludeInClipboardHistory"),
            cloud: format("CanUploadToCloudClipboard"),
        })
    }

    /// `GetClipboardSequenceNumber`: changes on every write, costs nothing.
    pub(super) fn change_count(&mut self) -> Option<u64> {
        raw::seq_num().map(|n| u64::from(n.get()))
    }

    pub(super) fn read(&mut self) -> Option<Snapshot> {
        let before = raw::seq_num();
        let snapshot = match Clipboard::new_attempts(OPEN_ATTEMPTS) {
            Ok(open) => {
                let snapshot = self.read_open();
                drop(open);
                snapshot
            }
            // Another program has it open; look again next time.
            Err(_) => Snapshot::Unavailable,
        };
        if raw::seq_num() != before {
            // Replaced while we looked: the markers and the text may not belong together.
            return Some(Snapshot::Unavailable);
        }
        Some(snapshot)
    }

    /// With the clipboard open.
    fn read_open(&self) -> Snapshot {
        if raw::count_formats() == Some(0) {
            return Snapshot::Empty;
        }
        if self.exclude.is_some_and(raw::is_format_avail) {
            return Snapshot::Concealed;
        }
        for format in [self.history, self.cloud].into_iter().flatten() {
            if raw::is_format_avail(format) && dword(format) == Some(0) {
                return Snapshot::Concealed;
            }
        }
        if !raw::is_format_avail(formats::CF_UNICODETEXT) {
            return Snapshot::NotText;
        }
        // UTF-16 bytes (with the terminating NUL); half of it, in units, never exceeds the
        // UTF-8 size, so a large copy is not converted at all.
        let units = |bytes: std::num::NonZeroUsize| (bytes.get() / 2).saturating_sub(1);
        if raw::size(formats::CF_UNICODETEXT).is_some_and(|bytes| too_large(units(bytes))) {
            return Snapshot::TooLarge;
        }
        let mut utf8 = Vec::new();
        if raw::get_string(&mut utf8).is_err() {
            return Snapshot::Unavailable;
        }
        match String::from_utf8(utf8) {
            Ok(text) if too_large(text.len()) => Snapshot::TooLarge,
            Ok(text) => Snapshot::Text(text),
            Err(_) => Snapshot::NotText,
        }
    }
}

fn dword(format: u32) -> Option<u32> {
    let mut value = [0u8; 4];
    match raw::get(format, &mut value) {
        Ok(4) => Some(u32::from_le_bytes(value)),
        _ => None,
    }
}
