//! The system clipboard: what the watcher reads, what other devices' copies are written to,
//! and how Lightning tells its own writes from the user's copies.
//!
//! Only `LightningService::start` attaches a service to the clipboard of the machine it runs
//! on. A service started any other way, which is every test, gets a detached stand-in, and
//! the watcher is fed through [`ClipboardSource`], so running the tests never reads or replaces
//! what the developer has on their clipboard. On Android and iOS there is no OS backend at all:
//! the shell owns the clipboard there (tap to copy), and the core builds without arboard.

mod echo;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) mod os;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) mod watch;

pub use echo::ClipboardEchoGuard;

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The largest text that is recorded in the history or exchanged with other devices. Larger
/// copies stay on this machine's clipboard only.
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;

/// What text Lightning copies for the user is
/// ([`LightningService::copy_for_user_as`](crate::LightningService::copy_for_user_as)). Closed
/// on purpose: anything not named here (a token, an invite, a key, a password) is
/// [`Private`](Self::Private), which is never recorded or synced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CopyKind {
    /// Never recorded, never synced.
    #[default]
    Private,
    /// A link to one of this device's own shares: never recorded, but also put on the
    /// clipboards of the user's other desktops (an ephemeral push, on the local network
    /// only). Checked here: text that is not exactly such a link is treated as `Private`.
    OwnShareLink,
}

/// How long a write of ours is remembered for the watcher to recognise. It normally sees the
/// write on its next look (well under a second); this only bounds the leftovers of writes it
/// never saw because something else was copied first.
const OWN_WRITE_TTL: Duration = Duration::from_secs(30);
const MAX_OWN_WRITES: usize = 16;

/// What one look at the clipboard found.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Snapshot {
    /// It could not be read this time: no session, busy, or it changed while being read.
    Unavailable,
    Empty,
    /// Something that is not text (an image, files).
    NotText,
    /// The app that put it there marked it as a password or other secret, or as transient
    /// (password managers do; so do the OS for some content).
    Concealed,
    /// Text over [`MAX_CLIPBOARD_TEXT_BYTES`].
    TooLarge,
    Text(String),
}

/// Something the clipboard watcher can look at: the OS clipboard, or a scripted one in tests.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) trait ClipboardSource {
    /// A number that changes whenever the clipboard's content changes, on platforms that keep
    /// one (macOS `changeCount`, Windows `GetClipboardSequenceNumber`, X11 XFixes). While it
    /// stays the same the watcher does not read the clipboard at all. `None`: read every time.
    fn change_count(&mut self) -> Option<u64>;
    fn read(&mut self) -> Snapshot;
}

/// Where text that other devices send, and text Lightning shows the user, is put.
pub(crate) struct SystemClipboard {
    target: Target,
    /// Hashes of what we wrote, so that the watcher does not take it for a copy of the user's.
    own_writes: Mutex<VecDeque<(String, Instant)>>,
}

enum Target {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    Os,
    /// Remembers the last text it was given, and nothing else.
    Detached(Mutex<Option<String>>),
}

