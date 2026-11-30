//! Whether the user's People are online: the same measurement as device presence (a ping,
//! and which way its answer came), for accepted contacts.
//!
//! Limits, so that a long list of People costs little and says nothing it should not:
//! - only accepted contacts are pinged (never suggestions, never blocked ones), and their
//!   device answers only while it has this user accepted too;
//! - the background round runs at most every [`CONTACT_PRESENCE_EVERY`], pings at most
//!   [`MAX_PINGS_PER_ROUND`] contacts (the ones looked at longest ago first, so every contact
//!   gets its turn) and at most [`PING_CONCURRENCY`] at a time; two rounds never overlap;
//! - with `privacy.share_presence` off this device neither answers People's pings nor
//!   pings them (a ping says as much as its answer), and reports no presence for them.

use super::devices::PRESENCE_PING_TIMEOUT;
use super::LightningService;
use crate::events::AppEvent;
use crate::util::join_all;
use chrono::Utc;
use lightning_proto::{ChannelKind, Contact, ContactPresence, ContactState};
use std::collections::{HashMap, HashSet};
use std::sync::{PoisonError, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Semaphore};
use uuid::Uuid;

/// How often the background round looks at People. Twice the device period: they matter
/// less to the moment and there may be many more of them.
pub(super) const CONTACT_PRESENCE_EVERY: Duration = Duration::from_secs(60);
/// The most contacts pinged in one round. The rest keep what was last measured and come
/// first in the next round.
pub(super) const MAX_PINGS_PER_ROUND: usize = 64;
/// The most pings in flight at once.
pub(super) const PING_CONCURRENCY: usize = 8;

/// What the presence of People keeps in `CoreState` (part of `PeopleState`).
#[derive(Default)]
pub(crate) struct ContactPresenceState {
    /// The last measurement of each accepted contact, by contact id.
    known: RwLock<HashMap<Uuid, ContactPresence>>,
    /// Held for the length of a round; when the last one started.
    round: Mutex<Option<Instant>>,
}

impl ContactPresenceState {
    fn snapshot(&self) -> HashMap<Uuid, ContactPresence> {
        self.known
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn replace(&self, next: HashMap<Uuid, ContactPresence>) {
        *self.known.write().unwrap_or_else(PoisonError::into_inner) = next;
    }

    /// Drop what is known about `contact_id` (blocked or removed). Whether there was any.
    pub(crate) fn forget(&self, contact_id: Uuid) -> bool {
        self.known
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&contact_id)
            .is_some()
    }
}

/// The contacts to ping this round: accepted ones only, those never measured first, then
/// those measured longest ago, at most `max`.
fn due_for_ping(
    contacts: Vec<Contact>,
    known: &HashMap<Uuid, ContactPresence>,
    max: usize,
) -> Vec<Contact> {
    let mut accepted: Vec<Contact> = contacts
        .into_iter()
        .filter(|c| c.state == ContactState::Accepted)
        .collect();
    accepted.sort_by_key(|c| known.get(&c.id).map(|p| p.checked_at));
    accepted.truncate(max);
    accepted
}

impl LightningService {
    /// What the last rounds found about each accepted contact. Empty while this device does
    /// not share its presence.
    pub fn contact_presence(&self) -> Vec<ContactPresence> {
        if !self.config().privacy.share_presence {
            return Vec::new();
        }
        let accepted: HashSet<Uuid> = match self.state.db.list_contacts() {
            Ok(contacts) => contacts
                .into_iter()
                .filter(|c| c.state == ContactState::Accepted)
                .map(|c| c.id)
                .collect(),
            Err(_) => return Vec::new(),
        };
        let mut list: Vec<ContactPresence> = self
            .state
            .people
            .presence
            .snapshot()
            .into_values()
            .filter(|p| accepted.contains(&p.contact_id))
            .collect();
        list.sort_by_key(|p| p.contact_id);
        list
    }

