//! Invites: pairing a device, or adding a person, with one code shown on one side and pasted
//! (or scanned) on the other.
//!
//! The inviter keeps a 128-bit secret in memory for ten minutes and puts it in the code with
//! its node id. The joiner, after its user confirmed what the relation means, dials that node
//! id and presents the invite's id and secret in a `PairRequest`. The inviter checks the secret
//! (in constant time, once; five wrong secrets kill that invite) and stores the joiner under the node id of
//! the connection; the joiner stores the inviter under the node id it dialled, which the
//! connection authenticated too. So one paste makes the relation mutual, and each side agreed:
//! one by making the invite, the other by confirming it. A restart of the inviter forgets its
//! invites.

use super::contacts::unnamed;
use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::lan::qr_svg;
use crate::state::CoreState;
use chrono::{DateTime, TimeDelta, Utc};
use lightning_net::{NetError, PublicKey};
use lightning_proto::{
    refusal, ControlMessage, DeviceCode, DevicePlatform, InviteCode, LightningTicket, PairKind,
    PairedPeer, PeerInfo, DEVICE_CODE_PREFIX,
};
use lightning_storage::StorageError;
use rand::RngCore;
use serde::Serialize;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tracing::{info, warn};
use uuid::Uuid;

/// How long an invite can be used.
const INVITE_TTL: Duration = Duration::from_secs(10 * 60);
/// Invites waiting to be used at once. Making another drops the oldest.
const MAX_LIVE_INVITES: usize = 5;
/// Wrong secrets an invite survives. A wrong secret counts only against the invite whose id it
/// came with: the id is in the code, so a peer that never saw the code (anyone holding one of
/// this device's share links knows its node id) cannot use up the attempts of a pending invite.
const MAX_WRONG_ATTEMPTS: u8 = 5;
/// The joiner's clock may be ahead of the inviter's; an invite is only called expired here
/// once it is past its time by more than this. The inviter has the last word anyway.
const CLOCK_SKEW: TimeDelta = TimeDelta::minutes(5);

const SECRET_BYTES: usize = 16;

/// An invite to show: as a code to copy and as a QR code.
#[derive(Debug, Clone, Serialize)]
pub struct Invite {
    pub id: Uuid,
    pub kind: PairKind,
    pub uri: String,
    pub qr_svg: String,
    pub expires_at: DateTime<Utc>,
}

/// What a pasted invite says, for the confirmation the joiner sees before anything is sent.
#[derive(Debug, Clone, Serialize)]
pub struct InviteDetails {
    pub kind: PairKind,
    /// The inviter's node id; its start is the key fingerprint to compare.
    pub node_id: String,
    /// The name the inviter gave, sanitised. Display only: anyone can write any name.
    pub name: Option<String>,
    pub platform: DevicePlatform,
    pub expires_at: DateTime<Utc>,
    /// Past its time by this device's clock: accepting it will most likely fail.
    pub expired: bool,
    /// The inviter as it is stored here already, if it is.
    pub known_as: Option<PairedPeer>,
}

struct Pending {
    id: Uuid,
    kind: PairKind,
    secret: [u8; SECRET_BYTES],
    deadline: Instant,
    wrong_attempts: u8,
    /// The node that used it. Kept until the deadline, so that a joiner whose answer got
    /// lost can ask again and be told yes again; nobody else can use it.
    used_by: Option<String>,
}

impl Pending {
    fn is_live(&self, now: Instant) -> bool {
        now < self.deadline && self.wrong_attempts < MAX_WRONG_ATTEMPTS
    }
}

/// What the inviter makes of a `PairRequest`.
#[derive(Debug, PartialEq, Eq)]
enum Redeemed {
    /// A live invite of this kind, unused: the node is now its user.
    New(Uuid),
    /// This node used this invite before. Pair again; it changes nothing.
    Again(Uuid),
    /// No such invite (any more).
    Refused,
}

/// The invites this device has made and not yet seen used or expire. Memory only.
#[derive(Default)]
pub(crate) struct InvitesState {
    pending: Mutex<Vec<Pending>>,
}

