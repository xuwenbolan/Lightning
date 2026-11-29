//! How far a long operation (a download, the import before a send) has got.
//!
//! The operation writes its latest state into a [`ProgressSink`] as often as it likes; it
//! costs a lock and nothing else. Whoever shows it samples the other end at its own pace
//! (Activity: a few times a second), so no amount of progress turns into a flood of events.

use lightning_proto::ChannelKind;
use std::sync::Arc;
use tokio::sync::watch;

/// What an operation is doing right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProgressStage {
    /// Reaching the other side and asking for the share (again, after a retry).
    #[default]
    Connecting,
    /// Bytes are moving between the devices.
    Transferring,
    /// Everything arrived; the files are being written to their folder.
    Saving,
    /// Before a send: the files are being read and hashed into the blob store.
    Preparing,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferProgress {
    pub stage: ProgressStage,
    /// Bytes of the share's files that are here (receive) or read (prepare), including what
    /// an earlier attempt or an earlier receive of the same content left in the store.
    pub bytes_done: u64,
    /// Size of the share's files; zero until it is known.
    pub total_bytes: u64,
    /// The path the data takes, sampled while it flows: a connection that starts on the
    /// relay and finds a direct path is reported as direct from then on.
    pub channel: ChannelKind,
    pub rtt_ms: Option<u32>,
    /// 1 for the first try; higher while a download is retrying after a broken connection.
    pub attempt: u32,
    /// What a download is of, once its list of contents has arrived: the one top-level
    /// item's name, or "N items". The sender's word, for display only.
    pub name: Option<String>,
    /// The operation has begun its last step, which it finishes whatever happens: a receive
    /// giving the files their final names in the destination. Cancelling it from now on
    /// would not undo what it does, so a cancel arriving now is too late and the operation
    /// is let run to its end.
    pub committing: bool,
}

/// The writing end of a progress report. Cloning it shares the report; [`ProgressSink::none`]
/// reports to nobody.
#[derive(Debug, Clone, Default)]
pub struct ProgressSink(Option<Arc<watch::Sender<TransferProgress>>>);

impl ProgressSink {
    /// A sink and the receiver that sees its latest state.
    pub fn new() -> (Self, watch::Receiver<TransferProgress>) {
        let (tx, rx) = watch::channel(TransferProgress::default());
        (Self(Some(Arc::new(tx))), rx)
    }

    pub fn none() -> Self {
        Self(None)
    }

    pub fn update(&self, change: impl FnOnce(&mut TransferProgress)) {
        if let Some(tx) = &self.0 {
            tx.send_modify(change);
        }
    }

    /// The state reported last.
    pub fn current(&self) -> TransferProgress {
        self.0
            .as_ref()
            .map(|tx| tx.borrow().clone())
            .unwrap_or_default()
    }
}
