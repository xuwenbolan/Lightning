//! Receiving tickets, and the bookkeeping every transfer shares: the count of running
//! transfers (the updater waits for it to reach zero) and the row Activity shows.
//!
//! Both are tied to values that clean up when dropped, [`ActiveTransferGuard`] and
//! [`ActiveTransfer`], so that no way of leaving a transfer (an error, `?`, a cancelled future,
//! a panic) can leave the count raised or a row "connecting" forever.
//!
//! A transfer's long work runs inside [`ActiveTransfer::run`], which shows its progress (a
//! few events a second, whatever the work reports) and stops it when the user cancels the
//! transfer by its task id ([`LightningService::cancel_transfer`]). Stopping is dropping the
//! work's future: every step below cleans up on drop (staging folders, store pins, imports).

use super::cloud::receive_cloud_direct;
use super::offers::ReceiveOptions;
use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use chrono::Utc;
use lightning_net::{
    ContentLimits, ContentRejected, DownloadOptions, NetError, ProgressSink, ProgressStage,
    RetryPolicy, ShareSource, TransferProgress,
};
use lightning_proto::{
    ChannelKind, LightningTicket, ShareMode, SizeBucket, TelemetryEvent, TransferDirection,
    TransferFailure, TransferPeer, TransferPhase, TransferProgressEvent, TransferState,
};
use lightning_storage::TransferRemoval;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

/// How often a running transfer's progress is shown: about five times a second, however
/// often the work itself reports.
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

/// What the transfers feature keeps in [`CoreState`].
#[derive(Debug, Default)]
pub(crate) struct TransfersState {
    pub(crate) active: ActiveTransfers,
    /// The cancel switch of every transfer that is running, by task id.
    running: Mutex<HashMap<Uuid, CancellationToken>>,
    /// How a P2P receive retries a broken connection.
    pub(crate) retry: RetryPolicy,
}

impl TransfersState {
    /// Stop the running transfer `task_id`. Whether there was one.
    pub(crate) fn cancel(&self, task_id: Uuid) -> bool {
        let running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        match running.get(&task_id) {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }
}

/// How many transfers are running right now.
#[derive(Debug, Default)]
pub(crate) struct ActiveTransfers(Arc<AtomicUsize>);

impl ActiveTransfers {
    pub(crate) fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    /// Count one more running transfer until the returned guard is dropped.
    pub(crate) fn begin(&self) -> ActiveTransferGuard {
        self.0.fetch_add(1, Ordering::SeqCst);
        ActiveTransferGuard(self.0.clone())
    }
}

/// Keeps one transfer counted as running. Dropping it is the only way the count goes back
/// down, which is what makes early returns, cancellation and panics safe.
#[derive(Debug)]
pub(crate) struct ActiveTransferGuard(Arc<AtomicUsize>);

impl Drop for ActiveTransferGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A running transfer as Activity sees it: counted as active and shown as a row from `begin`
/// until it is closed with [`complete`](Self::complete) or [`fail`](Self::fail). Dropped
/// without either, the row is closed as interrupted.
pub(crate) struct ActiveTransfer {
    state: Arc<CoreState>,
    event: TransferProgressEvent,
    started: Instant,
    open: bool,
    cancel: CancellationToken,
    _active: ActiveTransferGuard,
}

impl ActiveTransfer {
    /// Count the transfer as running and show it right away, so Activity has it while it is
    /// still connecting.
    pub(crate) fn begin(
        state: &Arc<CoreState>,
        direction: TransferDirection,
        name: impl Into<String>,
    ) -> Self {
        Self::begin_with(state, TransferProgressEvent::started(direction, name))
    }

    /// The preparation of a send (reading and hashing the files), shown as a send row in
    /// phase `preparing`. Closed with [`prepared`](Self::prepared) when it worked.
    pub(crate) fn begin_preparing(state: &Arc<CoreState>, name: impl Into<String>) -> Self {
        let event = TransferProgressEvent::started(TransferDirection::Send, name)
            .in_phase(Some(TransferPhase::Preparing))
            .transferring(0, 0, 0);
        Self::begin_with(state, event)
    }