impl InvitesState {
    fn pending(&self) -> std::sync::MutexGuard<'_, Vec<Pending>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new invite with a fresh secret, valid from `now`.
    fn issue(&self, kind: PairKind, now: Instant) -> (Uuid, [u8; SECRET_BYTES]) {
        let mut secret = [0u8; SECRET_BYTES];
        rand::thread_rng().fill_bytes(&mut secret);
        let id = Uuid::new_v4();
        let mut pending = self.pending();
        pending.retain(|invite| invite.is_live(now));
        while pending.iter().filter(|i| i.used_by.is_none()).count() >= MAX_LIVE_INVITES {
            // Oldest first: they are kept in the order they were made.
            if let Some(oldest) = pending.iter().position(|i| i.used_by.is_none()) {
                pending.remove(oldest);
            }
        }
        pending.push(Pending {
            id,
            kind,
            secret,
            deadline: now + INVITE_TTL,
            wrong_attempts: 0,
            used_by: None,
        });
        (id, secret)
    }

    fn cancel(&self, id: Uuid) -> bool {
        let mut pending = self.pending();
        let before = pending.len();
        pending.retain(|invite| invite.id != id);
        pending.len() != before
    }

    /// Check a secret presented by `node` for invite `id`, to be paired as `kind`.
    fn redeem(&self, id: Uuid, secret: &str, kind: PairKind, node: &str, now: Instant) -> Redeemed {
        let presented: Option<[u8; SECRET_BYTES]> = hex::decode(secret.trim())
            .ok()
            .and_then(|bytes| bytes.try_into().ok());
        let mut pending = self.pending();
        pending.retain(|invite| invite.is_live(now));
        let Some(index) = pending.iter().position(|invite| invite.id == id) else {
            return Redeemed::Refused;
        };
        let invite = &mut pending[index];
        // Constant time, so the time taken does not say how close a guess came.
        let matches =
            presented.is_some_and(|presented| bool::from(invite.secret.ct_eq(&presented)));
        if !matches {
            invite.wrong_attempts += 1;
            if !invite.is_live(now) {
                pending.remove(index);
            }
            return Redeemed::Refused;
        }
        if invite.kind != kind {
            // Someone who has the code asks for more (or less) than it offers: the code was
            // tampered with. It is not used for anything any more.
            pending.remove(index);
            return Redeemed::Refused;
        }
        match &invite.used_by {
            None => {
                invite.used_by = Some(node.to_owned());
                Redeemed::New(invite.id)
            }
            Some(user) if user == node => Redeemed::Again(invite.id),
            Some(_) => Redeemed::Refused,
        }
    }

    /// The pairing an invite was used for could not be stored: let it be used again.
    fn release(&self, id: Uuid) {
        if let Some(invite) = self.pending().iter_mut().find(|i| i.id == id) {
            invite.used_by = None;
        }
    }
}

fn invalid_invite() -> AppError {
    AppError::new(ErrorCode::InvalidInvite, "not an invite")
}

impl LightningService {
    /// Make an invite for another device of the user's ("Add Device") or for another person
    /// ("Add Person"). It works once, for ten minutes, and only while this app runs. At most
    /// five wait at once: a sixth replaces the oldest.
    pub fn create_invite(&self, kind: PairKind) -> anyhow::Result<Invite> {
        let (id, secret) = self.state.people.invites.issue(kind, Instant::now());
        let expires_at = Utc::now() + TimeDelta::from_std(INVITE_TTL)?;
        let me = self.state.own_peer_info();
        let code = InviteCode {
            node_id: self.node_id(),
            invite_id: id,
            name: me.as_ref().map(|p| p.name.clone()),
            platform: me.map(|p| p.platform).unwrap_or_default(),
            kind,
            secret: hex::encode(secret),
            expires_at,
        };
        let uri = code.encode_uri()?;
        let qr_svg = qr_svg(&uri)?;
        Ok(Invite {
            id,
            kind,
            uri,
            qr_svg,
            expires_at,
        })
    }

    /// Withdraw an invite before it is used (the user closed the sheet showing it).
    pub fn cancel_invite(&self, id: Uuid) -> bool {
        self.state.people.invites.cancel(id)
    }

    /// Read a pasted invite without acting on it, for the confirmation dialog.
    pub fn inspect_invite(&self, uri: &str) -> anyhow::Result<InviteDetails> {
        let code = self.read_invite(uri)?;
        let known_as = match self.state.db.find_device_by_node_id(&code.node_id)? {
            Some(device) => Some(PairedPeer::Device(device)),
            None => self
                .state
                .db
                .find_contact_by_node_id(&code.node_id)?
                .map(PairedPeer::Person),
        };
        Ok(InviteDetails {
            kind: code.kind,
            expired: code.expires_at + CLOCK_SKEW < Utc::now(),
            name: code
                .name
                .as_deref()
                .and_then(lightning_proto::sanitize_peer_name),
            platform: code.platform,
            expires_at: code.expires_at,
            node_id: code.node_id,
            known_as,
        })
    }

