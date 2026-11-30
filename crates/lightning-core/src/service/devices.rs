use super::invites::paired_name;
use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use crate::util::join_all;
use chrono::{DateTime, Utc};
use lightning_net::{ControlError, NetError, PingReply};
use lightning_proto::{ChannelKind, DevicePresence, PeerInfo, TrustedDevice};
use lightning_storage::StorageError;
use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};
use tracing::warn;
use uuid::Uuid;

pub(super) const PRESENCE_PING_TIMEOUT: Duration = Duration::from_secs(5);
/// An iPhone has no P2P node; it counts as "recently active" this long after its last bridge call.
const BRIDGE_RECENT: chrono::TimeDelta = chrono::TimeDelta::minutes(5);

/// What the devices feature keeps in [`CoreState`].
#[derive(Default)]
pub(crate) struct DevicesState {
    /// Last measured reachability of each trusted device.
    pub(crate) presence: RwLock<HashMap<Uuid, DevicePresence>>,
    /// Desktops whose last ping said they have this one as a device too (node id -> when,
    /// and what else it said). Only those get the clipboard: a row that exists on this side
    /// alone (pasted under 0.1.0, or removed on the other side since) must not receive what
    /// the user copies.
    trusted_back: RwLock<HashMap<String, TrustedBack>>,
}

/// A desktop that has this one as one of its own devices, as its last ping answer said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrustedBack {
    at: Instant,
    /// It takes ephemeral clipboard pushes (keeps them out of its history).
    pub(crate) ephemeral_clipboard: bool,
}

/// How long a ping's word that a desktop trusts this one back is taken for the clipboard.
const TRUSTED_BACK_FOR: Duration = Duration::from_secs(10 * 60);

impl DevicesState {
    /// Remember what a ping answer said about `node_id` trusting this device back.
    pub(crate) fn note_ping_reply(&self, node_id: &str, reply: &PingReply, now: Instant) {
        let mut known = self.trusted_back.write().expect("trusted-back lock");
        if reply.as_device {
            known.insert(
                node_id.to_owned(),
                TrustedBack {
                    at: now,
                    ephemeral_clipboard: reply.ephemeral_clipboard,
                },
            );
        } else {
            known.remove(node_id);
        }
    }

    /// What a ping said, if it said so recently.
    pub(crate) fn trusted_back(&self, node_id: &str, now: Instant) -> Option<TrustedBack> {
        self.trusted_back
            .read()
            .expect("trusted-back lock")
            .get(node_id)
            .filter(|known| now.saturating_duration_since(known.at) < TRUSTED_BACK_FOR)
            .copied()
    }

    pub(crate) fn forget_trusted_back(&self, node_id: &str) {
        self.trusted_back
            .write()
            .expect("trusted-back lock")
            .remove(node_id);
    }
}

impl LightningService {
    pub fn list_devices(&self) -> anyhow::Result<Vec<TrustedDevice>> {
        Ok(self.state.db.list_devices()?)
    }

    pub fn remove_device(&self, id: Uuid) -> anyhow::Result<bool> {
        let node_id = match self.state.db.find_device_by_id(id) {
            Ok(Some(device)) => device.iroh_node_id,
            _ => None,
        };
        // Files queued for a removed phone can never be fetched again.
        let queued = self.state.db.list_outbox(Some(id))?;
        for item in &queued {
            self.discard_outbox_item(item)?;
        }
        if !queued.is_empty() {
            self.state.emit_outbox();
        }
        let removed = self.state.db.remove_device(id)?;
        // A phone: its re-link code goes, and the bridge closes within one expiry round
        // (15 s) if this was the last phone. A caller that wants it closed at once calls
        // `stop_bridge_if_unused` after this.
        self.state.forget_phone(id);
        if let Some(node_id) = node_id {
            self.state.devices.forget_trusted_back(&node_id);
            // Whatever it was in the middle of fetching stops with the trust: its leases
            // go, and the transfers running on them are cut.
            self.state.authorizer.revoke_node(&node_id);
            self.state.forget_offers_with(&node_id);
        }
        self.state
            .devices
            .presence
            .write()
            .expect("presence lock")
            .remove(&id);
        Ok(removed)
    }

