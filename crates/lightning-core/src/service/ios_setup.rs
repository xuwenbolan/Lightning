//! Setting up an iPhone for Shortcuts from a desktop guide, without moving files by hand.
//!
//! The guide ([`LightningService::start_ios_setup`]) walks the user through four things:
//!
//! 1. A QR to a one-time download of the configuration profile: the bridge's root CA (see
//!    `lightning_bridge::tls`, constrained to local names) and a Home Screen icon to the phone
//!    page on `https://<label>.local:<port>/`. Once the user enables full trust for the root,
//!    the iPhone trusts the bridge's certificate, re-issued or not, without warnings, which
//!    Shortcuts needs (it cannot click through a certificate warning). The web page keeps its
//!    pairing per origin, so the icon's page on the `.local` name is paired there once: the
//!    guide shows an ordinary new-phone code ([`LightningService::start_phone_pairing`],
//!    whose first link is the `.local` one), and the page becomes a phone device of its own.
//!    Not the Shortcuts' device re-linked: claiming a re-link swaps the token, which would
//!    cut off the Shortcuts.
//! 2. The pre-made Shortcuts: QR codes of the owner's iCloud links ([`shortcut_links`]), or
//!    one-time downloads of the signed files built into this app when there is no link.
//! 3. The Shortcuts' credentials, as a QR the Shortcuts scan on their first run
//!    ([`LightningService::create_shortcut_credentials`], `setup_code`).
//! 4. The first request with those credentials ([`AppEvent::PhoneFirstSeen`]).
//!
//! While the guide is open the bridge listens even when no phone is paired (like a pairing
//! code), for [`SETUP_TTL`] at most; [`LightningService::cancel_ios_setup`] or the end of that
//! time stops it again if nothing else needs it. Each download token is random, works once
//! for [`SETUP_TOKEN_TTL`], and only its hash is kept.

use super::bridge::{cover_addresses, BridgeStatus};
use super::pairing::PairLink;
use super::LightningService;
use crate::error::{AppError, ErrorCode};
use crate::state::CoreState;
use chrono::{DateTime, Utc};
use lightning_bridge::SetupDownload;
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tracing::info;
use uuid::Uuid;

use super::ios_shortcut_links as links;

/// How long the guide keeps the bridge listening without a paired phone.
pub const SETUP_TTL: Duration = Duration::from_secs(30 * 60);
/// How long a download QR works.
pub const SETUP_TOKEN_TTL: Duration = Duration::from_secs(10 * 60);
const PROFILE_FILE_NAME: &str = "Lightning.mobileconfig";
const PROFILE_CONTENT_TYPE: &str = "application/x-apple-aspen-config";
const SHORTCUT_CONTENT_TYPE: &str = "application/octet-stream";

/// The pre-made Shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IosShortcutKind {
    /// 发送剪贴板: the phone's clipboard to the desktop.
    SendClipboard,
    /// 拉取剪贴板: the desktop's clipboard to the phone.
    PullClipboard,
    /// 发送文件: files from the share sheet to the desktop.
    SendFiles,
}

impl IosShortcutKind {
    pub const ALL: [IosShortcutKind; 3] = [
        IosShortcutKind::SendClipboard,
        IosShortcutKind::PullClipboard,
        IosShortcutKind::SendFiles,
    ];

    /// The name it has in the Shortcuts app, and the file it is served as.
    fn file_name(self) -> &'static str {
        match self {
            IosShortcutKind::SendClipboard => "发送剪贴板.shortcut",
            IosShortcutKind::PullClipboard => "拉取剪贴板.shortcut",
            IosShortcutKind::SendFiles => "发送文件.shortcut",
        }
    }
}

/// Where a Shortcut is added from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IosShortcutSource {
    /// The owner's iCloud link: opens the Shortcuts app's "Add Shortcut" sheet.
    Icloud,
    /// A one-time download of the signed file from this desktop.
    Desktop,
}