impl SystemClipboard {
    /// This machine's clipboard.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(crate) fn attached() -> Self {
        Self::with(Target::Os)
    }

    /// On Android and iOS the core has no clipboard (the shell copies), so this is the
    /// detached stand-in there.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    pub(crate) fn attached() -> Self {
        Self::detached()
    }

    pub(crate) fn detached() -> Self {
        Self::with(Target::Detached(Mutex::new(None)))
    }

    fn with(target: Target) -> Self {
        Self {
            target,
            own_writes: Mutex::new(VecDeque::new()),
        }
    }

    /// Whether this is the OS clipboard (and so worth watching). Never on Android and iOS.
    pub(crate) fn is_os(&self) -> bool {
        match self.target {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            Target::Os => true,
            Target::Detached(_) => false,
        }
    }

    /// A copy made on another device: put it on the clipboard like any copy, so that other
    /// clipboard tools see it as usual. Best effort: there may be no clipboard at all.
    pub(crate) fn set_text(&self, text: &str) -> bool {
        self.write(text, false)
    }

    /// Text Lightning shows the user (a token, a link, a device code): put it on the
    /// clipboard marked as secret, so the OS clipboard history and other clipboard managers
    /// skip it too.
    pub(crate) fn set_private_text(&self, text: &str) -> bool {
        self.write(text, true)
    }

    fn write(&self, text: &str, private: bool) -> bool {
        let hash = lightning_crypto::blake3_hex(text.as_bytes());
        // Remembered before the write: the watcher may look right after it.
        self.remember_own_write(hash.clone());
        let written = match &self.target {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            Target::Os => os::write_text(text, private),
            Target::Detached(last) => {
                let _ = private;
                *last.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
                true
            }
        };
        if !written {
            self.take_own_write(&hash);
        }
        written
    }

    fn remember_own_write(&self, hash: String) {
        let mut own = self.own_writes();
        prune_own_writes(&mut own, Instant::now());
        if own.len() >= MAX_OWN_WRITES {
            own.pop_front();
        }
        own.push_back((hash, Instant::now()));
    }

    /// Whether text with this hash is something we just wrote; forgets it, so that copying
    /// the same text again later (after something else) is a copy of the user's.
    pub(crate) fn take_own_write(&self, hash: &str) -> bool {
        let mut own = self.own_writes();
        prune_own_writes(&mut own, Instant::now());
        match own.iter().position(|(h, _)| h == hash) {
            Some(i) => {
                own.remove(i);
                true
            }
            None => false,
        }
    }

    fn own_writes(&self) -> std::sync::MutexGuard<'_, VecDeque<(String, Instant)>> {
        self.own_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Another program (the user) puts text on a detached clipboard.
    #[cfg(test)]
    pub(crate) fn copy_from_another_app(&self, text: &str) {
        match &self.target {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            Target::Os => panic!("a test is attached to the OS clipboard"),
            Target::Detached(last) => {
                *last.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
            }
        }
    }

    /// Whether a write of ours with this hash is still waiting for the watcher to see it.
    #[cfg(test)]
    pub(crate) fn own_write_pending(&self, hash: &str) -> bool {
        self.own_writes().iter().any(|(h, _)| h == hash)
    }

    /// The last text a detached clipboard was given.
    #[cfg(test)]
    pub(crate) fn detached_text(&self) -> Option<String> {
        match &self.target {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            Target::Os => panic!("a test is attached to the OS clipboard"),
            Target::Detached(last) => last.lock().unwrap_or_else(PoisonError::into_inner).clone(),
        }
    }
}

fn prune_own_writes(own: &mut VecDeque<(String, Instant)>, now: Instant) {
    while own
        .front()
        .is_some_and(|(_, at)| now.duration_since(*at) > OWN_WRITE_TTL)
    {
        own.pop_front();
    }
}

/// The OS clipboard's text, if it holds text that is not marked as secret or transient.
/// `None` on Android and iOS, and when there is no clipboard (a headless session).
pub fn read_system_clipboard_text() -> Option<String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if let Snapshot::Text(text) = os::OsClipboard::new().read() {
        return Some(text).filter(|s| !s.is_empty());
    }
    None
}

/// Put text on the OS clipboard as an ordinary copy. `false` when there is no clipboard, and
/// always on Android and iOS (the shell copies there).
///
/// The running service's watcher records such text like any copy. For text Lightning shows
/// the user (tokens, links, device codes) call `LightningService::copy_for_user` instead,
/// which is never recorded or synced.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn write_system_clipboard_text(text: &str) -> bool {
    os::write_text(text, false)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub fn write_system_clipboard_text(_text: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_writes_are_recognised_once_and_failed_ones_not_at_all() {
        let clipboard = SystemClipboard::detached();
        assert!(clipboard.set_text("from the mac"));
        let hash = lightning_crypto::blake3_hex(b"from the mac");
        assert!(clipboard.take_own_write(&hash));
        // Seen once: the same text copied again later is the user's.
        assert!(!clipboard.take_own_write(&hash));
        assert!(clipboard.set_private_text("token"));
        assert_eq!(clipboard.detached_text().as_deref(), Some("token"));
        assert!(clipboard.take_own_write(&lightning_crypto::blake3_hex(b"token")));
    }

    #[test]
    fn own_writes_are_bounded() {
        let clipboard = SystemClipboard::detached();
        for i in 0..MAX_OWN_WRITES + 4 {
            clipboard.set_text(&format!("t{i}"));
        }
        assert_eq!(clipboard.own_writes().len(), MAX_OWN_WRITES);
        assert!(!clipboard.take_own_write(&lightning_crypto::blake3_hex(b"t0")));
        let last = format!("t{}", MAX_OWN_WRITES + 3);
        assert!(clipboard.take_own_write(&lightning_crypto::blake3_hex(last.as_bytes())));
    }
}