    /// A transfer over the LAN bridge, shown on that channel from the start. The HTTP server
    /// drives it, not [`run`](Self::run): it watches the [`cancel_signal`](Self::cancel_signal)
    /// itself, stops, and drops the transfer, which then closes as cancelled.
    pub(crate) fn begin_on_bridge(
        state: &Arc<CoreState>,
        direction: TransferDirection,
        name: impl Into<String>,
    ) -> Self {
        let event = TransferProgressEvent::started(direction, name)
            .on_channel(ChannelKind::LanBridge, None);
        Self::begin_with(state, event)
    }

    fn begin_with(state: &Arc<CoreState>, event: TransferProgressEvent) -> Self {
        let active = state.transfers.active.begin();
        let cancel = CancellationToken::new();
        state
            .transfers
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(event.task_id, cancel.clone());
        state.publish_transfer(&event);
        Self {
            state: state.clone(),
            event,
            started: Instant::now(),
            open: true,
            cancel,
            _active: active,
        }
    }

    /// Name the device or person on the other side, from here on and in the row already shown.
    pub(crate) fn with_peer(mut self, peer: Option<TransferPeer>) -> Self {
        if peer.is_some() {
            self.event.peer = peer;
            self.state.publish_transfer(&self.event);
        }
        self
    }

    /// Name the direct send or request this transfer carries (`offer_id` on its events),
    /// from here on and in the row already shown.
    pub(crate) fn with_offer(mut self, offer_id: Option<Uuid>) -> Self {
        if offer_id.is_some() {
            self.event.offer_id = offer_id;
            self.state.publish_transfer(&self.event);
        }
        self
    }

    pub(crate) fn task_id(&self) -> Uuid {
        self.event.task_id
    }

    /// Fires when the user cancels the transfer: for work that does not run inside
    /// [`run`](Self::run) and watches for it itself (a bridge transfer).
    pub(crate) fn cancel_signal(&self) -> CancellationToken {
        self.cancel.clone()
    }

    fn stop_cancelling(&self) {
        self.state
            .transfers
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.event.task_id);
    }