    /// Ping accepted contacts now (up to [`MAX_PINGS_PER_ROUND`], those looked at longest
    /// ago first). Those that answer are online and get `last_seen_at` now; the UI hears of
    /// the round once (`AppEvent::ContactPresence`, and `ContactsUpdated` when someone was
    /// seen). Returns the node ids that answered, so that what is queued for them can be
    /// offered at once.
    ///
    /// Waits for a round that is already running to end first: rounds never overlap. Does
    /// nothing (and returns nothing) while this device does not share its presence. The
    /// background loop runs one every [`CONTACT_PRESENCE_EVERY`]; a caller that wants them
    /// more often is expected to limit itself.
    pub async fn refresh_contact_presence(&self) -> HashSet<String> {
        let mut round = self.state.people.presence.round.lock().await;
        *round = Some(Instant::now());
        self.contact_presence_round().await
    }

    /// [`refresh_contact_presence`](Self::refresh_contact_presence), unless the last round
    /// began less than [`CONTACT_PRESENCE_EVERY`] ago. For the background loop, which runs
    /// more often than that.
    pub(super) async fn refresh_contact_presence_if_due(&self) -> HashSet<String> {
        let Ok(mut round) = self.state.people.presence.round.try_lock() else {
            return HashSet::new();
        };
        // A little slack: the loop's own period is what spaces the rounds.
        let due_after = CONTACT_PRESENCE_EVERY.saturating_sub(Duration::from_secs(5));
        if round.is_some_and(|at| at.elapsed() < due_after) {
            return HashSet::new();
        }
        *round = Some(Instant::now());
        self.contact_presence_round().await
    }

    async fn contact_presence_round(&self) -> HashSet<String> {
        let presence = &self.state.people.presence;
        if !self.config().privacy.share_presence {
            self.forget_all_contact_presence();
            return HashSet::new();
        }
        let Ok(contacts) = self.state.db.list_contacts() else {
            return HashSet::new();
        };
        let known = presence.snapshot();
        let accepted: HashSet<Uuid> = contacts
            .iter()
            .filter(|c| c.state == ContactState::Accepted)
            .map(|c| c.id)
            .collect();
        let due = due_for_ping(contacts, &known, MAX_PINGS_PER_ROUND);

        let slots = Semaphore::new(PING_CONCURRENCY);
        let pings = due.into_iter().map(|contact| {
            let slots = &slots;
            async move {
                let reply = match slots.acquire().await {
                    Ok(_slot) => self
                        .p2p
                        .ping_node(&contact.node_id, PRESENCE_PING_TIMEOUT)
                        .await
                        .ok(),
                    Err(_) => None,
                };
                (contact, reply)
            }
        });
        let answers = join_all(pings).await;

        let now = Utc::now();
        let mut online = HashSet::new();
        // What was measured before and is not measured again keeps its value; contacts that
        // are no longer accepted drop out.
        let mut next: HashMap<Uuid, ContactPresence> = known
            .into_iter()
            .filter(|(id, _)| accepted.contains(id))
            .collect();
        for (contact, reply) in answers {
            // Blocked or removed while the pings ran: `update_contact` writes nothing for a
            // removed one, and one that is no longer accepted is not shown as seen.
            let still_accepted = match reply {
                Some(_) => matches!(
                    self.state.db.update_contact(contact.id, |c| {
                        if c.state == ContactState::Accepted {
                            c.last_seen_at = Some(now);
                        }
                    }),
                    Ok(Some(ref c)) if c.state == ContactState::Accepted
                ),
                None => matches!(
                    self.state.db.get_contact(contact.id),
                    Ok(Some(ref c)) if c.state == ContactState::Accepted
                ),
            };
            if !still_accepted {
                next.remove(&contact.id);
                continue;
            }
            let (channel, rtt_ms) = reply.unwrap_or((ChannelKind::Unknown, None));
            if reply.is_some() {
                online.insert(contact.node_id.clone());
            }
            next.insert(
                contact.id,
                ContactPresence {
                    contact_id: contact.id,
                    online: reply.is_some(),
                    channel,
                    rtt_ms,
                    checked_at: now,
                },
            );
        }
        // The setting may have been turned off while the pings ran.
        if !self.config().privacy.share_presence {
            presence.replace(HashMap::new());
            let _ = self
                .state
                .events
                .send(AppEvent::ContactPresence { contacts: vec![] });
            return HashSet::new();
        }
        // Blocked or removed while the pings ran without being pinged themselves: their
        // `forget` came before this round's result and must not be undone by it.
        if let Ok(contacts) = self.state.db.list_contacts() {
            let accepted_now: HashSet<Uuid> = contacts
                .into_iter()
                .filter(|c| c.state == ContactState::Accepted)
                .map(|c| c.id)
                .collect();
            next.retain(|id, _| accepted_now.contains(id));
        }
        let mut list: Vec<ContactPresence> = next.values().cloned().collect();
        list.sort_by_key(|p| p.contact_id);
        presence.replace(next);
        if !online.is_empty() {
            self.state.emit_contacts();
        }
        let _ = self
            .state
            .events
            .send(AppEvent::ContactPresence { contacts: list });
        online
    }

