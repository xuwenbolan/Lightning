//! The clipboard watcher's decisions, apart from the thread and the OS that feed it, so that
//! they can be tested against scripted clipboards.

use super::{ClipboardSource, Snapshot, SystemClipboard};

/// What one look at the clipboard means for the history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Observation {
    /// Nothing new.
    Nothing,
    /// The user copied this text.
    Copied(String),
    /// The clipboard now holds something that is not, and will not be, in the history (empty,
    /// not text, a secret, too large, or text Lightning put there for the user). A phone asking
    /// for "the latest copy" must not be handed an older entry as if it were.
    Unrecorded,
}

/// What the watcher last saw on the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    /// Nothing yet: the first look only learns what is there, it is not a new copy.
    Nothing,
    Text {
        hash: String,
    },
    /// Anything that is not recordable text. Kept apart from `Nothing` so that the first text
    /// copied after an empty clipboard, an image or a secret counts as new.
    Other,
}

pub(crate) struct Watcher<S> {
    source: S,
    seen: Seen,
    /// The source's change count at the last complete look.
    count: Option<u64>,
}

impl<S: ClipboardSource> Watcher<S> {
    pub(crate) fn new(source: S) -> Self {
        Self {
            source,
            seen: Seen::Nothing,
            count: None,
        }
    }

    /// Watching was off: whatever is on the clipboard when it comes back on was copied while it
    /// was off, so the next look starts over instead of recording it.
    pub(crate) fn pause(&mut self) {
        self.seen = Seen::Nothing;
        self.count = None;
    }