    /// Change a device's options and return the device as it is now stored, so the UI can
    /// show what the database holds rather than what it asked for.
    pub fn update_device_options(
        &self,
        id: Uuid,
        auto_accept_files: bool,
        sync_clipboard: bool,
    ) -> anyhow::Result<TrustedDevice> {
        self.store_device_options(id, auto_accept_files, sync_clipboard)?
            .ok_or_else(|| device_not_found().into())
    }

    /// [`update_device_options`](Self::update_device_options) without the stored row:
    /// `false` when the device no longer exists. Kept for callers that predate it.
    pub fn set_device_options(
        &self,
        id: Uuid,
        auto_accept_files: bool,
        sync_clipboard: bool,
    ) -> anyhow::Result<bool> {
        Ok(self
            .store_device_options(id, auto_accept_files, sync_clipboard)?
            .is_some())
    }

    fn store_device_options(
        &self,
        id: Uuid,
        auto_accept_files: bool,
        sync_clipboard: bool,
    ) -> anyhow::Result<Option<TrustedDevice>> {
        Ok(self.state.db.update_device(id, |device| {
            device.auto_accept_files = auto_accept_files;
            device.sync_clipboard = sync_clipboard;
        })?)
    }

    pub fn device_presence(&self) -> Vec<DevicePresence> {
        self.state
            .devices
            .presence
            .read()
            .expect("presence lock")
            .values()
            .cloned()
            .collect()
    }

    /// Ping every trusted desktop, refresh iPhones from their last bridge call, and broadcast the
    /// result. Devices that answer get their `last_seen_at` bumped.
    pub async fn refresh_presence(&self) -> Vec<DevicePresence> {
        let Ok(devices) = self.state.db.list_devices() else {
            return self.device_presence();
        };
        let pings = devices.iter().map(|d| async move {
            let probe = match d.iroh_node_id {
                Some(ref node_id) => {
                    let reply = self
                        .p2p
                        .ping_node_reply(node_id, PRESENCE_PING_TIMEOUT)
                        .await;
                    match &reply {
                        Ok(reply) => {
                            self.state
                                .devices
                                .note_ping_reply(node_id, reply, Instant::now())
                        }
                        Err(err) if is_not_paired(err) => {
                            self.state.devices.forget_trusted_back(node_id)
                        }
                        Err(_) => {}
                    }
                    Some(reply.map(|reply| (reply.channel, reply.rtt_ms, reply.on_lan)))
                }
                None => None,
            };
            (d.id, probe)
        });
        let probes = join_all(pings).await;

        // The pings can take seconds (one unreachable desktop is enough), and the user may
        // have changed or removed devices meanwhile. `devices` is only good for knowing whom
        // to ping: everything below works on the rows as they are now, and `update_device`
        // skips a device that has been removed instead of writing it back.
        let now = Utc::now();
        let mut next = HashMap::new();
        for (device_id, probe) in probes {
            let current = match probe {
                Some(Ok(_)) => self.state.mark_device_seen(device_id, now),
                Some(Err(_)) | None => self.state.db.find_device_by_id(device_id).ok().flatten(),
            };
            let Some(device) = current else {
                continue;
            };
            let presence = match probe {
                Some(Ok((channel, rtt_ms, on_lan))) => DevicePresence {
                    device_id,
                    online: true,
                    channel,
                    rtt_ms,
                    checked_at: now,
                    not_trusted_back: false,
                    on_lan,
                },
                None => DevicePresence {
                    device_id,
                    online: device.last_seen_at.is_some_and(|t| now - t < BRIDGE_RECENT),
                    channel: ChannelKind::LanBridge,
                    rtt_ms: None,
                    checked_at: now,
                    not_trusted_back: false,
                    on_lan: false,
                },
                Some(Err(err)) => DevicePresence {
                    device_id,
                    online: false,
                    channel: ChannelKind::Unknown,
                    rtt_ms: None,
                    checked_at: now,
                    not_trusted_back: is_not_paired(&err),
                    on_lan: false,
                },
            };
            next.insert(device_id, presence);
        }
        let list: Vec<DevicePresence> = next.values().cloned().collect();
        *self.state.devices.presence.write().expect("presence lock") = next;
        let _ = self.state.events.send(AppEvent::DevicePresence {
            devices: list.clone(),
        });
        list
    }
}