    /// Show the transfer under another name from its next update on.
    pub(crate) fn rename(&mut self, name: impl Into<String>) {
        self.event.name = name.into();
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Run the transfer's work. While it runs, what it reports through `progress` is shown;
    /// when the user cancels the transfer, the work is dropped and this returns a
    /// `cancelled` error, which [`fail`](Self::fail) closes the row with.
    ///
    /// A cancel is too late, and the work runs to its end, once the work has finished (its
    /// result is never thrown away for a cancel that came at the same moment) or has said
    /// that it is `committing`: dropping it then would leave its result in place anyway (a
    /// received file under its final name) behind a row that says cancelled.
    pub(crate) async fn run<T>(
        &mut self,
        progress: Option<watch::Receiver<TransferProgress>>,
        work: impl Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        let result = self.run_until_done(progress, work).await;
        // Nothing is left to stop: from now on `cancel_transfer` says so.
        self.stop_cancelling();
        result
    }

    async fn run_until_done<T>(
        &mut self,
        progress: Option<watch::Receiver<TransferProgress>>,
        work: impl Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        let cancel = self.cancel.clone();
        let mut progress = progress;
        let mut work = std::pin::pin!(work);
        let mut ticker = tokio::time::interval(PROGRESS_EVERY);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut meter = SpeedMeter::default();
        // Until the work has said anything, the report holds only its initial value, which
        // is no news: a send being prepared must not flip to "connecting" for it.
        let mut reported = false;
        let mut too_late = false;
        loop {
            tokio::select! {
                biased;
                result = &mut work => return result,
                () = cancel.cancelled(), if !too_late => {
                    // The work is not running while this runs (it is polled here), so what
                    // it reported last is where it is.
                    too_late = progress
                        .as_ref()
                        .is_some_and(|rx| rx.borrow().committing);
                    if !too_late {
                        return Err(AppError::new(ErrorCode::Cancelled, "cancelled").into());
                    }
                }
                _ = ticker.tick(), if progress.is_some() => {
                    if let Some(rx) = progress.as_mut() {
                        reported |= rx.has_changed().unwrap_or(false);
                        if reported {
                            // Also when nothing moved: the rate then falls, as it should.
                            let latest = rx.borrow_and_update().clone();
                            self.show(&latest, &mut meter);
                        }
                    }
                }
            }
        }
    }

    /// Show progress from work that does not run inside [`run`](Self::run): a bridge
    /// transfer, which the HTTP server drives and reports on. The same rows and rate as
    /// `run` would show; the caller keeps `meter` from one report to the next.
    pub(crate) fn report(&mut self, progress: &TransferProgress, meter: &mut SpeedMeter) {
        self.show(progress, meter);
    }

    /// Show the latest progress, if it says anything new. Stored only when the transfer
    /// moves to another state or phase: the bytes in between are for the screen.
    fn show(&mut self, progress: &TransferProgress, meter: &mut SpeedMeter) {
        let speed = meter.sample(progress.stage, progress.bytes_done);
        let base = self.event.clone();
        let mut next = match progress.stage {
            ProgressStage::Connecting => {
                let mut connecting = base.in_phase(None);
                connecting.state = TransferState::Connecting;
                connecting.bytes_done = progress.bytes_done;
                connecting.total_bytes = progress.total_bytes;
                connecting.speed_bps = 0;
                connecting
            }
            ProgressStage::Transferring => {
                base.in_phase(None)
                    .transferring(progress.bytes_done, progress.total_bytes, speed)
            }
            ProgressStage::Saving => base.in_phase(Some(TransferPhase::Saving)).transferring(
                progress.total_bytes,
                progress.total_bytes,
                0,
            ),
            ProgressStage::Preparing => base.in_phase(Some(TransferPhase::Preparing)).transferring(
                progress.bytes_done,
                progress.total_bytes,
                speed,
            ),
        };
        if progress.stage != ProgressStage::Preparing {
            next = next.on_channel(progress.channel, progress.rtt_ms);
        }
        if next.name.is_empty() {
            if let Some(name) = &progress.name {
                next.name = name.clone();
            }
        }
        let shown = &self.event;
        let changed_kind = (next.state, next.phase, next.channel)
            != (shown.state, shown.phase, shown.channel)
            || next.name != shown.name;
        let moved = (next.bytes_done, next.total_bytes, next.speed_bps)
            != (shown.bytes_done, shown.total_bytes, shown.speed_bps);
        if changed_kind {
            self.state.publish_transfer(&next);
        } else if moved {
            self.state.announce_transfer(&next);
        }
        self.event = next;
    }

    pub(crate) fn complete(
        mut self,
        bytes: u64,
        channel: ChannelKind,
        rtt_ms: Option<u32>,
        local_path: Option<PathBuf>,
    ) {
        let done = self
            .event
            .clone()
            .on_channel(channel, rtt_ms)
            .with_local_path(local_path)
            .completed_in(bytes, self.elapsed());
        self.close(done);
    }

    /// A send's preparation worked: the share exists now and is what the user looks at. The
    /// row has done its job and is removed; the last event (completed, phase `preparing`)
    /// tells a listening UI to drop it.
    pub(crate) fn prepared(mut self, bytes: u64) {
        let done = self
            .event
            .clone()
            .completed_in(bytes, self.elapsed())
            .in_phase(Some(TransferPhase::Preparing));
        self.open = false;
        if let Err(err) = self.state.db.remove_transfer(done.task_id) {
            warn!(%err, "could not remove a finished preparation from Activity");
        }
        self.state.announce_transfer(&done);
    }

    pub(crate) fn fail(mut self, err: &anyhow::Error) {
        let last = match ErrorCode::of(err) {
            ErrorCode::Cancelled => self.event.clone().cancelled(),
            code => self.event.clone().failed(code.as_str(), err.to_string()),
        };
        self.close(last);
    }

    fn close(&mut self, last: TransferProgressEvent) {
        self.open = false;
        self.state.publish_transfer(&last);
    }
}

impl Drop for ActiveTransfer {
    fn drop(&mut self) {
        self.stop_cancelling();
        if self.open {
            // Left unfinished after the user cancelled it: that is what stopped it.
            let last = if self.cancel.is_cancelled() {
                self.event.clone().cancelled()
            } else {
                self.event
                    .clone()
                    .failed(ErrorCode::Interrupted.as_str(), "interrupted")
            };
            self.close(last);
        }
    }
}

/// The rate of a transfer, smoothed so that one slow moment does not make the ETA jump.
#[derive(Debug, Default)]
pub(crate) struct SpeedMeter {
    last: Option<(Instant, u64, ProgressStage)>,
    rate: u64,
}

impl SpeedMeter {
    fn sample(&mut self, stage: ProgressStage, bytes: u64) -> u64 {
        let now = Instant::now();
        match self.last {
            // Bytes counted in another stage (preparing, then sending) are no rate.
            Some((at, before, last_stage)) if last_stage == stage && bytes >= before => {
                let millis = now.duration_since(at).as_millis();
                if millis < 50 {
                    return self.rate;
                }
                let current =
                    u64::try_from(u128::from(bytes - before) * 1000 / millis).unwrap_or(u64::MAX);
                self.rate = if self.rate == 0 {
                    current
                } else {
                    (self.rate.saturating_mul(7) / 10)
                        .saturating_add(current.saturating_mul(3) / 10)
                };
            }
            _ => self.rate = 0,
        }
        self.last = Some((now, bytes, stage));
        self.rate
    }
}

/// What a finished receive produced, whichever way the bytes came.
pub(super) struct Received {
    pub(super) paths: Vec<PathBuf>,
    pub(super) bytes: u64,
    pub(super) channel: ChannelKind,
    pub(super) rtt_ms: Option<u32>,
}

impl LightningService {
    pub fn has_active_transfers(&self) -> bool {
        self.state.transfers.active.count() > 0
    }