    /// Use a pasted invite, once the user has confirmed it: ask the inviter to pair, and on
    /// its yes store it here the same way. Needs the inviter's app to be running.
    pub async fn accept_invite(&self, uri: &str) -> anyhow::Result<PairedPeer> {
        let code = self.read_invite(uri)?;
        if code.expires_at + CLOCK_SKEW < Utc::now() {
            anyhow::bail!(AppError::new(
                ErrorCode::InviteExpired,
                "this invite has expired; ask for a new one"
            ));
        }
        let request = ControlMessage::PairRequest {
            invite_id: code.invite_id,
            secret: code.secret.clone(),
            kind: code.kind,
            peer: self.state.own_peer_info(),
        };
        let reply = self
            .p2p
            .send_control_to_node(&code.node_id, &request)
            .await
            .map_err(|err| {
                let unreachable = matches!(err, NetError::Iroh(_) | NetError::Other(_));
                AppError::new(
                    if unreachable {
                        ErrorCode::PeerUnreachable
                    } else {
                        ErrorCode::of(&err.into())
                    },
                    "could not reach the device that made this invite: open Lightning on it \
                     and try again",
                )
            })?;
        let inviter = match reply {
            ControlMessage::PairResponse { ok: true, peer, .. } => peer,
            ControlMessage::PairResponse { code, reason, .. } => {
                let reason = reason.unwrap_or_else(|| "refused".into());
                anyhow::bail!(AppError::new(
                    ErrorCode::from_peer(code.as_deref(), &reason),
                    reason
                ));
            }
            ControlMessage::AuthorizeResponse {
                allowed: false,
                code: Some(code),
                ..
            } if code == refusal::UNSUPPORTED => anyhow::bail!(AppError::new(
                ErrorCode::Unsupported,
                "the other device runs an older version of Lightning; update it and make a \
                 new invite"
            )),
            _ => anyhow::bail!(AppError::new(
                ErrorCode::PeerRefused,
                "the invite was refused"
            )),
        };
        // Its own word for its name, else what the code says.
        let inviter = inviter.or_else(|| {
            Some(PeerInfo {
                name: code.name.clone()?,
                platform: code.platform,
            })
        });
        let paired = self.state.store_paired(code.kind, &code.node_id, inviter)?;
        info!(kind = ?code.kind, "paired through an invite");
        Ok(paired)
    }

    /// Decode a pasted invite and refuse what cannot be one. The invite may come with the
    /// text it was sent in (`InviteCode::find_in_text`).
    fn read_invite(&self, text: &str) -> anyhow::Result<InviteCode> {
        let found = InviteCode::find_in_text(text);
        if found.is_err() {
            let trimmed = text.trim();
            if trimmed.starts_with(DEVICE_CODE_PREFIX) || DeviceCode::find_in_text(text).is_ok() {
                anyhow::bail!(AppError::new(
                    ErrorCode::OldDeviceCode,
                    "this is a device code from an older version of Lightning; on the other \
                     device, choose Add Device to make an invite and paste that instead"
                ));
            }
            if LightningTicket::find_in_text(text).is_ok() {
                // A share link pasted where an invite goes: not "damaged".
                anyhow::bail!(AppError::new(
                    ErrorCode::InvalidInvite,
                    "this is a share link, not an invite"
                ));
            }
        }
        let mut code = found.map_err(|_| invalid_invite())?;
        // The form iroh prints, which is what every lookup compares with.
        code.node_id = code
            .node_id
            .parse::<PublicKey>()
            .map_err(|_| invalid_invite())?
            .to_string();
        if code.node_id == self.node_id() {
            anyhow::bail!(AppError::new(
                ErrorCode::OwnDeviceCode,
                "this invite was made on this device"
            ));
        }
        Ok(code)
    }
}