/// The iCloud links of the pre-made Shortcuts, where the owner has filled them in
/// (`ios_shortcut_links.rs`). Empty strings are links not published yet.
pub fn shortcut_links() -> [(IosShortcutKind, &'static str); 3] {
    [
        (IosShortcutKind::SendClipboard, links::SEND_CLIPBOARD),
        (IosShortcutKind::PullClipboard, links::PULL_CLIPBOARD),
        (IosShortcutKind::SendFiles, links::SEND_FILES),
    ]
}

/// The signed Shortcut files built into this app (`packaging/ios-shortcuts/signed/`). An
/// empty file is one the owner has not signed yet.
fn bundled_shortcut(kind: IosShortcutKind) -> &'static [u8] {
    match kind {
        IosShortcutKind::SendClipboard => {
            include_bytes!("../../../../packaging/ios-shortcuts/signed/send-clipboard.shortcut")
        }
        IosShortcutKind::PullClipboard => {
            include_bytes!("../../../../packaging/ios-shortcuts/signed/pull-clipboard.shortcut")
        }
        IosShortcutKind::SendFiles => {
            include_bytes!("../../../../packaging/ios-shortcuts/signed/send-files.shortcut")
        }
    }
}

/// One pre-made Shortcut, as the guide shows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IosShortcutOffer {
    pub kind: IosShortcutKind,
    pub source: IosShortcutSource,
    pub url: String,
    /// QR code of `url`, as an SVG document.
    pub qr_svg: String,
}

/// The setup guide on screen.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IosSetup {
    /// For [`LightningService::cancel_ios_setup`].
    pub setup_id: Uuid,
    /// When the download QR codes stop working. A new guide (start it again) makes new ones.
    pub links_expire_at: DateTime<Utc>,
    /// SHA-256 of the root CA the profile installs, colon hex: what iOS shows under the
    /// profile's details. The user compares it before trusting the root.
    pub ca_fingerprint: String,
    /// Its first four bytes, which the profile's name carries.
    pub ca_fingerprint_short: String,
    /// The link (and QR) to the profile, on `https://<label>.local:<port>`: the name the
    /// root vouches for and every later step uses. One element today.
    pub profile_links: Vec<PairLink>,
    /// What the Home Screen icon opens, and the address the Shortcuts use:
    /// `https://<label>.local:<port>/`.
    pub web_clip_url: String,
    pub local_host_hint: String,
    /// The pre-made Shortcuts that can be added. A kind missing here has neither an iCloud
    /// link nor a signed file in this build; the guide says so.
    pub shortcuts: Vec<IosShortcutOffer>,
}

/// The guide that is open, if any.
#[derive(Default)]
pub(crate) struct IosSetupState {
    session: Mutex<Option<Session>>,
}

struct Session {
    id: Uuid,
    expires: Instant,
    downloads: Vec<Offered>,
}

struct Offered {
    /// The token itself is never kept, only its hash.
    token_hash: String,
    expires: Instant,
    file: SetupDownload,
}

impl IosSetupState {
    fn lock(&self) -> MutexGuard<'_, Option<Session>> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a guide is open at `now`: the bridge has to listen for it.
    pub(crate) fn is_open(&self, now: Instant) -> bool {
        self.lock().as_ref().is_some_and(|s| s.expires > now)
    }
}

