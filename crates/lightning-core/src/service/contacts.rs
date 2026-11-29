//! People: other humans this device has exchanged files with, or added on purpose.
//!
//! Contacts are kept apart from trusted devices in code, not by convention. Nothing here
//! touches `trusted_devices`, the data-layer authorizer's leases or the clipboard: a contact
//! is never a trusted device (`is_trusted_node` reads `trusted_devices` only, and the schema
//! keeps a node out of both tables at once), so the clipboard, auto-accepting offers as a
//! device and the larger control-message budget stay out of a contact's reach. What a
//! contact does get is an answer to its pings once the user has accepted it, and a name.
//!
//! Identity: what a peer says its name is ([`PeerInfo`]) is display text, sanitised on
//! receipt. Who a peer is, is the node id of its connection.

use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use chrono::{TimeDelta, Utc};
use lightning_net::{DownloadOptions, DownloadedContent, NetError, ShareSource};
use lightning_proto::{
    sanitize_peer_name, Contact, ContactOrigin, ContactState, ControlMessage, DevicePlatform,
    PairedPeer, PeerInfo,
};
use lightning_storage::{ContactUpsert, StorageError};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use tracing::warn;
use uuid::Uuid;

/// A suggestion nobody acted on is forgotten after this long without a transfer.
const SUGGESTION_IDLE: TimeDelta = TimeDelta::days(90);
/// At most this many suggestions are kept; the least recently active go first.
const MAX_SUGGESTIONS: usize = 200;

/// How long the name a downloader gave is kept, waiting for its download to be delivered.
/// Longer than any lease (24 h), so a download that is still allowed still finds it.
const REQUESTER_MEMORY: Duration = Duration::from_secs(25 * 60 * 60);
/// Downloaders remembered at once. One per lease would do; the lease table holds 4096.
const MAX_REQUESTERS: usize = 4096;

/// What the people feature keeps in [`CoreState`].
#[derive(Default)]
pub(crate) struct PeopleState {
    pub(crate) invites: super::invites::InvitesState,
    /// Who each node that was allowed to download a share said it was, until its download
    /// is delivered: that is when a suggestion is made from it, not when it merely asked.
    requesters: Mutex<HashMap<(Uuid, String), (PeerInfo, Instant)>>,
}

impl PeopleState {
    fn remember_requester(&self, share_id: Uuid, node: &str, peer: PeerInfo, now: Instant) {
        let mut requesters = self
            .requesters
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if requesters.len() >= MAX_REQUESTERS {
            requesters.retain(|_, (_, at)| now.saturating_duration_since(*at) < REQUESTER_MEMORY);
        }
        if requesters.len() >= MAX_REQUESTERS {
            // Full of live entries: the oldest one loses its name. Its download, when it is
            // delivered, still updates a contact that exists; it only suggests none.
            let oldest = requesters
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                requesters.remove(&oldest);
            }
        }
        requesters.insert((share_id, node.to_owned()), (peer, now));
    }

    fn take_requester(&self, share_id: Uuid, node: &str, now: Instant) -> Option<PeerInfo> {
        self.requesters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(share_id, node.to_owned()))
            .filter(|(_, at)| now.saturating_duration_since(*at) < REQUESTER_MEMORY)
            .map(|(peer, _)| peer)
    }
}

/// The name a peer that gave none is shown under: the start of its key, which the user can
/// compare with what the other side shows.
pub(crate) fn unnamed(node_id: &str) -> String {
    let fingerprint: String = node_id.chars().take(8).collect();
    format!("Unnamed {fingerprint}")
}

pub(crate) fn contact_not_found() -> AppError {
    AppError::new(ErrorCode::ContactNotFound, "contact not found")
}