    /// Stop a running transfer (a receive, a send being prepared) by its task id. Its row
    /// ends as `cancelled`; whatever it had written or imported is removed. `false` when no
    /// such transfer is running (it finished meanwhile, or never existed).
    ///
    /// A receive that is already giving its files their final names (a moment at the very
    /// end) is past cancelling: it completes, and its row says so.
    pub fn cancel_transfer(&self, task_id: Uuid) -> bool {
        self.state.transfers.cancel(task_id)
    }

    /// Receive a Lightning link (P2P, compact P2P or OpenList E2EE) into `dest_dir`. The
    /// link may sit in other text, as it does when a whole chat message was copied.
    pub async fn receive_ticket(
        &self,
        ticket_uri: &str,
        password: Option<String>,
        dest_dir: Option<PathBuf>,
    ) -> anyhow::Result<Vec<PathBuf>> {
        self.receive_ticket_with(ticket_uri, password, dest_dir, &ReceiveOptions::default())
            .await
    }

    /// [`receive_ticket`](Self::receive_ticket) with limits on a P2P download and the peer
    /// to show it as coming from.
    pub(super) async fn receive_ticket_with(
        &self,
        ticket_uri: &str,
        password: Option<String>,
        dest_dir: Option<PathBuf>,
        options: &ReceiveOptions,
    ) -> anyhow::Result<Vec<PathBuf>> {
        let ticket = LightningTicket::find_in_text(ticket_uri)?;
        let out_dir = dest_dir.unwrap_or_else(|| self.config().download_dir);
        // The paths a receive returns are absolute; the folder they are compared with is too.
        let out_dir = std::path::absolute(&out_dir).unwrap_or(out_dir);

        // A compact link does not carry a name: the row gets one when the share's list of
        // contents arrives.
        let name = match &ticket {
            LightningTicket::P2p { name, .. } => name.as_str(),
            LightningTicket::P2pCompact(_) => "",
            LightningTicket::OpenListE2ee { file_name, .. }
            | LightningTicket::OpenListDirect { file_name, .. }
            | LightningTicket::Cloud { file_name, .. } => file_name,
        };
        let mut transfer = ActiveTransfer::begin(&self.state, TransferDirection::Receive, name)
            .with_offer(options.offer_id)
            .with_peer(options.peer.clone());

        // Each kind only produces a result. Closing the row and recording telemetry happen
        // once, below, so no kind can skip them.
        let (mode, failure_channel, failure_code, outcome) = match ticket {
            LightningTicket::P2p { .. } | LightningTicket::P2pCompact(_) => (
                ShareMode::P2pInstant,
                ChannelKind::Unknown,
                Some(TransferFailure::P2pReceiveFailed),
                self.receive_p2p(&mut transfer, &ticket, password, &out_dir, &options.limits)
                    .await,
            ),
            LightningTicket::Cloud { key_b64: None, .. } => (
                ShareMode::CloudArchive,
                ChannelKind::Cloud,
                None,
                receive_cloud_direct(),
            ),
            ticket @ (LightningTicket::OpenListE2ee { .. } | LightningTicket::Cloud { .. }) => (
                ShareMode::CloudArchive,
                ChannelKind::Cloud,
                Some(TransferFailure::CloudReceiveFailed),
                {
                    let (sink, watching) = ProgressSink::new();
                    let task_id = transfer.task_id();
                    transfer
                        .run(
                            Some(watching),
                            self.receive_cloud_e2ee(&ticket, task_id, sink, &out_dir),
                        )
                        .await
                },
            ),
            // Nothing was attempted, so there is nothing for telemetry to count.
            LightningTicket::OpenListDirect { .. } => (
                ShareMode::CloudArchive,
                ChannelKind::Cloud,
                None,
                receive_cloud_direct(),
            ),
        };

        let duration_ms = u64::try_from(transfer.elapsed().as_millis()).unwrap_or(u64::MAX);
        match outcome {
            Ok(received) => {
                self.state.record_transfer_telemetry(
                    mode,
                    received.channel,
                    received.bytes,
                    duration_ms,
                    true,
                    None,
                );
                // The name the sender gave is only a claim, and the file may have been saved
                // under another one (`report (2).pdf`): Activity shows what is on disk.
                if let Some(saved) = single_top_level(&out_dir, &received.paths) {
                    if let Some(saved_name) = saved.file_name() {
                        transfer.rename(saved_name.to_string_lossy());
                    }
                }
                transfer.complete(
                    received.bytes,
                    received.channel,
                    received.rtt_ms,
                    primary_local_path(&out_dir, &received.paths),
                );
                Ok(received.paths)
            }
            Err(err) => {
                // Stopping a transfer is not a failure of the product: nothing to count.
                if let Some(code) =
                    failure_code.filter(|_| ErrorCode::of(&err) != ErrorCode::Cancelled)
                {
                    self.state.record_transfer_telemetry(
                        mode,
                        failure_channel,
                        0,
                        duration_ms,
                        false,
                        Some(code),
                    );
                }
                transfer.fail(&err);
                Err(err)
            }
        }
    }