    /// Look once. Reads the clipboard only when its change count moved (or the platform has
    /// none); `own` recognises what Lightning itself just wrote.
    pub(crate) fn tick(&mut self, own: &SystemClipboard) -> Observation {
        let count = self.source.change_count();
        if count.is_some() && count == self.count {
            return Observation::Nothing;
        }
        let snapshot = self.source.read();
        if snapshot == Snapshot::Unavailable {
            // Unknown, not empty: look again next time, and keep what was seen, so that a
            // read error neither drops the next copy nor re-records the current one.
            return Observation::Nothing;
        }
        self.count = count;
        let primed = self.seen != Seen::Nothing;
        let Snapshot::Text(text) = snapshot else {
            self.seen = Seen::Other;
            return Observation::Unrecorded;
        };
        let hash = lightning_crypto::blake3_hex(text.as_bytes());
        if matches!(&self.seen, Seen::Text { hash: seen } if *seen == hash) {
            // A write of ours that put back what was already there is done with too; left
            // pending it would swallow the user's next copy of the same text.
            own.take_own_write(&hash);
            return Observation::Nothing;
        }
        self.seen = Seen::Text { hash: hash.clone() };
        if own.take_own_write(&hash) || !primed {
            // Ours (a copy from another device, already recorded, or text for the user, which
            // was marked unrecorded when it was written), or there before watching started.
            return Observation::Nothing;
        }
        if text.trim().is_empty() {
            return Observation::Unrecorded;
        }
        Observation::Copied(text)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A clipboard that plays back a script. Each entry is what one read returns; with a
    /// change count, a read happens only when the script's count for that look moved.
    #[derive(Default)]
    pub(crate) struct ScriptedClipboard {
        looks: VecDeque<(Option<u64>, Snapshot)>,
        pub(crate) reads: usize,
        current: Option<(Option<u64>, Snapshot)>,
    }

    impl ScriptedClipboard {
        pub(crate) fn new(looks: impl IntoIterator<Item = Snapshot>) -> Self {
            Self {
                looks: looks.into_iter().map(|s| (None, s)).collect(),
                ..Self::default()
            }
        }

        pub(crate) fn counted(looks: impl IntoIterator<Item = (u64, Snapshot)>) -> Self {
            Self {
                looks: looks.into_iter().map(|(c, s)| (Some(c), s)).collect(),
                ..Self::default()
            }
        }
    }

    impl ClipboardSource for ScriptedClipboard {
        fn change_count(&mut self) -> Option<u64> {
            self.current = self.looks.pop_front();
            self.current.as_ref().and_then(|(count, _)| *count)
        }

        fn read(&mut self) -> Snapshot {
            self.reads += 1;
            self.current
                .take()
                .map_or(Snapshot::Unavailable, |(_, snapshot)| snapshot)
        }
    }

    fn text(s: &str) -> Snapshot {
        Snapshot::Text(s.into())
    }

    fn run(source: ScriptedClipboard, own: &SystemClipboard) -> Vec<Observation> {
        let n = source.looks.len();
        let mut watcher = Watcher::new(source);
        (0..n).map(|_| watcher.tick(own)).collect()
    }

    fn copied(observations: &[Observation]) -> Vec<&str> {
        observations
            .iter()
            .filter_map(|o| match o {
                Observation::Copied(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    /// BC-13: the first copy after an empty or non-text clipboard was only "primed".
    #[test]
    fn the_first_copy_after_an_empty_or_non_text_clipboard_is_recorded() {
        let own = SystemClipboard::detached();
        let seen = run(
            ScriptedClipboard::new([
                Snapshot::Empty,
                Snapshot::Empty,
                text("first copy after login"),
                text("second copy"),
            ]),
            &own,
        );
        assert_eq!(copied(&seen), ["first copy after login", "second copy"]);

        let seen = run(
            ScriptedClipboard::new([Snapshot::NotText, text("after an image")]),
            &own,
        );
        assert_eq!(copied(&seen), ["after an image"]);
    }

    #[test]
    fn what_is_there_when_watching_starts_is_not_a_copy() {
        let own = SystemClipboard::detached();
        let seen = run(
            ScriptedClipboard::new([text("from before"), text("from before"), text("new")]),
            &own,
        );
        assert_eq!(copied(&seen), ["new"]);
    }

    #[test]
    fn the_same_text_again_is_not_a_new_copy_but_after_something_else_it_is() {
        let own = SystemClipboard::detached();
        let seen = run(
            ScriptedClipboard::new([
                Snapshot::Empty,
                text("a"),
                text("a"),
                Snapshot::NotText,
                text("a"),
                text("b"),
            ]),
            &own,
        );
        assert_eq!(copied(&seen), ["a", "a", "b"]);
    }

    #[test]
    fn concealed_too_large_and_blank_content_is_never_a_copy() {
        let own = SystemClipboard::detached();
        let seen = run(
            ScriptedClipboard::new([
                Snapshot::Empty,
                Snapshot::Concealed,
                Snapshot::Concealed,
                Snapshot::TooLarge,
                text(" \n\t"),
                text("ok"),
            ]),
            &own,
        );
        assert_eq!(copied(&seen), ["ok"]);
        // Reported, so that the "latest copy" a phone asks for is withheld while it is on the
        // clipboard rather than answered with an older entry.
        assert_eq!(
            seen,
            [
                Observation::Unrecorded,
                Observation::Unrecorded,
                Observation::Unrecorded,
                Observation::Unrecorded,
                Observation::Unrecorded,
                Observation::Copied("ok".into()),
            ]
        );
    }

    #[test]
    fn a_read_error_neither_drops_the_next_copy_nor_repeats_the_current_one() {
        let own = SystemClipboard::detached();
        let seen = run(
            ScriptedClipboard::new([
                Snapshot::Empty,
                text("a"),
                Snapshot::Unavailable,
                text("a"),
                Snapshot::Unavailable,
                text("b"),
            ]),
            &own,
        );
        assert_eq!(copied(&seen), ["a", "b"]);
        // And an error before anything was seen does not make the first look count as a copy.
        let seen = run(
            ScriptedClipboard::new([Snapshot::Unavailable, text("old"), text("new")]),
            &own,
        );
        assert_eq!(copied(&seen), ["new"]);
    }

    /// Text written by Lightning (a copy from another device, or a token for the user) is not
    /// taken for the user's copy; the same text copied again after something else is.
    #[test]
    fn own_writes_and_remote_echoes_are_not_copies() {
        let own = SystemClipboard::detached();
        let mut watcher = Watcher::new(ScriptedClipboard::new([
            Snapshot::Empty,
            text("from the mac"),
            text("token"),
            text("mine"),
            text("token"),
        ]));
        assert_eq!(watcher.tick(&own), Observation::Unrecorded);
        own.set_text("from the mac");
        assert_eq!(watcher.tick(&own), Observation::Nothing);
        own.set_private_text("token");
        assert_eq!(watcher.tick(&own), Observation::Nothing);
        assert_eq!(watcher.tick(&own), Observation::Copied("mine".into()));
        assert_eq!(watcher.tick(&own), Observation::Copied("token".into()));
    }

    /// Another device sends the text that is already on the clipboard: writing it changes
    /// nothing the watcher can see, and the user copying it again later is still a copy.
    #[test]
    fn a_write_of_what_is_already_there_does_not_swallow_a_later_copy() {
        let own = SystemClipboard::detached();
        let mut watcher = Watcher::new(ScriptedClipboard::new([
            Snapshot::Empty,
            text("same"),
            text("same"),
            text("other"),
            text("same"),
        ]));
        assert_eq!(watcher.tick(&own), Observation::Unrecorded);
        assert_eq!(watcher.tick(&own), Observation::Copied("same".into()));
        own.set_text("same");
        assert_eq!(watcher.tick(&own), Observation::Nothing);
        assert!(!own.own_write_pending(&lightning_crypto::blake3_hex(b"same")));
        assert_eq!(watcher.tick(&own), Observation::Copied("other".into()));
        assert_eq!(watcher.tick(&own), Observation::Copied("same".into()));
    }

    /// With a change count, an unchanged clipboard is not read at all.
    #[test]
    fn an_unchanged_change_count_skips_the_read() {
        let own = SystemClipboard::detached();
        let mut watcher = Watcher::new(ScriptedClipboard::counted([
            (1, Snapshot::Empty),
            (1, text("never read")),
            (1, text("never read")),
            (2, text("copied")),
            (2, text("never read")),
            (3, Snapshot::Unavailable),
            (3, text("read again after the error")),
        ]));
        let seen: Vec<_> = (0..7).map(|_| watcher.tick(&own)).collect();
        assert_eq!(copied(&seen), ["copied", "read again after the error"]);
        assert_eq!(watcher.source.reads, 4);
    }

    #[test]
    fn pausing_forgets_what_was_seen() {
        let own = SystemClipboard::detached();
        let mut watcher = Watcher::new(ScriptedClipboard::new([
            Snapshot::Empty,
            text("copied while on"),
            text("copied while off"),
            text("copied after"),
        ]));
        assert_eq!(watcher.tick(&own), Observation::Unrecorded);
        assert!(matches!(watcher.tick(&own), Observation::Copied(_)));
        watcher.pause();
        assert_eq!(watcher.tick(&own), Observation::Nothing);
        assert_eq!(
            watcher.tick(&own),
            Observation::Copied("copied after".into())
        );
    }
}