impl LightningService {
    /// Ping every accepted contact; those that answer (they have this user as a contact
    /// too, or as a device) get `last_seen_at` now, and the UI hears of it once. Returns
    /// their node ids, so that what is queued for them can be offered at once. Run with the
    /// device presence round.
    pub async fn refresh_contact_presence(&self) -> std::collections::HashSet<String> {
        let Ok(contacts) = self.state.db.list_contacts() else {
            return Default::default();
        };
        let pings = contacts
            .into_iter()
            .filter(|c| c.state == ContactState::Accepted)
            .map(|contact| async move {
                let answered = self
                    .p2p
                    .ping_node(&contact.node_id, super::devices::PRESENCE_PING_TIMEOUT)
                    .await
                    .is_ok();
                (contact, answered)
            });
        let now = Utc::now();
        let mut online = std::collections::HashSet::new();
        for (contact, answered) in crate::util::join_all(pings).await {
            if !answered {
                continue;
            }
            // Removed or blocked meanwhile: `update_contact` writes nothing for a removed one,
            // and a blocked one is not shown as seen.
            let seen = self.state.db.update_contact(contact.id, |c| {
                if c.state == ContactState::Accepted {
                    c.last_seen_at = Some(now);
                }
            });
            if matches!(seen, Ok(Some(ref c)) if c.state == ContactState::Accepted) {
                online.insert(contact.node_id);
            }
        }
        if !online.is_empty() {
            self.state.emit_contacts();
        }
        online
    }

    /// Everyone in People, suggestions and blocked ones included, most recently active first.
    pub fn list_contacts(&self) -> anyhow::Result<Vec<Contact>> {
        Ok(self.state.db.list_contacts()?)
    }

    /// "Add to People": a suggested (or blocked) contact becomes an accepted one.
    pub fn add_contact(&self, id: Uuid) -> anyhow::Result<Contact> {
        self.change_contact(id, |c| c.state = ContactState::Accepted)
    }

    /// What the user calls them. Sticks: the name they give themselves later does not
    /// replace it (it shows as `asserted_name`).
    pub fn rename_contact(&self, id: Uuid, name: &str) -> anyhow::Result<Contact> {
        let Some(name) = sanitize_peer_name(name) else {
            anyhow::bail!(AppError::new(ErrorCode::InvalidInput, "the name is empty"));
        };
        self.change_contact(id, |c| c.name = name)
    }

    /// "Always accept files" from this person.
    pub fn set_contact_auto_accept(&self, id: Uuid, auto_accept: bool) -> anyhow::Result<Contact> {
        self.change_contact(id, |c| c.auto_accept = auto_accept)
    }

    /// Everything from them is refused from now on, silently, and whatever they are
    /// downloading from this device right now is cut.
    pub fn block_contact(&self, id: Uuid) -> anyhow::Result<Contact> {
        let contact = self.change_contact(id, |c| {
            c.state = ContactState::Blocked;
            c.auto_accept = false;
        })?;
        self.state.authorizer.revoke_node(&contact.node_id);
        self.state.forget_offers_with(&contact.node_id);
        Ok(contact)
    }

    /// Forget them. They are a stranger again: a later transfer may suggest them anew.
    pub fn remove_contact(&self, id: Uuid) -> anyhow::Result<bool> {
        let node = self.state.db.get_contact(id)?.map(|c| c.node_id);
        let removed = self.state.db.remove_contact(id)?;
        if removed {
            self.state.emit_contacts();
        }
        if let Some(node) = node {
            self.state.forget_offers_with(&node);
        }
        Ok(removed)
    }

    fn change_contact(
        &self,
        id: Uuid,
        change: impl FnOnce(&mut Contact),
    ) -> anyhow::Result<Contact> {
        let contact = self
            .state
            .db
            .update_contact(id, change)?
            .ok_or_else(contact_not_found)?;
        self.state.emit_contacts();
        Ok(contact)
    }

    /// Download a link share as this device: tell the sender who is asking (if the user
    /// shares that) and, once the files are here, remember the sender as a suggestion.
    pub(super) async fn download_from_peer(
        &self,
        share_id: Uuid,
        source: &ShareSource,
        password: Option<String>,
        out_dir: &Path,
        mut options: DownloadOptions,
    ) -> Result<DownloadedContent, NetError> {
        options.requester = self.state.own_peer_info();
        let downloaded = self
            .p2p
            .download_share_from(share_id, source, password, out_dir, &options)
            .await?;
        // The node the files came from: the link's, which the connection authenticated.
        let sender = source.node_id();
        if sender != self.node_id() {
            self.state.record_transfer_peer(
                &sender,
                downloaded.sender.clone(),
                ContactOrigin::ReceivedFrom,
            );
        }
        Ok(downloaded)
    }
}