impl CoreState {
    /// A peer presents the secret of one of this device's invites.
    pub(crate) fn answer_pair_request(
        &self,
        remote_node_id: &str,
        invite_id: Uuid,
        secret: &str,
        kind: PairKind,
        peer: Option<PeerInfo>,
    ) -> ControlMessage {
        let refused =
            || ControlMessage::pair_refused(refusal::INVITE_EXPIRED, "this invite is not valid");
        let first_use = match self.people.invites.redeem(
            invite_id,
            secret,
            kind,
            remote_node_id,
            Instant::now(),
        ) {
            Redeemed::New(_) => true,
            Redeemed::Again(_) => false,
            Redeemed::Refused => return refused(),
        };
        match self.store_paired(kind, remote_node_id, peer) {
            Ok(paired) => {
                info!(?kind, "an invite was used");
                let _ = self.events.send(AppEvent::InviteAccepted {
                    invite_id,
                    peer: paired,
                });
                ControlMessage::pair_accepted(self.own_peer_info())
            }
            Err(err) => {
                // Only the request that claimed the invite gives it back: a repeat whose store
                // failed (say, racing the first) would otherwise free an invite already used.
                if first_use {
                    warn!(%err, "could not store a pairing; the invite stays usable");
                    self.people.invites.release(invite_id);
                } else {
                    warn!(%err, "could not store a repeated pairing");
                }
                ControlMessage::pair_refused(
                    refusal::PEER_REFUSED,
                    "the other device could not save the pairing",
                )
            }
        }
    }

    /// Store the other side of a pairing as `kind` says.
    pub(crate) fn store_paired(
        &self,
        kind: PairKind,
        node_id: &str,
        peer: Option<PeerInfo>,
    ) -> Result<PairedPeer, StorageError> {
        match kind {
            PairKind::Device => Ok(PairedPeer::Device(self.pair_device(node_id, peer)?)),
            PairKind::Person => self.pair_contact(node_id, peer),
        }
    }
}