impl LightningService {
    /// Open the iPhone setup guide: start the bridge if needed and hand out one-time
    /// download links for the profile (and for the Shortcuts built into the app). A guide
    /// that was open before is replaced, and its links stop working.
    ///
    /// Fails with a `bridge_*` code when the bridge cannot run, and with
    /// `bridge_tls_required` when it runs over plain HTTP: the whole point is TLS that the
    /// iPhone trusts.
    pub async fn start_ios_setup(&self) -> anyhow::Result<IosSetup> {
        let mut slot = self.bridge.lock().await;
        let bridge = self.ensure_bridge_running_in(&mut slot).await?;
        let refuse = |code, message: &str| Err(AppError::new(code, message.to_owned()).into());
        if !bridge.tls_enabled {
            self.stop_if_unused_in(&mut slot).await;
            return refuse(
                ErrorCode::BridgeTlsRequired,
                "setting up an iPhone needs HTTPS for the LAN service",
            );
        }
        let addresses = crate::lan::lan_ipv4_addresses();
        cover_addresses(&self.state, slot.as_ref(), &addresses).await;
        let (Some(ca_der), Some(ca_fingerprint)) = (
            slot.as_ref().and_then(|h| h.ca_certificate_der()),
            slot.as_ref().and_then(|h| h.ca_fingerprint()),
        ) else {
            self.stop_if_unused_in(&mut slot).await;
            return refuse(
                ErrorCode::BridgeUnavailable,
                "the LAN service has no certificate",
            );
        };

        let host_hint = self.local_host_hint();
        let origin = |host: &str| format!("https://{host}:{}", bridge.port);
        let web_clip_url = format!("{}/", origin(&host_hint));
        let profile = lightning_bridge::mobileconfig(&lightning_bridge::MobileConfig {
            ca_der: &ca_der,
            ca_fingerprint: &ca_fingerprint,
            desktop_id: &self.desktop_id(),
            web_clip_url: &web_clip_url,
            icon_png: lightning_bridge::APP_ICON_180_PNG,
        });

        let now = Instant::now();
        let mut downloads = Vec::new();
        let mut offer = |file: SetupDownload| {
            let token = lightning_crypto::generate_pairing_token();
            downloads.push(Offered {
                token_hash: lightning_crypto::hash_token(&token),
                expires: now + SETUP_TOKEN_TTL,
                file,
            });
            token
        };
        let profile_token = offer(SetupDownload {
            file_name: PROFILE_FILE_NAME.to_owned(),
            content_type: PROFILE_CONTENT_TYPE.to_owned(),
            body: profile,
            installs_root: Some(ca_fingerprint.clone()),
        });
        // Only the `.local` name: it is the one the root vouches for and the one the Home
        // Screen icon and the Shortcuts use, so a phone that cannot resolve it learns so here.
        let hosts = [host_hint.clone()];
        let profile_links = hosts
            .iter()
            .map(|host| {
                let address = origin(host);
                let url = format!("{address}/api/v1/setup/{profile_token}");
                Ok(PairLink {
                    qr_svg: crate::lan::qr_svg(&url)?,
                    address,
                    url,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>();

        let mut shortcuts = Vec::new();
        for (kind, icloud) in shortcut_links() {
            let (source, url) = if !icloud.is_empty() {
                (IosShortcutSource::Icloud, icloud.to_owned())
            } else if !bundled_shortcut(kind).is_empty() {
                // After the profile: by then the phone trusts the `.local` name's certificate.
                let token = offer(SetupDownload {
                    file_name: kind.file_name().to_owned(),
                    content_type: SHORTCUT_CONTENT_TYPE.to_owned(),
                    body: bundled_shortcut(kind).to_vec(),
                    installs_root: None,
                });
                (
                    IosShortcutSource::Desktop,
                    format!("{}/api/v1/setup/{token}", origin(&host_hint)),
                )
            } else {
                continue;
            };
            match crate::lan::qr_svg(&url) {
                Ok(qr_svg) => shortcuts.push(IosShortcutOffer {
                    kind,
                    source,
                    url,
                    qr_svg,
                }),
                Err(err) => {
                    self.stop_if_unused_in(&mut slot).await;
                    return Err(err);
                }
            }
        }
        let profile_links = match profile_links {
            Ok(links) => links,
            Err(err) => {
                self.stop_if_unused_in(&mut slot).await;
                return Err(err);
            }
        };

        let id = Uuid::new_v4();
        *self.state.ios_setup.lock() = Some(Session {
            id,
            expires: now + SETUP_TTL,
            downloads,
        });
        drop(slot);
        info!("opened the iPhone setup guide");

        Ok(IosSetup {
            setup_id: id,
            links_expire_at: Utc::now() + SETUP_TOKEN_TTL,
            ca_fingerprint_short: lightning_bridge::short_fingerprint(&ca_fingerprint),
            ca_fingerprint,
            profile_links,
            web_clip_url,
            local_host_hint: host_hint,
            shortcuts,
        })
    }

    /// Close the setup guide `setup_id`: its links stop working and, if nothing else needs
    /// the bridge, it stops listening. Returns whether that guide was open.
    pub async fn cancel_ios_setup(&self, setup_id: Uuid) -> bool {
        let removed = {
            let mut session = self.state.ios_setup.lock();
            let open = session.as_ref().is_some_and(|s| s.id == setup_id);
            if open {
                *session = None;
            }
            open
        };
        if removed {
            self.stop_bridge_if_unused().await;
        }
        removed
    }

    /// Close a guide whose time is up. Returns whether one was.
    pub(super) fn expire_ios_setup(&self, now: Instant) -> bool {
        let mut session = self.state.ios_setup.lock();
        if session.as_ref().is_some_and(|s| s.expires <= now) {
            *session = None;
            return true;
        }
        false
    }

    /// Whether the bridge is in a state where the guide can work, for the UI to explain
    /// before it is opened. `None` when it can.
    pub fn ios_setup_blocked(&self) -> Option<ErrorCode> {
        match self.bridge_status() {
            BridgeStatus::Disabled => Some(ErrorCode::BridgeDisabled),
            BridgeStatus::Running {
                tls_enabled: false, ..
            } => Some(ErrorCode::BridgeTlsRequired),
            _ if !self.config().bridge.enable_tls => Some(ErrorCode::BridgeTlsRequired),
            _ => None,
        }
    }
}

impl CoreState {
    pub(crate) fn setup_downloads_open(&self) -> bool {
        self.ios_setup.is_open(Instant::now())
    }

    /// Spend a one-time setup download token.
    pub(crate) fn redeem_setup_download(&self, token: &str) -> Option<SetupDownload> {
        self.redeem_setup_download_at(token, Instant::now())
    }

    pub(crate) fn redeem_setup_download_at(
        &self,
        token: &str,
        now: Instant,
    ) -> Option<SetupDownload> {
        let token_hash = lightning_crypto::hash_token(token);
        let mut session = self.ios_setup.lock();
        let session = session.as_mut().filter(|s| s.expires > now)?;
        let index = session
            .downloads
            .iter()
            .position(|d| d.expires > now && d.token_hash == token_hash)?;
        // Spent from here on: a token works once.
        let offered = session.downloads.remove(index);
        info!("a phone fetched a setup download");
        Some(offered.file)
    }
}

/// What a Shortcut scans on its first run: the address and credentials, as compact JSON.
/// `url` is the `.local` name, which follows the desktop across networks and which the
/// certificate always names.
pub(crate) fn shortcut_setup_code(
    base_url: &str,
    token: &str,
    device_id: Uuid,
    desktop_id: &str,
) -> String {
    serde_json::json!({
        "v": 1,
        "url": base_url,
        "token": token,
        "device": device_id,
        "desktop": desktop_id,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icloud_links_are_shortcut_links_or_empty() {
        for (kind, link) in shortcut_links() {
            assert!(
                link.is_empty() || link.starts_with("https://www.icloud.com/shortcuts/"),
                "{kind:?}: {link}"
            );
            assert!(!link.contains(char::is_whitespace), "{kind:?}");
        }
    }

    #[test]
    fn bundled_shortcuts_are_signed_files_or_empty() {
        for kind in IosShortcutKind::ALL {
            let bytes = bundled_shortcut(kind);
            // Signed Shortcuts are Apple Encrypted Archives ("AEA1"); an unsigned plist
            // would be refused by the phone.
            assert!(bytes.is_empty() || bytes.starts_with(b"AEA1"), "{kind:?}");
        }
    }

    #[test]
    fn the_setup_code_is_small_json_with_what_the_shortcut_needs() {
        let id = Uuid::nil();
        let code = shortcut_setup_code("https://desk-ab12.local:53318", "tok", id, "0123");
        let value: serde_json::Value = serde_json::from_str(&code).unwrap();
        assert_eq!(value["url"], "https://desk-ab12.local:53318");
        assert_eq!(value["token"], "tok");
        assert_eq!(value["device"], id.to_string());
        assert_eq!(value["v"], 1);
        assert!(code.len() < 200);
    }
}
