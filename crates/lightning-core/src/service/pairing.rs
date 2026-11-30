//! Pairing phones over the LAN bridge, and signing them in.
//!
//! A phone is paired by a one-time code. The desktop shows it as a QR (a link to the bridge
//! page, see [`PairLink`]); the page posts it to `POST /api/v1/pair` and receives the phone's
//! long-lived credentials in the answer, once. Until then nothing is stored: a code lives in
//! memory for [`PAIRING_CODE_TTL`], is spent by its first claim, and an unclaimed one leaves
//! nothing behind. A code can also be bound to a phone that is already paired ("show the QR
//! again"): claiming it gives that same device new credentials, so a phone whose page lost
//! the desktop (its address changed) comes back with its queue and settings.
//!
//! iOS Shortcuts cannot claim a code, so [`LightningService::create_shortcut_credentials`]
//! creates a device and shows its credentials at once, as an explicit, separate action.

use super::bridge::{cover_addresses, BridgeStatus};
use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use chrono::{DateTime, Utc};
use lightning_bridge::{ClaimRefused, ClaimedPairing, PairingClaim};
use lightning_proto::{DevicePlatform, TrustedDevice};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tracing::{info, warn};
use uuid::Uuid;

/// How long a pairing code can be claimed.
pub const PAIRING_CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// Codes waiting at once. Each new phone and each re-linked phone holds at most one; past
/// this the oldest goes.
const MAX_PENDING: usize = 8;
/// What a new phone is called when neither the desktop nor the phone named it.
const DEFAULT_PHONE_NAME: &str = "Phone";

/// A pairing code the desktop is showing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhonePairing {
    /// Names this code in [`AppEvent::PhonePairing`] and for
    /// [`LightningService::cancel_phone_pairing`].
    pub pairing_id: Uuid,
    /// The phone this code re-links, or `None` for a new phone.
    pub device_id: Option<Uuid>,
    /// When the code stops working. The UI counts down to it and offers a new code.
    pub expires_at: DateTime<Utc>,
    pub bridge_port: u16,
    pub tls_enabled: bool,
    /// SHA-256 of the bridge's TLS public key, colon hex (desktop Chrome's viewer shows it
    /// as the public key fingerprint). Stays the same when the certificate is re-issued.
    pub tls_fingerprint: Option<String>,
    /// SHA-256 of the certificate the address links (not the `.local` one) lead to, colon
    /// hex: what the certificate viewers of Android and iOS show as its fingerprint, for the
    /// user to compare before trusting it. A later re-issue (the desktop moved again) changes
    /// it.
    #[serde(default)]
    pub tls_certificate_sha256: Option<String>,
    /// The short id of this desktop that the links carry.
    pub desktop_id: String,
    /// `<label>.local`, the name the desktop also answers to over mDNS.
    pub local_host_hint: String,
    /// One link (and QR) per address the phone may reach this desktop at: the `.local` name
    /// first (the origin the iPhone's Home Screen icon opens, and with the root installed no
    /// certificate warning), then the LAN addresses for networks where the phone cannot
    /// resolve `.local` names. Never empty.
    pub pair_links: Vec<PairLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairLink {
    /// What to show next to the QR, with the scheme so that typing it opens the right
    /// thing: `https://192.168.1.23:53318`.
    pub address: String,
    /// The link itself:
    /// `https://192.168.1.23:53318/#pair=<code>&id=<desktop id>&fp=<pin>[&relink=1]`.
    /// Everything after `#` stays in the browser. `fp` (with TLS only) is the base64url
    /// SHA-256 of the certificate's public key, for clients that pin it.
    pub url: String,
    /// QR code of `url`, as an SVG document.
    pub qr_svg: String,
}

/// How a pairing code ended, in [`AppEvent::PhonePairing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PhonePairingOutcome {
    /// A phone claimed the code. `device` is the row as stored now; `from` is the address
    /// the claim came from, worth showing in case it was not the phone in the user's hand.
    Paired {
        device: TrustedDevice,
        relinked: bool,
        from: IpAddr,
    },
    /// Nobody claimed it in time.
    Expired,
    Cancelled,
    /// A newer code for the same phone (or for "a new phone") took its place.
    Replaced,
}

