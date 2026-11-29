//! Outbox: files waiting for a bridge-paired phone to download.
//!
//! An item does not wait forever. It goes [`KEEP_UNCLAIMED`] after it was queued, or
//! [`KEEP_AFTER_DOWNLOAD`] after the phone last fetched it, whichever comes first; with it
//! goes the zip this app built for a folder. The user's own files are never touched.

use super::devices::device_not_found;
use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use chrono::{DateTime, TimeDelta, Utc};
use lightning_proto::OutboxItem;
use std::path::{Path, PathBuf};
use tracing::{info, warn};
use uuid::Uuid;

/// How long a queued file waits for a phone that never fetches it.
const KEEP_UNCLAIMED: TimeDelta = TimeDelta::days(7);
/// How long a file stays listed after the phone fetched it, in case it wants it again.
const KEEP_AFTER_DOWNLOAD: TimeDelta = TimeDelta::hours(24);

/// When `item` leaves the queue by itself.
fn expires_at(item: &OutboxItem) -> DateTime<Utc> {
    let unclaimed = item.created_at + KEEP_UNCLAIMED;
    match item.last_downloaded_at {
        Some(downloaded) => unclaimed.min(downloaded + KEEP_AFTER_DOWNLOAD),
        None => unclaimed,
    }
}

impl LightningService {
    /// Queue files for a phone. Each file becomes one item; each folder is zipped into one item.
    pub async fn queue_for_phone(
        &self,
        device_id: Uuid,
        paths: Vec<PathBuf>,
    ) -> anyhow::Result<Vec<OutboxItem>> {
        let device = self
            .state
            .db
            .find_device_by_id(device_id)?
            .ok_or_else(device_not_found)?;
        if device.bridge_token_hash.is_none() {
            anyhow::bail!(AppError::new(
                ErrorCode::DeviceKindMismatch,
                format!("{} is not paired as a phone", device.name),
            ));
        }
        let archive_dir = self.state.outbox_archive_dir();
        let mut queued = Vec::new();
        for path in paths {
            let meta = tokio::fs::metadata(&path).await?;
            let base_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".into());
            let id = Uuid::new_v4();
            let (serve_path, name, is_temp_archive) = if meta.is_dir() {
                create_private_dir(&archive_dir)?;
                let zip_path = archive_dir.join(format!("{id}.zip"));
                let src = vec![path.clone()];
                let dest = zip_path.clone();
                let packed = tokio::task::spawn_blocking(move || {
                    lightning_storage::pack_paths_to_zip(&src, &dest)
                })
                .await;
                if !matches!(packed, Ok(Ok(_))) {
                    // Half a zip with no row pointing at it would stay for good.
                    let _ = tokio::fs::remove_file(&zip_path).await;
                }
                packed??;
                (zip_path, format!("{base_name}.zip"), true)
            } else {
                (path.clone(), base_name, false)
            };
            let size_bytes = tokio::fs::metadata(&serve_path).await?.len();
            let item = OutboxItem {
                id,
                target_device_id: device.id,
                name,
                size_bytes,
                path: serve_path,
                is_temp_archive,
                downloads: 0,
                last_downloaded_at: None,
                created_at: Utc::now(),
            };
            if let Err(err) = self.state.db.insert_outbox(&item) {
                self.state.remove_archive_of(&item);
                return Err(err.into());
            }
            queued.push(item);
        }
        self.state.emit_outbox();
        Ok(queued)
    }

    /// Everything queued for phones, newest first.
    pub fn list_outbox(&self) -> anyhow::Result<Vec<OutboxItem>> {
        Ok(self.state.db.list_outbox(None)?)
    }

    pub fn remove_outbox_item(&self, id: Uuid) -> anyhow::Result<bool> {
        let Some(item) = self.state.db.get_outbox(id)? else {
            return Ok(false);
        };
        self.state.discard_outbox_item(&item)?;
        self.state.emit_outbox();
        Ok(true)
    }

    /// Remove every item the phone has already fetched. Returns how many there were.
    pub fn clear_downloaded_outbox(&self) -> anyhow::Result<usize> {
        let downloaded: Vec<OutboxItem> = self
            .state
            .db
            .list_outbox(None)?
            .into_iter()
            .filter(|item| item.downloads > 0)
            .collect();
        for item in &downloaded {
            self.state.discard_outbox_item(item)?;
        }
        if !downloaded.is_empty() {
            self.state.emit_outbox();
        }
        Ok(downloaded.len())
    }

    pub(super) fn discard_outbox_item(&self, item: &OutboxItem) -> anyhow::Result<()> {
        self.state.discard_outbox_item(item)
    }

    /// One round of expiry: drop the items whose time is up. Returns how many went.
    pub(super) fn expire_outbox_once(&self) -> usize {
        self.state.expire_outbox(Utc::now())
    }
}