impl CoreState {
    /// What this device says about its user, or nothing when the user does not share it.
    pub(crate) fn own_peer_info(&self) -> Option<PeerInfo> {
        let config = self.config.read().expect("cfg lock");
        if !config.privacy.share_identity {
            return None;
        }
        let name = config
            .display_name
            .as_deref()
            .and_then(sanitize_peer_name)
            .or_else(|| sanitize_peer_name(&config.device_name))?;
        Some(PeerInfo {
            name,
            platform: DevicePlatform::current(),
        })
    }

    /// The node's contact row, if it has one. A database that cannot be read answers no.
    fn contact_for(&self, node_id: &str) -> Option<Contact> {
        self.db.find_contact_by_node_id(node_id).ok().flatten()
    }

    /// Whether a ping from `node_id` is answered: the user's own devices and the people the
    /// user has accepted. Strangers holding an old link learn nothing about when this device
    /// is online.
    pub(crate) fn answers_ping(&self, node_id: &str) -> bool {
        self.is_trusted_node(node_id)
            || self
                .contact_for(node_id)
                .is_some_and(|c| c.state == ContactState::Accepted)
    }

    pub(crate) fn is_blocked_node(&self, node_id: &str) -> bool {
        self.contact_for(node_id)
            .is_some_and(|c| c.state == ContactState::Blocked)
    }

    /// Answer a download request, and remember who asked when it is allowed. Tells the
    /// downloader who is sending, with the yes only.
    pub(crate) async fn authorize_share_from(
        &self,
        remote_node_id: &str,
        share_id: Uuid,
        password: Option<String>,
        requester: Option<PeerInfo>,
    ) -> ControlMessage {
        let mut reply = self
            .authorize_share(remote_node_id, share_id, password)
            .await;
        if let ControlMessage::AuthorizeResponse {
            allowed: true,
            sender,
            ..
        } = &mut reply
        {
            if let Some(requester) = requester.and_then(PeerInfo::sanitized) {
                self.people
                    .remember_requester(share_id, remote_node_id, requester, Instant::now());
            }
            *sender = self.own_peer_info();
            self.direct_send_authorized(share_id, remote_node_id);
        }
        reply
    }

    /// A download of `scopes` by `node` was delivered: the node becomes a suggestion (or an
    /// existing contact's last transfer moves up).
    pub(crate) fn delivered_to_peer(&self, scopes: &[Uuid], node: &str) {
        let now = Instant::now();
        let mut requester = None;
        for share_id in scopes {
            let named = self.people.take_requester(*share_id, node, now);
            requester = requester.or(named);
        }
        self.record_transfer_peer(node, requester, ContactOrigin::SentTo);
    }

    /// A link transfer with `node` finished. A contact that exists gets the time and the
    /// name the peer gave this time; a stranger that gave a name becomes a suggestion. A
    /// trusted device is no contact, and a blocked contact stays exactly as it is.
    pub(crate) fn record_transfer_peer(
        &self,
        node: &str,
        peer: Option<PeerInfo>,
        origin: ContactOrigin,
    ) {
        let peer = peer.and_then(PeerInfo::sanitized);
        let now = Utc::now();
        let upsert = self.db.upsert_contact_by_node(
            node,
            || {
                let peer = peer.clone()?;
                Some(Contact {
                    id: Uuid::new_v4(),
                    node_id: node.to_owned(),
                    name: peer.name.clone(),
                    asserted_name: Some(peer.name),
                    platform: peer.platform,
                    state: ContactState::Suggested,
                    origin,
                    auto_accept: false,
                    created_at: now,
                    last_transfer_at: Some(now),
                    last_seen_at: None,
                })
            },
            |contact| {
                if contact.state == ContactState::Blocked {
                    return false;
                }
                contact.last_transfer_at = Some(now);
                if let Some(peer) = &peer {
                    contact.asserted_name = Some(peer.name.clone());
                    contact.platform = peer.platform;
                }
                true
            },
        );
        match upsert {
            Ok(ContactUpsert::Written(_)) => {
                if let Err(err) = self
                    .db
                    .prune_suggested_contacts(now - SUGGESTION_IDLE, MAX_SUGGESTIONS)
                {
                    warn!(%err, "could not prune suggested contacts");
                }
                self.emit_contacts();
            }
            Ok(_) => {}
            Err(err) => warn!(%err, "could not remember the other side of a transfer"),
        }
    }

