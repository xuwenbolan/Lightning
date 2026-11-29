//! Keeping what the app accumulates bounded: Activity history, ended shares, clipboard
//! history, log files and temp files. Runs at startup and then every [`HOUSEKEEPING_INTERVAL`] (see `background.rs`).
//! Files queued for phones are the outbox's own business.

use super::openlist::sweep_temp_dir_older_than;
use super::LightningService;
use crate::logfile::{prune_logs, MAX_LOG_AGE, MAX_TOTAL_LOG_BYTES};
use chrono::{DateTime, Utc};
use std::time::{Duration, SystemTime};
use tracing::{info, warn};

/// How often housekeeping runs.
pub(super) const HOUSEKEEPING_INTERVAL: Duration = Duration::from_secs(6 * 3600);
/// Finished transfers older than this leave Activity.
pub const TRANSFER_HISTORY_DAYS: i64 = 90;
/// At most this many finished transfers are kept, however recent.
pub const TRANSFER_HISTORY_MAX: usize = 1000;
/// Ended shares (stopped, expired, used up) are removed this long after they were created
/// (and after their expiry, if they had one).
pub const ENDED_SHARE_DAYS: i64 = 30;
/// A temp file left behind is removed once it has not changed for this long, and only while
/// no transfer is running.
const TEMP_LEFTOVER_AGE: Duration = Duration::from_secs(6 * 3600);

/// What one round removed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HousekeepingReport {
    pub transfers: usize,
    pub shares: usize,
    /// Clipboard entries beyond the history setting (after it was lowered).
    pub clipboard: usize,
    pub log_files: usize,
    pub temp_files: usize,
}

impl LightningService {
    /// One round of housekeeping as of `now`. Failures are logged and the rest still runs.
    pub fn run_housekeeping_once(&self, now: DateTime<Utc>) -> HousekeepingReport {
        let db = &self.state.db;
        let mut report = HousekeepingReport::default();
        match db.prune_transfers(
            now - chrono::Duration::days(TRANSFER_HISTORY_DAYS),
            TRANSFER_HISTORY_MAX,
        ) {
            Ok(n) => report.transfers = n,
            Err(err) => warn!(kind = err.kind(), "could not prune transfer history"),
        }
        match db.prune_ended_shares(now - chrono::Duration::days(ENDED_SHARE_DAYS)) {
            Ok(n) => report.shares = n,
            Err(err) => warn!(kind = err.kind(), "could not prune ended shares"),
        }
        match db.prune_clipboard(self.config().clipboard.max_history) {
            Ok(n) => report.clipboard = n,
            Err(err) => warn!(kind = err.kind(), "could not prune clipboard history"),
        }
        let system_now: SystemTime = now.into();
        report.log_files = prune_logs(
            &self.state.data_dir.join("logs"),
            system_now,
            MAX_LOG_AGE,
            MAX_TOTAL_LOG_BYTES,
        );
        // A running upload or download may be using any file in there.
        if !self.has_active_transfers() {
            report.temp_files =
                sweep_temp_dir_older_than(&self.state.data_dir, system_now, TEMP_LEFTOVER_AGE);
        }
        if report != HousekeepingReport::default() {
            info!(
                transfers = report.transfers,
                shares = report.shares,
                clipboard = report.clipboard,
                log_files = report.log_files,
                temp_files = report.temp_files,
                "housekeeping removed old entries"
            );
        }
        report
    }
}