    /// Download a P2P share, retrying a broken connection where it left off.
    async fn receive_p2p(
        &self,
        transfer: &mut ActiveTransfer,
        ticket: &LightningTicket,
        password: Option<String>,
        out_dir: &Path,
        limits: &ContentLimits,
    ) -> anyhow::Result<Received> {
        let (share_id, source) = ShareSource::from_ticket(ticket)?;
        // A blank password field arrives as an empty string.
        let sent_password = password.as_deref().is_some_and(|p| !p.is_empty());
        let (progress, watching) = ProgressSink::new();
        let options = DownloadOptions {
            retry: self.state.transfers.retry,
            progress,
            limits: limits.clone(),
            parallel: self.state.config().network.parallel_fetch(),
            ..DownloadOptions::default()
        };
        let download = async {
            self.download_from_peer(share_id, &source, password, out_dir, options)
                .await
                .map_err(|err| p2p_receive_error(err, sent_password))
        };
        let dl = transfer.run(Some(watching), download).await?;
        // Judged on the path at the end of the transfer: a connection that started on the
        // relay and went direct is no reason to suggest anything.
        if dl.channel == ChannelKind::Relay && dl.rtt_ms.unwrap_or(0) > 250 {
            let _ = self.state.events.send(AppEvent::ChannelAdvice {
                task_id: transfer.task_id(),
                channel: dl.channel,
                rtt_ms: dl.rtt_ms,
                suggest_cloud: true,
            });
        }
        Ok(Received {
            paths: dl.exported_paths,
            bytes: dl.total_bytes,
            channel: dl.channel,
            rtt_ms: dl.rtt_ms,
        })
    }

    pub fn list_transfers(&self, limit: usize) -> anyhow::Result<Vec<TransferProgressEvent>> {
        Ok(self.state.db.list_transfers(limit)?)
    }

    /// Remove an ended transfer from Activity. Only the record goes: a received file stays
    /// where it was saved. Returns whether there was such a record. A transfer that is still
    /// running is refused with `transfer_running`: it has to be cancelled first.
    pub fn delete_transfer(&self, task_id: Uuid) -> anyhow::Result<bool> {
        match self.state.db.remove_finished_transfer(task_id)? {
            TransferRemoval::Removed => Ok(true),
            TransferRemoval::NotFound => Ok(false),
            TransferRemoval::NotFinished => Err(AppError::new(
                ErrorCode::TransferRunning,
                "the transfer is still running; cancel it first",
            )
            .into()),
        }
    }