/// The name a paired peer is stored under.
pub(crate) fn paired_name(node_id: &str, peer: Option<&PeerInfo>) -> String {
    peer.map_or_else(|| unnamed(node_id), |p| p.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn encoded(secret: &[u8; SECRET_BYTES]) -> String {
        hex::encode(secret)
    }

    #[test]
    fn an_invite_is_used_once_by_one_node_of_its_kind() {
        let invites = InvitesState::default();
        let now = Instant::now();
        let (id, secret) = invites.issue(PairKind::Device, now);
        let secret = encoded(&secret);

        assert_eq!(
            invites.redeem(id, &secret, PairKind::Device, "joiner", now),
            Redeemed::New(id)
        );
        // The same joiner again (its answer got lost): yes again, nothing new.
        assert_eq!(
            invites.redeem(id, &secret, PairKind::Device, "joiner", now),
            Redeemed::Again(id)
        );
        // Anyone else who saw the code is too late.
        assert_eq!(
            invites.redeem(id, &secret, PairKind::Device, "other", now),
            Redeemed::Refused
        );
        // The right secret under another invite's id is no use either.
        let (other, _) = invites.issue(PairKind::Device, now);
        assert_eq!(
            invites.redeem(other, &secret, PairKind::Device, "other", now),
            Redeemed::Refused
        );
    }

    #[test]
    fn an_invite_ends_at_its_deadline_or_when_withdrawn() {
        let invites = InvitesState::default();
        let now = Instant::now();
        let (id, secret) = invites.issue(PairKind::Person, now);
        assert_eq!(
            invites.redeem(
                id,
                &encoded(&secret),
                PairKind::Person,
                "joiner",
                now + INVITE_TTL
            ),
            Redeemed::Refused
        );

        let (id, secret) = invites.issue(PairKind::Person, now);
        assert!(invites.cancel(id));
        assert!(!invites.cancel(id));
        assert_eq!(
            invites.redeem(id, &encoded(&secret), PairKind::Person, "joiner", now),
            Redeemed::Refused
        );
    }

    #[test]
    fn five_wrong_secrets_kill_the_invite_they_were_aimed_at() {
        let invites = InvitesState::default();
        let now = Instant::now();
        let (target, secret) = invites.issue(PairKind::Device, now);
        let (bystander, bystander_secret) = invites.issue(PairKind::Person, now);
        let wrong = encoded(&[7u8; SECRET_BYTES]);
        for attempt in 0..MAX_WRONG_ATTEMPTS {
            // Malformed secrets count as wrong ones.
            let guess = if attempt % 2 == 0 {
                wrong.as_str()
            } else {
                "not hex!"
            };
            assert_eq!(
                invites.redeem(target, guess, PairKind::Device, "guesser", now),
                Redeemed::Refused
            );
        }
        assert_eq!(
            invites.redeem(target, &encoded(&secret), PairKind::Device, "joiner", now),
            Redeemed::Refused
        );
        // Guesses at one invite do not wear down another.
        assert_eq!(
            invites.redeem(
                bystander,
                &encoded(&bystander_secret),
                PairKind::Person,
                "joiner",
                now
            ),
            Redeemed::New(bystander)
        );

        // Four wrong ones are survived.
        let (id, secret) = invites.issue(PairKind::Device, now);
        for _ in 1..MAX_WRONG_ATTEMPTS {
            invites.redeem(id, &wrong, PairKind::Device, "guesser", now);
        }
        assert_eq!(
            invites.redeem(id, &encoded(&secret), PairKind::Device, "joiner", now),
            Redeemed::New(id)
        );
    }

    #[test]
    fn guesses_without_an_invite_id_wear_down_nothing() {
        let invites = InvitesState::default();
        let now = Instant::now();
        let (id, secret) = invites.issue(PairKind::Device, now);
        // Someone who knows only the node id (it is in every share link) and not the code.
        for _ in 0..MAX_WRONG_ATTEMPTS * 4 {
            assert_eq!(
                invites.redeem(
                    Uuid::new_v4(),
                    &encoded(&[1u8; SECRET_BYTES]),
                    PairKind::Device,
                    "stranger",
                    now
                ),
                Redeemed::Refused
            );
        }
        assert_eq!(
            invites.redeem(id, &encoded(&secret), PairKind::Device, "joiner", now),
            Redeemed::New(id)
        );
    }

    #[test]
    fn asking_for_another_kind_than_the_invite_offers_kills_it() {
        let invites = InvitesState::default();
        let now = Instant::now();
        let (id, secret) = invites.issue(PairKind::Person, now);
        let secret = encoded(&secret);
        assert_eq!(
            invites.redeem(id, &secret, PairKind::Device, "joiner", now),
            Redeemed::Refused
        );
        assert_eq!(
            invites.redeem(id, &secret, PairKind::Person, "joiner", now),
            Redeemed::Refused
        );
    }

    #[test]
    fn at_most_five_invites_wait_and_a_new_one_replaces_the_oldest() {
        let invites = InvitesState::default();
        let now = Instant::now();
        let issued: Vec<_> = (0..MAX_LIVE_INVITES + 1)
            .map(|_| invites.issue(PairKind::Device, now))
            .collect();
        assert_eq!(invites.pending().len(), MAX_LIVE_INVITES);
        let (first, first_secret) = &issued[0];
        assert_eq!(
            invites.redeem(*first, &encoded(first_secret), PairKind::Device, "a", now),
            Redeemed::Refused
        );
        for (id, secret) in &issued[1..] {
            assert_eq!(
                invites.redeem(*id, &encoded(secret), PairKind::Device, "a", now),
                Redeemed::New(*id)
            );
        }
        // Used ones do not take a place.
        let (id, secret) = invites.issue(PairKind::Device, now);
        assert_eq!(
            invites.redeem(id, &encoded(&secret), PairKind::Device, "b", now),
            Redeemed::New(id)
        );
    }

    #[test]
    fn a_released_invite_can_be_used_again() {
        let invites = InvitesState::default();
        let now = Instant::now();
        let (id, secret) = invites.issue(PairKind::Device, now);
        let secret = encoded(&secret);
        assert_eq!(
            invites.redeem(id, &secret, PairKind::Device, "joiner", now),
            Redeemed::New(id)
        );
        invites.release(id);
        assert_eq!(
            invites.redeem(id, &secret, PairKind::Device, "joiner", now),
            Redeemed::New(id)
        );
    }

    #[test]
    fn of_joiners_racing_for_one_invite_exactly_one_gets_it() {
        let invites = Arc::new(InvitesState::default());
        let now = Instant::now();
        let (id, secret) = invites.issue(PairKind::Device, now);
        let secret = encoded(&secret);
        let start = Arc::new(Barrier::new(8));
        let racers: Vec<_> = (0..8)
            .map(|i| {
                let (invites, start, secret) = (invites.clone(), start.clone(), secret.clone());
                std::thread::spawn(move || {
                    start.wait();
                    invites.redeem(id, &secret, PairKind::Device, &format!("joiner-{i}"), now)
                })
            })
            .collect();
        let won = racers
            .into_iter()
            .map(|racer| racer.join().unwrap())
            .filter(|outcome| *outcome == Redeemed::New(id))
            .count();
        assert_eq!(won, 1);
    }
}