    /// Make `node` an accepted contact, as a pairing through an invite does. A node that
    /// is a trusted device stays one: that is the stronger relation, and the user agreed
    /// to it already.
    pub(crate) fn pair_contact(
        &self,
        node: &str,
        peer: Option<PeerInfo>,
    ) -> Result<PairedPeer, StorageError> {
        if let Some(device) = self.db.find_device_by_node_id(node)? {
            return Ok(PairedPeer::Device(device));
        }
        let peer = peer.and_then(PeerInfo::sanitized);
        let now = Utc::now();
        let upsert = self.db.upsert_contact_by_node(
            node,
            || {
                Some(Contact {
                    id: Uuid::new_v4(),
                    node_id: node.to_owned(),
                    name: peer
                        .as_ref()
                        .map_or_else(|| unnamed(node), |p| p.name.clone()),
                    asserted_name: peer.as_ref().map(|p| p.name.clone()),
                    platform: peer.as_ref().map(|p| p.platform).unwrap_or_default(),
                    state: ContactState::Accepted,
                    origin: ContactOrigin::Invite,
                    auto_accept: false,
                    created_at: now,
                    last_transfer_at: None,
                    last_seen_at: Some(now),
                })
            },
            |contact| {
                contact.state = ContactState::Accepted;
                contact.last_seen_at = Some(now);
                if let Some(peer) = &peer {
                    contact.asserted_name = Some(peer.name.clone());
                    contact.platform = peer.platform;
                }
                true
            },
        )?;
        let contact = match upsert {
            ContactUpsert::Written(contact) | ContactUpsert::Unchanged(contact) => contact,
            // Paired as a device since the lookup above (`Skipped` cannot happen: the closure
            // always creates one).
            ContactUpsert::IsDevice | ContactUpsert::Skipped => {
                return match self.db.find_device_by_node_id(node)? {
                    Some(device) => Ok(PairedPeer::Device(device)),
                    None => Err(StorageError::NotFound("contact".into())),
                };
            }
        };
        self.emit_contacts();
        Ok(PairedPeer::Person(contact))
    }

    pub(crate) fn emit_contacts(&self) {
        match self.db.list_contacts() {
            Ok(contacts) => {
                let _ = self.events.send(AppEvent::ContactsUpdated { contacts });
            }
            Err(err) => warn!(%err, "could not list contacts"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anna() -> PeerInfo {
        PeerInfo {
            name: "Anna".into(),
            platform: DevicePlatform::Windows,
        }
    }

    #[test]
    fn a_requester_is_remembered_per_share_and_node_until_taken_or_stale() {
        let people = PeopleState::default();
        let (share, other) = (Uuid::new_v4(), Uuid::new_v4());
        let now = Instant::now();
        people.remember_requester(share, "node", anna(), now);
        assert_eq!(people.take_requester(other, "node", now), None);
        assert_eq!(people.take_requester(share, "else", now), None);
        assert_eq!(people.take_requester(share, "node", now), Some(anna()));
        // Taken once.
        assert_eq!(people.take_requester(share, "node", now), None);

        people.remember_requester(share, "node", anna(), now);
        assert_eq!(
            people.take_requester(share, "node", now + REQUESTER_MEMORY),
            None
        );
    }

    #[test]
    fn the_requester_memory_is_bounded() {
        let people = PeopleState::default();
        let share = Uuid::new_v4();
        let start = Instant::now();
        for i in 0..MAX_REQUESTERS + 10 {
            let at = start + Duration::from_millis(i as u64);
            people.remember_requester(share, &format!("node-{i}"), anna(), at);
        }
        let held = people.requesters.lock().unwrap().len();
        assert_eq!(held, MAX_REQUESTERS);
        let later = start + Duration::from_secs(1);
        // The oldest made room; the newest are there.
        assert_eq!(people.take_requester(share, "node-0", later), None);
        assert!(people
            .take_requester(share, &format!("node-{}", MAX_REQUESTERS + 9), later)
            .is_some());
    }
}