    /// Remove every ended transfer from Activity (files stay). Running ones are kept.
    /// Returns the task ids of the records that were removed.
    pub fn clear_finished_transfers(&self) -> anyhow::Result<Vec<Uuid>> {
        Ok(self.state.db.remove_finished_transfers()?)
    }
}

/// Give a failed P2P download its code.
fn p2p_receive_error(err: NetError, sent_password: bool) -> anyhow::Error {
    let code = match &err {
        NetError::Unauthorized(reason) => match ErrorCode::from_peer_reason(reason) {
            // A 0.1.0 sender answers "invalid password" whether or not one was sent.
            ErrorCode::WrongPassword if !sent_password => ErrorCode::PasswordRequired,
            code => code,
        },
        // Text only. A download reports its own stages by type, so what is left here is
        // iroh itself failing, which during a receive means the connection.
        // The content was not what this side takes: the error says which way by type.
        NetError::Other(inner) if inner.is::<ContentRejected>() => return err.into(),
        NetError::Iroh(_) | NetError::Other(_) => ErrorCode::PeerUnreachable,
        // The rest say what they are by type (`ErrorCode::of`): the peer is unreachable or
        // silent, the link is bad, the sender refused with a code, or this machine's disk
        // refused the files.
        _ => return err.into(),
    };
    code.attach_to(err)
}

/// The one path that stands for a received item: the file itself, or the top-level folder the
/// files were unpacked into (all paths share it, since they come from one named share).
pub(super) fn primary_local_path(out_dir: &Path, paths: &[PathBuf]) -> Option<PathBuf> {
    match paths {
        [] => None,
        [only] => Some(only.clone()),
        [first, ..] => {
            let top = first.strip_prefix(out_dir).ok()?.components().next()?;
            Some(out_dir.join(top))
        }
    }
}

/// The one item in `out_dir` that every received path is, or is inside of; `None` when a
/// receive produced several items side by side.
fn single_top_level(out_dir: &Path, paths: &[PathBuf]) -> Option<PathBuf> {
    let mut tops = paths.iter().map(|path| {
        let top = path.strip_prefix(out_dir).ok()?.components().next()?;
        Some(out_dir.join(top))
    });
    let first = tops.next()??;
    tops.all(|top| top.as_ref() == Some(&first))
        .then_some(first)
}

impl CoreState {
    /// Store a transfer's current state and tell the frontend.
    pub(crate) fn publish_transfer(&self, event: &TransferProgressEvent) {
        // Whether it went through a proxy, decided once for the stored row and the event.
        let event = &self.net.stamped(event);
        if let Err(err) = self.db.upsert_transfer(event) {
            warn!(%err, task_id = %event.task_id, "could not store a transfer row");
        }
        self.announce_transfer(event);
    }

    /// Tell the frontend about a transfer without storing it: progress between two states.
    pub(crate) fn announce_transfer(&self, event: &TransferProgressEvent) {
        let event = self.net.stamped(event);
        let _ = self.events.send(AppEvent::TransferProgress(event));
    }

    /// Close every transfer the previous run left unfinished: nothing will ever finish it.
    ///
    /// Call only once this process holds the blob store. A second instance started next to a
    /// running one (`lightning status` beside the desktop app) opens the same database, and
    /// would otherwise fail the first one's live transfers before it gives up on the store.
    pub(crate) fn fail_interrupted_transfers(&self) {
        let swept = self.db.update_unfinished_transfers(|transfer| {
            // It stopped some time after its last update, not now. Keeping that time keeps
            // the row where it was in Activity: leftovers from weeks ago must not all show
            // up as today's newest entries.
            let last_update = transfer.updated_at;
            *transfer = transfer
                .clone()
                .failed(ErrorCode::Interrupted.as_str(), "interrupted");
            transfer.updated_at = last_update;
        });
        match swept {
            Ok(0) => {}
            Ok(count) => info!(
                count,
                "marked transfers left over from the last run as failed"
            ),
            Err(err) => warn!(%err, "could not close transfers left over from the last run"),
        }
    }