    /// Drop all that is known about People (`privacy.share_presence` was turned off) and,
    /// if there was anything, tell the UI with an empty list. Reads no config: it is called
    /// with the config lock held.
    pub(super) fn forget_all_contact_presence(&self) {
        let presence = &self.state.people.presence;
        let had_any = !presence.snapshot().is_empty();
        presence.replace(HashMap::new());
        if had_any {
            let _ = self
                .state
                .events
                .send(AppEvent::ContactPresence { contacts: vec![] });
        }
    }

    /// Drop the presence of a contact that was blocked or removed, and tell the UI.
    pub(super) fn forget_contact_presence(&self, contact_id: Uuid) {
        if self.state.people.presence.forget(contact_id) {
            let _ = self.state.events.send(AppEvent::ContactPresence {
                contacts: self.contact_presence(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;
    use lightning_proto::{ContactOrigin, DevicePlatform};

    fn contact(n: u8, state: ContactState) -> Contact {
        Contact {
            id: Uuid::from_bytes([n; 16]),
            node_id: format!("node-{n}"),
            name: format!("c{n}"),
            asserted_name: None,
            platform: DevicePlatform::default(),
            state,
            origin: ContactOrigin::default(),
            auto_accept: false,
            created_at: Utc::now(),
            last_transfer_at: None,
            last_seen_at: None,
        }
    }

    #[test]
    fn a_round_pings_accepted_contacts_the_least_recently_measured_first() {
        let now = Utc::now();
        let contacts = vec![
            contact(1, ContactState::Accepted),
            contact(2, ContactState::Blocked),
            contact(3, ContactState::Suggested),
            contact(4, ContactState::Accepted),
            contact(5, ContactState::Accepted),
            contact(6, ContactState::Accepted),
        ];
        let measured = |n: u8, ago: i64| {
            let id = Uuid::from_bytes([n; 16]);
            (
                id,
                ContactPresence {
                    contact_id: id,
                    online: true,
                    channel: ChannelKind::Relay,
                    rtt_ms: None,
                    checked_at: now - TimeDelta::seconds(ago),
                },
            )
        };
        // 1 was measured a moment ago, 4 long ago, 5 in between; 6 never.
        let known: HashMap<_, _> = [measured(1, 5), measured(4, 600), measured(5, 60)].into();
        let ids = |list: Vec<Contact>| {
            list.into_iter()
                .map(|c| c.id.as_bytes()[0])
                .collect::<Vec<_>>()
        };

        assert_eq!(
            ids(due_for_ping(contacts.clone(), &known, 10)),
            [6, 4, 5, 1]
        );
        // A capped round leaves out the freshest; they come first next time.
        assert_eq!(ids(due_for_ping(contacts, &known, 2)), [6, 4]);
    }
}