impl CoreState {
    fn outbox_archive_dir(&self) -> PathBuf {
        self.data_dir.join("outbox")
    }

    /// What is queued for one phone, newest first.
    pub(crate) fn outbox_for_device(&self, device_id: Uuid) -> Vec<OutboxItem> {
        self.db.list_outbox(Some(device_id)).unwrap_or_default()
    }

    /// Tell the frontend what is queued now.
    pub(crate) fn emit_outbox(&self) {
        if let Ok(items) = self.db.list_outbox(None) {
            let _ = self.events.send(AppEvent::OutboxUpdated { items });
        }
    }

    /// The phone has the whole file: count the download.
    pub(crate) fn count_outbox_download(&self, item_id: Uuid) {
        // `None`: the item was removed on the desktop while the phone was fetching it.
        // Counting the download must not put it back in the queue.
        let counted = self.db.update_outbox(item_id, |current| {
            current.downloads += 1;
            current.last_downloaded_at = Some(Utc::now());
        });
        if let Ok(Some(_)) = counted {
            self.emit_outbox();
        }
    }

    /// The phone dismissed an item from its list. Only its own items: `false` for anything else.
    pub(crate) fn dismiss_outbox_item(&self, device_id: Uuid, item_id: Uuid) -> bool {
        let Ok(Some(item)) = self.db.get_outbox(item_id) else {
            return false;
        };
        if item.target_device_id != device_id || self.discard_outbox_item(&item).is_err() {
            return false;
        }
        self.emit_outbox();
        true
    }

    pub(crate) fn discard_outbox_item(&self, item: &OutboxItem) -> anyhow::Result<()> {
        self.remove_archive_of(item);
        self.db.delete_outbox(item.id)?;
        Ok(())
    }

    /// Delete the zip built for `item`, if it is one of ours. Never the user's own file, and
    /// never anything outside the archive directory, whatever the row says.
    fn remove_archive_of(&self, item: &OutboxItem) {
        if item.is_temp_archive && item.path.parent() == Some(self.outbox_archive_dir().as_path()) {
            let _ = std::fs::remove_file(&item.path);
        }
    }

    /// Drop every queued item whose time is up at `now`. Returns how many went.
    pub(crate) fn expire_outbox(&self, now: DateTime<Utc>) -> usize {
        let Ok(items) = self.db.list_outbox(None) else {
            return 0;
        };
        let mut expired = 0;
        for item in items.iter().filter(|item| expires_at(item) <= now) {
            match self.discard_outbox_item(item) {
                Ok(()) => expired += 1,
                Err(err) => warn!(%err, "could not remove an expired outbox item"),
            }
        }
        if expired > 0 {
            info!(expired, "removed expired files from the phone queue");
            self.emit_outbox();
        }
        expired
    }

    /// Delete archives in the outbox directory that no queued item uses: a zip whose packing
    /// was cut short by a crash, or whose row could not be written.
    ///
    /// Call only once this process owns the data directory (see `fail_interrupted_transfers`):
    /// a second instance must not delete the archive the first one is still writing.
    pub(crate) fn sweep_outbox_archives(&self) {
        let dir = self.outbox_archive_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        let Ok(items) = self.db.list_outbox(None) else {
            // Without the list every archive would look unused.
            return;
        };
        let in_use: Vec<&Path> = items
            .iter()
            .filter(|item| item.is_temp_archive)
            .map(|item| item.path.as_path())
            .collect();
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
            if is_file && !in_use.contains(&path.as_path()) && std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        if removed > 0 {
            info!(removed, "removed archives no queued file uses");
        }
    }
}

/// The archives are copies of the user's folders: readable by the owner only.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(created: DateTime<Utc>, downloaded: Option<DateTime<Utc>>) -> OutboxItem {
        OutboxItem {
            id: Uuid::new_v4(),
            target_device_id: Uuid::new_v4(),
            name: "a.txt".into(),
            size_bytes: 1,
            path: "/tmp/a.txt".into(),
            is_temp_archive: false,
            downloads: u32::from(downloaded.is_some()),
            last_downloaded_at: downloaded,
            created_at: created,
        }
    }

    #[test]
    fn an_item_expires_a_week_after_queueing_or_a_day_after_its_download() {
        let queued = Utc::now();
        assert_eq!(expires_at(&item(queued, None)), queued + TimeDelta::days(7));

        let fetched = queued + TimeDelta::hours(1);
        assert_eq!(
            expires_at(&item(queued, Some(fetched))),
            fetched + TimeDelta::hours(24)
        );

        // Fetched on the last day: the week is still the limit.
        let late = queued + TimeDelta::days(7) - TimeDelta::hours(1);
        assert_eq!(
            expires_at(&item(queued, Some(late))),
            queued + TimeDelta::days(7)
        );
    }
}