/// Credentials for an iOS Shortcut, which cannot claim a pairing code. Shown once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShortcutCredentials {
    pub device: TrustedDevice,
    /// `Authorization: Bearer <token>`, accepted over HTTPS only.
    pub bearer_token: String,
    /// Hex-encoded 32-byte key for the signed channel.
    pub device_key_hex: String,
    pub bridge_port: u16,
    pub tls_enabled: bool,
    pub tls_fingerprint: Option<String>,
    /// As [`PhonePairing::tls_certificate_sha256`]: for comparing the certificate a Shortcut
    /// user installs on the iPhone.
    #[serde(default)]
    pub tls_certificate_sha256: Option<String>,
    pub desktop_id: String,
    pub local_host_hint: String,
    /// The addresses the Shortcut can use, with scheme and port: the `.local` name first,
    /// then the LAN addresses.
    pub addresses: Vec<String>,
    /// What the pre-made Shortcuts scan on their first run: compact JSON with the `.local`
    /// address, the bearer token and the device id. A secret, like the token.
    #[serde(default)]
    pub setup_code: String,
    /// QR code of `setup_code`, as an SVG document.
    #[serde(default)]
    pub setup_qr_svg: String,
}

/// The hosts a phone is offered, in order: `<label>.local` first, then the LAN addresses.
///
/// The browser keeps the page's pairing per origin, and the iPhone's Home Screen icon (from
/// the setup guide's profile) and the Shortcuts open the `.local` name, which is also the only
/// name the root certificate vouches for (no warning once it is trusted). An address is a
/// different origin, and it is answered with the self-signed certificate (a warning every
/// time): the addresses are only for networks where the phone cannot resolve `.local` names.
fn link_hosts(host_hint: &str, addresses: &[std::net::Ipv4Addr]) -> Vec<String> {
    std::iter::once(host_hint.to_owned())
        .chain(addresses.iter().map(ToString::to_string))
        .collect()
}

/// The codes waiting to be claimed.
#[derive(Default)]
pub(crate) struct PairingState {
    pending: Mutex<Vec<Pending>>,
    /// Set when something may have left the bridge with nothing to serve (a phone was
    /// removed); the expiry round then stops it if so.
    bridge_check: std::sync::atomic::AtomicBool,
}

struct Pending {
    id: Uuid,
    /// The code itself is never kept, only its hash.
    code_hash: String,
    target: Target,
    expires: Instant,
}

#[derive(Clone, PartialEq, Eq)]
enum Target {
    NewPhone {
        name: String,
        platform: DevicePlatform,
    },
    Relink(Uuid),
}

impl Target {
    /// Which code this one replaces: the previous one for the same phone, or the previous
    /// one for "a new phone".
    fn slot(&self) -> Option<Uuid> {
        match self {
            Target::NewPhone { .. } => None,
            Target::Relink(id) => Some(*id),
        }
    }
}

impl PairingState {
    fn lock(&self) -> MutexGuard<'_, Vec<Pending>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a code can be claimed right now.
    fn is_open(&self, now: Instant) -> bool {
        self.lock().iter().any(|p| p.expires > now)
    }