/// The peer answered a ping, and said no: it has this device neither as one of its own nor
/// as an accepted contact.
pub(super) fn is_not_paired(err: &NetError) -> bool {
    matches!(err, NetError::Other(err)
        if matches!(err.downcast_ref::<ControlError>(), Some(ControlError::NotPaired)))
}

pub(super) fn device_not_found() -> AppError {
    AppError::new(ErrorCode::DeviceNotFound, "device not found")
}

impl CoreState {
    /// Make `node_id` one of the user's trusted desktops, as pairing through an invite does:
    /// files without asking and clipboard sync, which is what both users were told and
    /// confirmed. A contact row for the node goes (a node is never both); an existing device
    /// keeps its options and takes the name it gives now.
    pub(crate) fn pair_device(
        &self,
        node_id: &str,
        peer: Option<PeerInfo>,
    ) -> Result<TrustedDevice, StorageError> {
        let peer = peer.and_then(PeerInfo::sanitized);
        if let Some(existing) = self.db.find_device_by_node_id(node_id)? {
            let renamed = self.db.update_device(existing.id, |device| {
                if let Some(peer) = &peer {
                    device.name = peer.name.clone();
                    device.platform = peer.platform;
                }
            })?;
            // `None`: removed since the lookup. Then this is a fresh pairing after all.
            if let Some(device) = renamed {
                return Ok(device);
            }
        }
        let was_contact = self.db.find_contact_by_node_id(node_id)?.is_some();
        let device = TrustedDevice {
            id: Uuid::new_v4(),
            name: paired_name(node_id, peer.as_ref()),
            platform: peer.as_ref().map(|p| p.platform).unwrap_or_default(),
            iroh_node_id: Some(node_id.to_owned()),
            bridge_token_hash: None,
            bridge_key_hex: None,
            auto_accept_files: true,
            sync_clipboard: true,
            last_seen_at: Some(Utc::now()),
            created_at: Utc::now(),
        };
        // Trust is this row and nothing at the data layer: a trusted device fetches a share
        // the way anyone does, by authorising for it and getting a lease. The schema drops
        // the node's contact row in the same statement.
        if let Err(err) = self.db.insert_device(&device) {
            // A pairing of the same node running alongside this one (the joiner asking again
            // while its first request is being stored) got there first. The node is paired,
            // which is all this call was for.
            return match self.db.find_device_by_node_id(node_id)? {
                Some(device) => Ok(device),
                None => Err(err),
            };
        }
        if was_contact {
            self.emit_contacts();
        }
        Ok(device)
    }

    /// Whether `node_id` is one of the user's trusted desktops. A database that cannot be
    /// read answers no: this decides how much a peer may send before anyone looks at it.
    pub(crate) fn is_trusted_node(&self, node_id: &str) -> bool {
        matches!(self.db.find_device_by_node_id(node_id), Ok(Some(_)))
    }

    /// Record that a trusted device was just heard from, and return it as it is now stored.
    /// `None` means it is no longer a trusted device: it was removed since the caller looked
    /// it up, and whatever the caller was about to allow must not happen.
    ///
    /// The timestamp itself is best effort. A database that cannot be written (a full disk)
    /// must not make a device that is still paired look unpaired, so then the stored row is
    /// returned unchanged.
    pub(crate) fn mark_device_seen(&self, id: Uuid, at: DateTime<Utc>) -> Option<TrustedDevice> {
        match self
            .db
            .update_device(id, |device| device.last_seen_at = Some(at))
        {
            Ok(current) => current,
            Err(err) => {
                warn!(%err, "could not record that a trusted device was seen");
                self.db.find_device_by_id(id).ok().flatten()
            }
        }
    }
}