    pub(crate) fn record_transfer_telemetry(
        &self,
        mode: ShareMode,
        channel: ChannelKind,
        bytes: u64,
        duration_ms: u64,
        success: bool,
        error_code: Option<TransferFailure>,
    ) {
        let install_id = self.config().telemetry.install_id;
        self.telemetry.record(TelemetryEvent::TransferFinished {
            install_id,
            mode,
            channel,
            size_bucket: SizeBucket::from_bytes(bytes),
            duration_ms,
            success,
            error_code,
            timestamp: Utc::now(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_net::NetStage;

    #[test]
    fn primary_local_path_picks_file_or_top_folder() {
        let out = Path::new("/dl");
        assert_eq!(primary_local_path(out, &[]), None);
        assert_eq!(
            primary_local_path(out, &[out.join("a.png")]),
            Some(out.join("a.png"))
        );
        assert_eq!(
            primary_local_path(out, &[out.join("proj/x.rs"), out.join("proj/sub/y.rs")]),
            Some(out.join("proj"))
        );
    }

    #[test]
    fn single_top_level_is_the_one_item_a_receive_made() {
        let out = Path::new("/dl");
        assert_eq!(single_top_level(out, &[]), None);
        assert_eq!(
            single_top_level(out, &[out.join("report (2).pdf")]),
            Some(out.join("report (2).pdf"))
        );
        assert_eq!(
            single_top_level(
                out,
                &[out.join("proj (2)/a.rs"), out.join("proj (2)/b/c.rs")]
            ),
            Some(out.join("proj (2)"))
        );
        assert_eq!(
            single_top_level(out, &[out.join("a.txt"), out.join("b.txt")]),
            None
        );
        assert_eq!(
            single_top_level(out, &[PathBuf::from("/elsewhere/a.txt")]),
            None
        );
    }

    #[test]
    fn the_active_count_follows_its_guards_even_through_a_panic() {
        let active = ActiveTransfers::default();
        assert_eq!(active.count(), 0);
        let first = active.begin();
        let second = active.begin();
        assert_eq!(active.count(), 2);
        drop(first);
        assert_eq!(active.count(), 1);

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _third = active.begin();
            assert_eq!(active.count(), 2);
            panic!("simulated panic in the middle of a transfer");
        }));
        assert!(panicked.is_err());
        assert_eq!(active.count(), 1);

        drop(second);
        assert_eq!(active.count(), 0);
    }

    #[test]
    fn p2p_failures_get_the_code_the_user_can_act_on() {
        let code = |err: NetError, sent_password: bool| {
            ErrorCode::of(&p2p_receive_error(err, sent_password))
        };
        let refused = |reason: &str| NetError::Unauthorized(reason.into());

        assert_eq!(
            code(refused("invalid password"), true),
            ErrorCode::WrongPassword
        );
        assert_eq!(
            code(refused("invalid password"), false),
            ErrorCode::PasswordRequired
        );
        assert_eq!(
            code(refused("password required"), false),
            ErrorCode::PasswordRequired
        );
        assert_eq!(
            code(refused("share has expired"), false),
            ErrorCode::ShareExpired
        );
        assert_eq!(
            code(refused("download limit reached"), true),
            ErrorCode::DownloadLimitReached
        );
        assert_eq!(
            code(refused("share not found"), false),
            ErrorCode::ShareNotFound
        );
        assert_eq!(
            code(
                NetError::Iroh("control auth failed: timed out".into()),
                false
            ),
            ErrorCode::PeerUnreachable
        );
        assert_eq!(
            code(NetError::InvalidTicket("bad blob ticket".into()), false),
            ErrorCode::InvalidTicket
        );
        let full = || std::io::Error::new(std::io::ErrorKind::StorageFull, "disk full");
        assert_eq!(code(NetError::Io(full()), false), ErrorCode::NoSpace);
        // Every byte arrived and the disk was full: 0.1.0 called that "peer unreachable".
        assert_eq!(code(NetError::Export(full()), false), ErrorCode::NoSpace);
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "read-only");
        assert_eq!(
            code(NetError::Export(denied), false),
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            code(NetError::Connect("no route".into()), false),
            ErrorCode::PeerUnreachable
        );
        assert_eq!(
            code(NetError::Timeout(NetStage::Transfer), false),
            ErrorCode::Timeout
        );

        // The text stays what it was; only the code is added.
        let err = p2p_receive_error(refused("invalid password"), true);
        assert_eq!(
            err.to_string(),
            "share authorization rejected: invalid password"
        );
    }
}