    /// Ask the next expiry round to stop the bridge if nothing needs it any more.
    pub(crate) fn request_bridge_check(&self) {
        self.bridge_check
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn take_bridge_check(&self) -> bool {
        self.bridge_check
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// No code is pending and `also` holds, both under the lock a claim holds while it
    /// stores its device: a claim is never half done when this says yes.
    pub(crate) fn idle_and(&self, also: impl FnOnce() -> bool) -> bool {
        let pending = self.lock();
        pending.is_empty() && also()
    }
}

/// The short id of this desktop that pairing links and the mDNS record carry: derived from
/// the configuration's device id (which it does not reveal), and as stable as it.
pub(crate) fn desktop_id(device_id: Uuid) -> String {
    lightning_crypto::blake3_hex(format!("lightning desktop id v1:{device_id}").as_bytes())[..16]
        .to_owned()
}

impl LightningService {
    /// Show a pairing code for a new phone. The device is created when a phone claims the
    /// code (announced as [`AppEvent::PhonePairing`]), not before; `name` and `platform` are
    /// what it will be stored as (a blank name or an unknown platform is taken from what the
    /// phone says about itself). A code shown earlier for a new phone is replaced.
    ///
    /// Starts the bridge if needed and fails with a `bridge_*` code when it cannot run, or
    /// with `bridge_tls_required` when it runs over plain HTTP without the opt-in, where the
    /// page cannot work.
    pub async fn start_phone_pairing(
        &self,
        name: String,
        platform: DevicePlatform,
    ) -> anyhow::Result<PhonePairing> {
        self.issue_pairing(Target::NewPhone {
            name: name.trim().to_owned(),
            platform,
        })
        .await
    }

    /// Show a pairing code that re-links the paired phone `device_id`: claiming it gives
    /// that same device new credentials and keeps its id, queue and settings. For a phone
    /// whose page no longer reaches this desktop (a new address, another port). The old
    /// credentials keep working until the code is claimed.
    pub async fn relink_phone(&self, device_id: Uuid) -> anyhow::Result<PhonePairing> {
        let device = self.state.db.find_device_by_id(device_id)?.ok_or_else(|| {
            AppError::new(ErrorCode::DeviceNotFound, "this phone is no longer paired")
        })?;
        if device.bridge_token_hash.is_none() {
            return Err(AppError::new(
                ErrorCode::DeviceKindMismatch,
                "only phones paired over the LAN service can be re-linked",
            )
            .into());
        }
        self.issue_pairing(Target::Relink(device_id)).await
    }

    /// Withdraw a code that is still being shown (the user closed the dialog). Returns
    /// whether there was one. If nothing else needs the bridge, it stops listening.
    pub async fn cancel_phone_pairing(&self, pairing_id: Uuid) -> bool {
        let removed = {
            let mut pending = self.state.pairing.lock();
            let before = pending.len();
            pending.retain(|p| p.id != pairing_id);
            pending.len() != before
        };
        if removed {
            self.state
                .emit_pairing(pairing_id, PhonePairingOutcome::Cancelled);
            self.stop_bridge_if_unused().await;
        }
        removed
    }

    /// Create a phone for an iOS Shortcut and return its credentials, once. Shortcuts cannot
    /// claim a pairing code, so this is a separate, explicit action: the device exists from
    /// now on whether or not the credentials are ever used.
    pub async fn create_shortcut_credentials(
        &self,
        name: String,
    ) -> anyhow::Result<ShortcutCredentials> {
        // Held until the device is stored, so an unused bridge is not stopped in between.
        let mut slot = self.bridge.lock().await;
        let bridge = self.ensure_bridge_running_in(&mut slot).await?;
        let addresses = crate::lan::lan_ipv4_addresses();
        cover_addresses(&self.state, slot.as_ref(), &addresses).await;
        let certificate_sha256 = slot.as_ref().and_then(|h| h.certificate_fingerprint());
        let credentials = NewCredentials::generate();
        let name = name.trim();
        let device = TrustedDevice {
            id: Uuid::new_v4(),
            name: if name.is_empty() {
                "iPhone".to_owned()
            } else {
                name.to_owned()
            },
            platform: DevicePlatform::Ios,
            iroh_node_id: None,
            bridge_token_hash: Some(credentials.token_hash.clone()),
            bridge_key_hex: Some(credentials.key_hex.clone()),
            auto_accept_files: true,
            sync_clipboard: true,
            last_seen_at: None,
            created_at: Utc::now(),
        };
        self.state.db.insert_device(&device)?;
        drop(slot);

        let host_hint = self.local_host_hint();
        let setup_code = super::ios_setup::shortcut_setup_code(
            &format!("{}://{host_hint}:{}", bridge.scheme(), bridge.port),
            &credentials.token,
            device.id,
            &self.desktop_id(),
        );
        let setup_qr_svg = crate::lan::qr_svg(&setup_code)?;
        let hosts = link_hosts(&host_hint, &addresses);
        Ok(ShortcutCredentials {
            setup_code,
            setup_qr_svg,
            device,
            bearer_token: credentials.token,
            device_key_hex: credentials.key_hex,
            bridge_port: bridge.port,
            tls_enabled: bridge.tls_enabled,
            desktop_id: self.desktop_id(),
            local_host_hint: host_hint,
            addresses: hosts
                .into_iter()
                .map(|host| format!("{}://{host}:{}", bridge.scheme(), bridge.port))
                .collect(),
            tls_fingerprint: bridge.tls_fingerprint,
            tls_certificate_sha256: certificate_sha256,
        })
    }

    /// Links to the bridge page with no secret in them ("open on phone"): for a paired phone
    /// whose page is closed or lost from its bookmarks, the `.local` name first. A phone that
    /// opens the same origin (name or address, and port) as it paired on still holds its
    /// token there; one that does not needs [`relink_phone`](Self::relink_phone). Empty while the bridge is not listening
    /// because no phone is paired; a `bridge_*` error when it is off or failed.
    pub async fn phone_page_links(&self) -> anyhow::Result<Vec<PairLink>> {
        let slot = self.bridge.lock().await;
        let (port, tls_enabled) = match (slot.as_ref(), self.bridge_status()) {
            (
                Some(_),
                BridgeStatus::Running {
                    port, tls_enabled, ..
                },
            ) => (port, tls_enabled),
            (_, BridgeStatus::Failed { code, message }) => {
                return Err(AppError::new(code, message).into())
            }
            (_, BridgeStatus::Disabled) => {
                return Err(AppError::new(
                    ErrorCode::BridgeDisabled,
                    "the LAN service is switched off in the settings",
                )
                .into())
            }
            _ => return Ok(Vec::new()),
        };
        let addresses = crate::lan::lan_ipv4_addresses();
        cover_addresses(&self.state, slot.as_ref(), &addresses).await;
        drop(slot);
        let scheme = if tls_enabled { "https" } else { "http" };
        link_hosts(&self.local_host_hint(), &addresses)
            .into_iter()
            .map(|host| {
                let address = format!("{scheme}://{host}:{port}");
                let url = format!("{address}/");
                Ok(PairLink {
                    qr_svg: crate::lan::qr_svg(&url)?,
                    address,
                    url,
                })
            })
            .collect()
    }

    pub(super) fn desktop_id(&self) -> String {
        desktop_id(self.config().device_id)
    }

    pub(super) fn local_host_hint(&self) -> String {
        format!(
            "{}.local",
            lightning_bridge::host_label(&self.config().device_name, &self.desktop_id())
        )
    }

    async fn issue_pairing(&self, target: Target) -> anyhow::Result<PhonePairing> {
        // Held until the code is in place: stopping an unused bridge takes the same lock, so
        // it cannot stop the bridge between its start here and the code that needs it.
        let mut slot = self.bridge.lock().await;
        let bridge = self.ensure_bridge_running_in(&mut slot).await?;
        if !bridge.web_page_enabled {
            self.stop_if_unused_in(&mut slot).await;
            return Err(AppError::new(
                ErrorCode::BridgeTlsRequired,
                "pairing by QR needs HTTPS for the LAN service, or plain HTTP explicitly allowed",
            )
            .into());
        }
        let addresses = crate::lan::lan_ipv4_addresses();
        // The certificate a phone is about to see names the address in its link.
        cover_addresses(&self.state, slot.as_ref(), &addresses).await;
        let certificate_sha256 = slot.as_ref().and_then(|h| h.certificate_fingerprint());

        let code = lightning_crypto::generate_pairing_token();
        let id = Uuid::new_v4();
        let relink = matches!(target, Target::Relink(_));
        let desktop_id = self.desktop_id();
        let host_hint = self.local_host_hint();
        let links = link_hosts(&host_hint, &addresses)
            .into_iter()
            .map(|host| {
                let address = format!("{}://{host}:{}", bridge.scheme(), bridge.port);
                let mut url = format!("{address}/#pair={code}&id={desktop_id}");
                if let Some(pin) = &bridge.tls_pin {
                    url.push_str(&format!("&fp={pin}"));
                }
                if relink {
                    url.push_str("&relink=1");
                }
                let qr_svg = crate::lan::qr_svg(&url)?;
                Ok(PairLink {
                    address,
                    url,
                    qr_svg,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>();
        let pair_links = match links {
            Ok(links) => links,
            Err(err) => {
                self.stop_if_unused_in(&mut slot).await;
                return Err(err);
            }
        };

        let device_id = target.slot();
        self.state.hold_pairing_code(id, &code, target);
        drop(slot);

        Ok(PhonePairing {
            pairing_id: id,
            device_id,
            expires_at: Utc::now() + PAIRING_CODE_TTL,
            bridge_port: bridge.port,
            tls_enabled: bridge.tls_enabled,
            tls_fingerprint: bridge.tls_fingerprint,
            tls_certificate_sha256: certificate_sha256,
            desktop_id,
            local_host_hint: host_hint,
            pair_links,
        })
    }

    /// Forget codes (and a setup guide) that ran out, and stop the bridge if it was only
    /// listening for them.
    pub(super) async fn expire_phone_pairings(&self) {
        let now = Instant::now();
        let expired = self.state.expire_pairings(now) > 0;
        let expired = self.expire_ios_setup(now) || expired;
        if self.state.pairing.take_bridge_check() || expired {
            self.stop_bridge_if_unused().await;
        }
    }
}

/// A fresh bearer token and the device key derived from it.
struct NewCredentials {
    token: String,
    token_hash: String,
    key_hex: String,
}

impl NewCredentials {
    fn generate() -> Self {
        let token = lightning_crypto::generate_pairing_token();
        Self {
            token_hash: lightning_crypto::hash_token(&token),
            key_hex: hex::encode(lightning_crypto::derive_device_key(&token)),
            token,
        }
    }
}

impl CoreState {
    /// The bridge-paired phone a bearer token belongs to, if any.
    pub(crate) fn authenticate_bridge_token(&self, token: &str) -> Option<TrustedDevice> {
        let device = self.db.find_device_by_token(token).ok().flatten()?;
        // Any authenticated bridge call is a sign of life from the phone. `None` here means it
        // was unpaired between the lookup and now, and then the token is no longer valid.
        let seen = self.mark_device_seen(device.id, Utc::now())?;
        if device.last_seen_at.is_none() {
            // Credentials made for a Shortcut, used for the first time: the setup guide says
            // the iPhone is connected. A bearer token only works over TLS (unless plain HTTP
            // was explicitly allowed), so the phone trusted the bridge's certificate.
            let _ = self.events.send(AppEvent::PhoneFirstSeen {
                device_id: device.id,
            });
        }
        Some(seen)
    }

    pub(crate) fn pairing_open(&self) -> bool {
        self.pairing.is_open(Instant::now())
    }

    /// A phone presents a pairing code.
    pub(crate) fn claim_phone_pairing(
        &self,
        claim: PairingClaim,
    ) -> Result<ClaimedPairing, ClaimRefused> {
        self.claim_phone_pairing_at(claim, Instant::now())
    }

    pub(crate) fn claim_phone_pairing_at(
        &self,
        claim: PairingClaim,
        now: Instant,
    ) -> Result<ClaimedPairing, ClaimRefused> {
        let code_hash = lightning_crypto::hash_token(&claim.code);
        // Held until the device is stored: an unused bridge is stopped only when no code is
        // pending and no phone is paired, and this claim sits in between the two.
        let mut pending = self.pairing.lock();
        let index = pending
            .iter()
            .position(|p| p.expires > now && p.code_hash == code_hash)
            .ok_or(ClaimRefused::Invalid)?;
        // Spent from here on, whatever happens next: a code works once.
        let Pending { id, target, .. } = pending.remove(index);

        let credentials = NewCredentials::generate();
        let seen = Utc::now();
        let (device, relinked) = match target {
            Target::NewPhone { name, platform } => {
                let name = if name.is_empty() {
                    claim
                        .device_name
                        .clone()
                        .unwrap_or_else(|| DEFAULT_PHONE_NAME.to_owned())
                } else {
                    name
                };
                let platform = match platform {
                    DevicePlatform::Unknown => claim.platform.unwrap_or_default(),
                    chosen => chosen,
                };
                let device = TrustedDevice {
                    id: Uuid::new_v4(),
                    name,
                    platform,
                    iroh_node_id: None,
                    bridge_token_hash: Some(credentials.token_hash.clone()),
                    bridge_key_hex: Some(credentials.key_hex.clone()),
                    auto_accept_files: true,
                    sync_clipboard: true,
                    last_seen_at: Some(seen),
                    created_at: seen,
                };
                self.db.insert_device(&device).map_err(|err| {
                    warn!(%err, "could not store a newly paired phone");
                    ClaimRefused::Failed
                })?;
                (device, false)
            }
            Target::Relink(device_id) => {
                // One write: the old token and key stop working in the moment the new ones
                // start. `None`: the phone was removed after the code was shown.
                let device = self
                    .db
                    .update_device(device_id, |device| {
                        device.bridge_token_hash = Some(credentials.token_hash.clone());
                        device.bridge_key_hex = Some(credentials.key_hex.clone());
                        device.last_seen_at = Some(seen);
                    })
                    .map_err(|err| {
                        warn!(%err, "could not store a re-linked phone's credentials");
                        ClaimRefused::Failed
                    })?
                    .ok_or(ClaimRefused::Invalid)?;
                (device, true)
            }
        };
        drop(pending);

        info!(relinked, "a phone claimed a pairing code");
        self.emit_pairing(
            id,
            PhonePairingOutcome::Paired {
                device: device.clone(),
                relinked,
                from: claim.remote,
            },
        );
        Ok(ClaimedPairing {
            device,
            token: credentials.token,
            device_key_hex: credentials.key_hex,
            relinked,
        })
    }

    /// Drop the codes that ran out by `now`, telling the UI. Returns how many there were.
    pub(crate) fn expire_pairings(&self, now: Instant) -> usize {
        let expired: Vec<Uuid> = {
            let mut pending = self.pairing.lock();
            let mut expired = Vec::new();
            pending.retain(|p| {
                let live = p.expires > now;
                if !live {
                    expired.push(p.id);
                }
                live
            });
            expired
        };
        for id in &expired {
            self.emit_pairing(*id, PhonePairingOutcome::Expired);
        }
        expired.len()
    }

    /// A phone was removed: a code that would re-link it can claim nothing any more, so it
    /// goes (the UI is told it was cancelled), and the bridge is looked at by the next expiry
    /// round, which stops it if that was the last phone. Returns how many codes went.
    pub(crate) fn forget_phone(&self, device_id: Uuid) -> usize {
        let dropped: Vec<Uuid> = {
            let mut pending = self.pairing.lock();
            let mut dropped = Vec::new();
            pending.retain(|p| {
                let for_it = p.target == Target::Relink(device_id);
                if for_it {
                    dropped.push(p.id);
                }
                !for_it
            });
            dropped
        };
        for id in &dropped {
            self.emit_pairing(*id, PhonePairingOutcome::Cancelled);
        }
        self.pairing.request_bridge_check();
        dropped.len()
    }

    /// Keep the hash of `code` for [`PAIRING_CODE_TTL`] as pairing `id`, in place of the
    /// previous code for the same phone (or for "a new phone"), and of the oldest when too
    /// many are waiting. Those it replaces are announced as such.
    fn hold_pairing_code(&self, id: Uuid, code: &str, target: Target) {
        let device_id = target.slot();
        let replaced = {
            let mut pending = self.pairing.lock();
            let mut replaced = Vec::new();
            pending.retain(|p| {
                let same = p.target.slot() == device_id;
                if same {
                    replaced.push(p.id);
                }
                !same
            });
            while pending.len() >= MAX_PENDING {
                replaced.push(pending.remove(0).id);
            }
            pending.push(Pending {
                id,
                code_hash: lightning_crypto::hash_token(code),
                target,
                expires: Instant::now() + PAIRING_CODE_TTL,
            });
            replaced
        };
        for old in replaced {
            self.emit_pairing(old, PhonePairingOutcome::Replaced);
        }
    }

    /// The phone page of `device` asks, signed in, for a code that re-links that same
    /// device, to move to another origin (from an address to the `.local` name). The same
    /// one-time code as [`LightningService::relink_phone`] (hash only, ten minutes, it
    /// replaces the previous code for this phone); claiming it swaps the token and key in one
    /// write and keeps the id, queue and settings. `None` when `device` is not (or no longer)
    /// a phone paired over the bridge. Only ever for the device that asks: the bridge passes
    /// the authenticated device, there is no way to name another one.
    pub(crate) fn relink_code_for(&self, device: &TrustedDevice) -> Option<String> {
        let stored = self.db.find_device_by_id(device.id).ok().flatten()?;
        stored.bridge_token_hash.as_ref()?;
        let code = lightning_crypto::generate_pairing_token();
        self.hold_pairing_code(Uuid::new_v4(), &code, Target::Relink(stored.id));
        info!("a paired phone asked for a code to move to the desktop's local name");
        Some(code)
    }

    fn emit_pairing(&self, pairing_id: Uuid, outcome: PhonePairingOutcome) {
        let _ = self.events.send(AppEvent::PhonePairing {
            pairing_id,
            outcome,
        });
    }
}
