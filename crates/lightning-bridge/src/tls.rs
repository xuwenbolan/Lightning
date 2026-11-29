//! The bridge's TLS identity.
//!
//! The identity is the private key, not the certificate. The key is generated once and kept;
//! certificates are re-issued over the same key whenever the names a phone reaches this
//! desktop by change (a new LAN address, a renamed desktop) or they are about to expire. A
//! client that pins the SHA-256 of the key's SubjectPublicKeyInfo (a native app, from the
//! pairing QR) keeps working across every re-issue, and a client that checks names finds the
//! name it used in the certificate.
//!
//! Two certificates over that one key, picked per handshake by whether the client sent a
//! server name (SNI):
//!
//! - With SNI (a client that connects by name: `https://<label>.local:53318`, which is what
//!   the iPhone setup guide, its Home Screen icon and the Shortcuts use): a certificate for
//!   `<label>.local` and `localhost` only, signed by this desktop's own root CA
//!   ([`Authority`]). The root is restricted by a critical X.509 Name Constraints extension
//!   to exactly those two DNS names and to no IP address at all ([`permitted_subtrees`]). An
//!   iPhone that installs and fully trusts the root (the setup profile) trusts every
//!   re-issued certificate for this desktop's name without asking again (trust on iOS is per
//!   certificate, so a self-signed one would lose it at every re-issue), and nobody holding
//!   the root's key can make that iPhone trust a certificate for anything else: not a
//!   router, a NAS, another `.local` name or any IP address.
//! - Without SNI (clients that connect to an IP address do not send one: the phone page
//!   opened from a pairing QR, scripts): the self-signed certificate of 0.1.x naming the
//!   LAN addresses, localhost and `<label>.local`. Browsers trust it on first use.
//!
//! Renaming the desktop changes its `.local` name, so the root is issued again for the new
//! one, and an iPhone has to install the new profile ([`BridgeCertificate::ios_profile_outdated`]).
//!
//! A new certificate replaces the old one without restarting the listener: the acceptor asks
//! [`BridgeCertificate`] for the current certificate on every handshake.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Datelike, TimeDelta, Utc};
use rcgen::{
    date_time_ymd, BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    NameConstraints, PublicKeyData, SanType, SerialNumber,
};
use rustls::pki_types::ServerName;
use rustls::server::{ClientHello, ParsedCertificate, ResolvesServerCert};
use rustls::sign::{CertifiedKey, SigningKey};
use rustls::ServerConfig;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, UnixTime};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

const CERT_FILE: &str = "bridge_cert.der";
const KEY_FILE: &str = "bridge_key.der";
/// What the stored certificate was issued for, so a start can tell whether it still fits
/// without parsing X.509.
const NAMES_FILE: &str = "bridge_cert.json";
/// The certificate for clients that send a server name, signed by the root.
const LOCAL_CERT_FILE: &str = "bridge_local_cert.der";
const LOCAL_NAMES_FILE: &str = "bridge_local_cert.json";
const CA_KEY_FILE: &str = "bridge_ca_key.der";
const CA_CERT_FILE: &str = "bridge_ca_cert.der";
/// When the stored root expires, which name it is for, and whether a profile with it was
/// handed out.
const CA_RECORD_FILE: &str = "bridge_ca.json";

/// The longest validity browsers accept for a server certificate (398 days for publicly
/// trusted roots; Apple allows 825 for user-installed ones, so this fits both).
const VALIDITY: TimeDelta = TimeDelta::days(397);
/// Re-issued this long before it expires.
const RENEW_BEFORE: TimeDelta = TimeDelta::days(30);
/// The root's validity. Apple limits server certificates, not roots.
const CA_VALIDITY: TimeDelta = TimeDelta::days(3650);
/// A root this close to its end is issued again (phones then install the new one): far more
/// than any certificate it signs lives.
const CA_RENEW_BEFORE: TimeDelta = TimeDelta::days(730);
/// Bumped whenever [`permitted_subtrees`] changes shape, so a root with the old set is
/// re-issued. 2: only this desktop's own name, no IP addresses.
const CA_CONSTRAINTS_VERSION: u32 = 2;
/// Addresses the certificate names at most: the current ones, then earlier ones, newest
/// first. A laptop that moves between a few networks settles on one certificate that covers
/// all of them, instead of a new one (and a new browser warning) at every move.
const MAX_IP_NAMES: usize = 16;

/// What the root lets a certificate name: this desktop's `<label>.local` and `localhost`
/// (loopback never leaves the phone), and no IP address. The IP subtree is not left out
/// (RFC 5280 would then leave IP addresses unconstrained): it is the single addresses
/// 0.0.0.0/32 and ::/128, which no server has, so every certificate naming an address fails.
pub fn permitted_subtrees(host_label: &str) -> Vec<GeneralSubtree> {
    vec![
        // A DNS constraint also covers the names below it (RFC 5280 4.2.1.10); the bridge
        // never issues any, and they would still be this desktop's own.
        GeneralSubtree::DnsName(format!("{host_label}.local")),
        GeneralSubtree::DnsName("localhost".to_owned()),
        GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([0, 0, 0, 0], 32)),
        GeneralSubtree::IpAddress(CidrSubnet::from_v6_prefix(
            Ipv6Addr::UNSPECIFIED.octets(),
            128,
        )),
    ]
}

/// Load the bridge's key and root (creating them the first time) and the two certificates
/// over the key (see the module documentation), for `host_label.local`, localhost and
/// `addresses`.
///
/// The private keys are the bridge's identity towards every paired phone, so they are kept
/// readable by the owner only: the directory is created private, the key files are written
/// private, and files from versions that did not do so are tightened on load.
pub fn load_or_create(
    cert_dir: Option<&Path>,
    host_label: &str,
    addresses: &[IpAddr],
) -> Result<Arc<BridgeCertificate>, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    if let Some(dir) = cert_dir {
        create_private_dir(dir).map_err(|e| format!("cannot create the TLS directory: {e}"))?;
    }
    let (key_der, replaced_unusable) = load_or_create_key(cert_dir, BRIDGE_FILES)?;
    let key_pair = KeyPair::try_from(key_der.as_slice()).map_err(|e| e.to_string())?;
    let signing_key = signing_key(&key_der)?;
    let spki_sha256 = sha256(&key_pair.subject_public_key_info());
    let now = Utc::now();
    let authority = Authority::load_or_create(cert_dir, host_label, now)?;

    // Without SNI: self-signed, for the addresses.
    let wanted = CertNames::wanted(host_label, addresses);
    let stored = cert_dir.and_then(|dir| load_issued(dir, &signing_key));
    let issued = match stored {
        Some(issued) if !issued.needs_reissue(&wanted, now) => issued,
        stored => {
            let issued = issue_self_signed(&key_pair, wanted.merged_with(stored.map(|i| i.names)))?;
            if let Some(dir) = cert_dir {
                store_issued(dir, CERT_FILE, NAMES_FILE, &issued)?;
            }
            issued
        }
    };
    // With SNI: signed by the root, for the name.
    let wanted_local = CertNames::local(host_label);
    let local = match cert_dir.and_then(|dir| load_local(dir, &signing_key, &authority)) {
        Some(local) if !local.needs_reissue(&wanted_local, now) && local.names == wanted_local => {
            local
        }
        _ => {
            let local = issue_local(&key_pair, &authority, wanted_local)?;
            if let Some(dir) = cert_dir {
                store_issued(dir, LOCAL_CERT_FILE, LOCAL_NAMES_FILE, &local)?;
            }
            local
        }
    };

    let current = certified(&issued, None, &signing_key);
    let current_local = certified(&local, Some(&authority), &signing_key);
    Ok(Arc::new(BridgeCertificate {
        dir: cert_dir.map(Path::to_path_buf),
        key_pair,
        signing_key,
        spki_sha256,
        replaced_unusable,
        state: Mutex::new(Certificates {
            issued,
            local,
            authority,
        }),
        current: RwLock::new(current),
        current_local: RwLock::new(current_local),
    }))
}

pub struct BridgeCertificate {
    dir: Option<PathBuf>,
    key_pair: KeyPair,
    signing_key: Arc<dyn SigningKey>,
    spki_sha256: [u8; 32],
    replaced_unusable: bool,
    /// Held while certificates are issued, so that two connections arriving on a new
    /// address issue one certificate, not two.
    state: Mutex<Certificates>,
    /// What handshakes without a server name are answered with.
    current: RwLock<Arc<CertifiedKey>>,
    /// What handshakes with a server name are answered with.
    current_local: RwLock<Arc<CertifiedKey>>,
}

struct Certificates {
    /// Self-signed, naming the addresses.
    issued: Issued,
    /// Signed by `authority`, naming `<label>.local` and localhost.
    local: Issued,
    authority: Authority,
}

impl std::fmt::Debug for BridgeCertificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgeCertificate")
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

impl BridgeCertificate {
    /// The acceptor for the listener. It picks up re-issued certificates by itself.
    pub fn acceptor(self: &Arc<Self>) -> TlsAcceptor {
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_cert_resolver(self.clone());
        TlsAcceptor::from(Arc::new(config))
    }

    /// SHA-256 of the key's SubjectPublicKeyInfo as colon-separated hex pairs, the way
    /// certificate viewers show it (Chrome: "Public key SHA-256"). The same across re-issues
    /// and for both certificates.
    pub fn fingerprint(&self) -> String {
        colon_hex(&self.spki_sha256)
    }

    /// The same SHA-256 in base64url without padding: the pin a native client compares with
    /// the key the server presents. The pairing QR and the mDNS record carry this.
    pub fn pin(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.spki_sha256)
    }

    /// SHA-256 of the certificate served to clients that connect by address (DER), colon
    /// hex: what phone certificate viewers show after opening a pairing link. Unlike
    /// [`fingerprint`](Self::fingerprint) it changes whenever the certificate is re-issued,
    /// so read it when it is shown.
    pub fn certificate_fingerprint(&self) -> String {
        colon_hex(&sha256(&self.lock().issued.der))
    }

    pub fn spki_sha256(&self) -> [u8; 32] {
        self.spki_sha256
    }

    /// The stored key could not be used (or was lost) and a new one was generated: clients
    /// that pinned or installed the old one have to trust this one.
    pub fn replaced_unusable(&self) -> bool {
        self.replaced_unusable
    }

    /// The certificate handshakes without a server name are answered with right now.
    pub fn certificate_der(&self) -> Vec<u8> {
        self.lock().issued.der.clone()
    }

    /// The certificate handshakes with a server name are answered with right now.
    pub fn local_certificate_der(&self) -> Vec<u8> {
        self.lock().local.der.clone()
    }

    /// The root that signs the `.local` certificate (DER): what an iPhone installs.
    pub fn ca_certificate_der(&self) -> Vec<u8> {
        self.lock().authority.der.clone()
    }

    /// SHA-256 of the root (DER), colon hex: what iOS shows for it under the profile's
    /// details, for the user to compare with the desktop before trusting it.
    pub fn ca_fingerprint(&self) -> String {
        colon_hex(&sha256(&self.lock().authority.der))
    }

    /// A profile with an earlier root was handed out and the root has changed since (the
    /// desktop was renamed, its key was damaged, it neared its end): an iPhone that installed
    /// it needs the new one. Stays so until a profile with the current root is handed out.
    pub fn ios_profile_outdated(&self) -> bool {
        self.lock().authority.record.profile_outdated
    }

    /// A profile with the root whose SHA-256 is `root_fingerprint` (colon hex, as
    /// [`ca_fingerprint`](Self::ca_fingerprint)) was handed out. Recorded only if that is the
    /// current root: a profile built before the root was issued again carries the old one,
    /// and the iPhone that installs it still needs the new profile. Returns whether it was
    /// the current root. Writes a file.
    pub fn mark_profile_handed_out(&self, root_fingerprint: &str) -> bool {
        let mut state = self.lock();
        if colon_hex(&sha256(&state.authority.der)) != root_fingerprint {
            return false;
        }
        let record = &mut state.authority.record;
        if record.profile_handed_out && !record.profile_outdated {
            return true;
        }
        record.profile_handed_out = true;
        record.profile_outdated = false;
        if let Some(dir) = &self.dir {
            if let Err(err) = store_authority_record(dir, record) {
                warn!(%err, "could not record that the setup profile was handed out");
            }
        }
        true
    }

    /// Whether the certificate for clients without a server name names `ip`.
    pub fn covers(&self, ip: IpAddr) -> bool {
        self.lock().issued.names.ips.contains(&ip)
    }

    /// Make sure the certificates name `host_label.local` and `addresses`, re-issuing them
    /// over the same key if they do not (or are about to expire), and the root if the name
    /// changed. Returns whether anything was re-issued. Writes files: call it where blocking
    /// is fine.
    pub fn ensure_covers(&self, host_label: &str, addresses: &[IpAddr]) -> Result<bool, String> {
        let now = Utc::now();
        let wanted = CertNames::wanted(host_label, addresses);
        let wanted_local = CertNames::local(host_label);
        let mut state = self.lock();
        let mut changed = false;
        if state.issued.needs_reissue(&wanted, now) {
            let next = issue_self_signed(
                &self.key_pair,
                wanted.merged_with(Some(state.issued.names.clone())),
            )?;
            if let Some(dir) = &self.dir {
                store_issued(dir, CERT_FILE, NAMES_FILE, &next)?;
            }
            *self.current.write().unwrap_or_else(PoisonError::into_inner) =
                certified(&next, None, &self.signing_key);
            state.issued = next;
            changed = true;
            debug!(
                addresses = state.issued.names.ips.len(),
                "re-issued the bridge certificate"
            );
        }
        let renamed = state.authority.record.label != host_label;
        if renamed || state.authority.needs_reissue(now) {
            let next = state
                .authority
                .reissued(self.dir.as_deref(), host_label, now)?;
            state.authority = next;
        }
        if renamed
            || state.local.names != wanted_local
            || state.local.needs_reissue(&wanted_local, now)
        {
            let next = issue_local(&self.key_pair, &state.authority, wanted_local)?;
            if let Some(dir) = &self.dir {
                store_issued(dir, LOCAL_CERT_FILE, LOCAL_NAMES_FILE, &next)?;
            }
            *self
                .current_local
                .write()
                .unwrap_or_else(PoisonError::into_inner) =
                certified(&next, Some(&state.authority), &self.signing_key);
            state.local = next;
            changed = true;
        }
        Ok(changed)
    }

    /// The certificate for a handshake: by name if the client sent one.
    fn pick(&self, server_name: Option<&str>) -> Arc<CertifiedKey> {
        let current = if server_name.is_some() {
            &self.current_local
        } else {
            &self.current
        };
        current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn lock(&self) -> MutexGuard<'_, Certificates> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ResolvesServerCert for BridgeCertificate {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        // rustls only reports a DNS name here; clients that connect to an IP address send
        // none (RFC 6066 forbids IP literals in SNI).
        Some(self.pick(hello.server_name()))
    }
}

/// The desktop's own root CA: its key, its certificate, and what signing with it needs.
struct Authority {
    key_pair: KeyPair,
    /// What the root's certificate says about its subject and key: all an issuer needs.
    params: CertificateParams,
    der: Vec<u8>,
    record: AuthorityRecord,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AuthorityRecord {
    not_after: DateTime<Utc>,
    constraints_version: u32,
    /// The host label the root is constrained to.
    #[serde(default)]
    label: String,
    /// A setup profile with this root was handed out.
    #[serde(default)]
    profile_handed_out: bool,
    /// A setup profile with an earlier root was handed out, and none with this one yet.
    #[serde(default)]
    profile_outdated: bool,
}

impl Authority {
    /// The stored root, or a new one. Its key is kept as long as it is usable; its
    /// certificate is issued again (over the same key) when it is missing, does not belong
    /// to the key, is for another name, carries other constraints or nears its end.
    fn load_or_create(
        dir: Option<&Path>,
        host_label: &str,
        now: DateTime<Utc>,
    ) -> Result<Self, String> {
        // Read before the key: replacing an unusable key removes the record.
        let previous = dir.and_then(load_authority_record);
        let (key_der, key_replaced) = load_or_create_key(dir, CA_FILES)?;
        let key_pair = KeyPair::try_from(key_der.as_slice()).map_err(|e| e.to_string())?;
        if let (Some(dir), Some(record)) = (dir, previous.as_ref()) {
            if !key_replaced {
                if let Some(der) = load_authority(dir, &key_pair) {
                    let params = authority_params(&key_pair, &record.label);
                    let authority = Self {
                        key_pair,
                        params,
                        der,
                        record: record.clone(),
                    };
                    if authority.record.label == host_label && !authority.needs_reissue(now) {
                        return Ok(authority);
                    }
                    return authority.reissued(Some(dir), host_label, now);
                }
            }
        }
        let outdated = key_replaced
            || previous
                .as_ref()
                .is_some_and(|r| r.profile_handed_out || r.profile_outdated);
        Self::issue(dir, key_pair, host_label, now, outdated)
    }

    fn needs_reissue(&self, now: DateTime<Utc>) -> bool {
        self.record.constraints_version != CA_CONSTRAINTS_VERSION
            || self.record.not_after - now < CA_RENEW_BEFORE
    }

    /// The root issued again over the same key for `host_label`. A profile handed out with
    /// this one is outdated from now on.
    fn reissued(
        &self,
        dir: Option<&Path>,
        host_label: &str,
        now: DateTime<Utc>,
    ) -> Result<Self, String> {
        let key_pair = KeyPair::try_from(self.key_pair.serialize_der().as_slice())
            .map_err(|e| e.to_string())?;
        let outdated = self.record.profile_handed_out || self.record.profile_outdated;
        Self::issue(dir, key_pair, host_label, now, outdated)
    }

    fn issue(
        dir: Option<&Path>,
        key_pair: KeyPair,
        host_label: &str,
        now: DateTime<Utc>,
        profile_outdated: bool,
    ) -> Result<Self, String> {
        let params = authority_params(&key_pair, host_label);
        let (der, not_after) = issue_authority(&key_pair, &params, now)?;
        let record = AuthorityRecord {
            not_after,
            constraints_version: CA_CONSTRAINTS_VERSION,
            label: host_label.to_owned(),
            profile_handed_out: false,
            profile_outdated,
        };
        if let Some(dir) = dir {
            write_private(&dir.join(CA_CERT_FILE), &der)
                .map_err(|e| format!("cannot store the TLS root: {e}"))?;
            store_authority_record(dir, &record)?;
            info!(profile_outdated, "issued the bridge's root certificate");
        }
        Ok(Self {
            key_pair,
            params,
            der,
            record,
        })
    }

    fn issuer(&self) -> Issuer<'_, &KeyPair> {
        Issuer::from_params(&self.params, &self.key_pair)
    }
}

/// The root's subject, key usage and constraints. Derived from its key and the name it is
/// for, so the issuer of a stored root can be rebuilt without parsing it.
fn authority_params(key_pair: &KeyPair, host_label: &str) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    let short = colon_hex(&sha256(&key_pair.subject_public_key_info())[..4]).replace(':', "");
    params
        .distinguished_name
        .push(DnType::CommonName, format!("Lightning Local CA {short}"));
    params
        .distinguished_name
        .push(DnType::OrganizationName, "Lightning");
    // It signs the bridge's certificates and nothing below them.
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    // rcgen marks the extension critical, as RFC 5280 requires.
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: permitted_subtrees(host_label),
        excluded_subtrees: Vec::new(),
    });
    params
}

fn issue_authority(
    key_pair: &KeyPair,
    params: &CertificateParams,
    now: DateTime<Utc>,
) -> Result<(Vec<u8>, DateTime<Utc>), String> {
    let mut params = params.clone();
    let not_after = set_validity(&mut params, now, CA_VALIDITY);
    params.serial_number = Some(random_serial());
    let cert = params.self_signed(key_pair).map_err(|e| e.to_string())?;
    Ok((cert.der().to_vec(), not_after))
}

fn load_authority_record(dir: &Path) -> Option<AuthorityRecord> {
    serde_json::from_slice(&std::fs::read(dir.join(CA_RECORD_FILE)).ok()?).ok()
}

fn store_authority_record(dir: &Path, record: &AuthorityRecord) -> Result<(), String> {
    let bytes = serde_json::to_vec(record).map_err(|e| e.to_string())?;
    write_private(&dir.join(CA_RECORD_FILE), &bytes)
        .map_err(|e| format!("cannot store the TLS root record: {e}"))
}

/// The stored root certificate, if it belongs to `key`.
fn load_authority(dir: &Path, key: &KeyPair) -> Option<Vec<u8>> {
    let der = std::fs::read(dir.join(CA_CERT_FILE)).ok()?;
    let cert = CertificateDer::from(der.as_slice());
    let anchor = webpki::anchor_from_trusted_cert(&cert).ok()?;
    let spki = webpki::spki_for_anchor(&anchor);
    (spki.as_ref() == key.subject_public_key_info().as_slice()).then_some(der)
}

/// The names a certificate is issued for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct CertNames {
    dns: Vec<String>,
    ips: Vec<IpAddr>,
}

impl CertNames {
    fn wanted(host_label: &str, addresses: &[IpAddr]) -> Self {
        let mut ips = Vec::new();
        for ip in addresses
            .iter()
            .chain(&[Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()])
        {
            if !ips.contains(ip) {
                ips.push(*ip);
            }
        }
        Self {
            dns: vec!["localhost".to_owned(), format!("{host_label}.local")],
            ips,
        }
    }

    /// What the certificate signed by the root names: the desktop's name, no addresses.
    fn local(host_label: &str) -> Self {
        Self {
            dns: vec![format!("{host_label}.local"), "localhost".to_owned()],
            ips: Vec::new(),
        }
    }

    /// What to issue for: everything wanted now, then the addresses of the previous
    /// certificate while there is room. Old `.local` names are dropped: a renamed desktop
    /// no longer answers to them.
    fn merged_with(mut self, previous: Option<CertNames>) -> Self {
        for ip in previous.into_iter().flat_map(|p| p.ips) {
            if self.ips.len() >= MAX_IP_NAMES {
                break;
            }
            if !self.ips.contains(&ip) {
                self.ips.push(ip);
            }
        }
        self
    }
}

/// A certificate as stored.
struct Issued {
    names: CertNames,
    not_after: DateTime<Utc>,
    der: Vec<u8>,
}

impl Issued {
    fn needs_reissue(&self, wanted: &CertNames, now: DateTime<Utc>) -> bool {
        let names_differ = self.names.dns != wanted.dns
            || wanted.ips.iter().any(|ip| !self.names.ips.contains(ip));
        names_differ || self.not_after - now < RENEW_BEFORE
    }
}

#[derive(Serialize, Deserialize)]
struct StoredNames {
    #[serde(flatten)]
    names: CertNames,
    not_after: DateTime<Utc>,
}

fn leaf_params(names: &CertNames) -> Result<(CertificateParams, DateTime<Utc>), String> {
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "Lightning LAN Bridge");
    let mut sans = Vec::new();
    for name in &names.dns {
        let name = name
            .clone()
            .try_into()
            .map_err(|e: rcgen::Error| e.to_string())?;
        sans.push(SanType::DnsName(name));
    }
    sans.extend(names.ips.iter().copied().map(SanType::IpAddress));
    params.subject_alt_names = sans;
    let not_after = set_validity(&mut params, Utc::now(), VALIDITY);
    // Random: Firefox refuses a second certificate with an issuer and serial it has seen
    // before, and every certificate here has the same issuer. rcgen's default serial is
    // derived from the key, i.e. the same every time.
    params.serial_number = Some(random_serial());
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    // iOS requires serverAuth in the EKU of every TLS server certificate.
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    Ok((params, not_after))
}

/// The certificate for clients without a server name, as 0.1.x issued it.
fn issue_self_signed(key_pair: &KeyPair, names: CertNames) -> Result<Issued, String> {
    let (params, not_after) = leaf_params(&names)?;
    let cert = params.self_signed(key_pair).map_err(|e| e.to_string())?;
    Ok(Issued {
        names,
        not_after,
        der: cert.der().to_vec(),
    })
}

/// The certificate for clients that connect by name, signed by the root.
fn issue_local(
    key_pair: &KeyPair,
    authority: &Authority,
    names: CertNames,
) -> Result<Issued, String> {
    let (params, not_after) = leaf_params(&names)?;
    let cert = params
        .signed_by(key_pair, &authority.issuer())
        .map_err(|e| e.to_string())?;
    Ok(Issued {
        names,
        not_after,
        der: cert.der().to_vec(),
    })
}

/// Valid from yesterday (for a phone whose clock is a little behind) for `validity`.
/// Returns the end.
fn set_validity(
    params: &mut CertificateParams,
    now: DateTime<Utc>,
    validity: TimeDelta,
) -> DateTime<Utc> {
    let not_before = (now - TimeDelta::days(1)).date_naive();
    let not_after = (now + validity).date_naive();
    // Month and day always fit in a u8.
    params.not_before = date_time_ymd(
        not_before.year(),
        not_before.month() as u8,
        not_before.day() as u8,
    );
    params.not_after = date_time_ymd(
        not_after.year(),
        not_after.month() as u8,
        not_after.day() as u8,
    );
    not_after.and_time(chrono::NaiveTime::MIN).and_utc()
}

fn random_serial() -> SerialNumber {
    let mut serial = uuid::Uuid::new_v4().into_bytes().to_vec();
    serial[0] &= 0x7f;
    SerialNumber::from(serial)
}

/// What a handshake is answered with: the certificate, and the root after it for the one it
/// signed.
fn certified(
    issued: &Issued,
    authority: Option<&Authority>,
    key: &Arc<dyn SigningKey>,
) -> Arc<CertifiedKey> {
    let mut chain = vec![CertificateDer::from(issued.der.clone())];
    chain.extend(authority.map(|a| CertificateDer::from(a.der.clone())));
    Arc::new(CertifiedKey::new(chain, key.clone()))
}

fn signing_key(key_der: &[u8]) -> Result<Arc<dyn SigningKey>, String> {
    let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der.to_vec()));
    rustls::crypto::ring::sign::any_supported_type(&der).map_err(|e| e.to_string())
}

/// The stored key, or a new one. A key that is there but unusable (cut off, damaged) is set
/// aside and replaced, together with its certificate: refusing to start would leave the
/// bridge off for good, since nothing else ever rewrites these files. The second value says
/// whether an identity was replaced.
fn load_or_create_key(dir: Option<&Path>, files: KeyFiles) -> Result<(Vec<u8>, bool), String> {
    let Some(dir) = dir else {
        return Ok((new_key()?, false));
    };
    let key_path = dir.join(files.key);
    let cert_path = dir.join(files.cert);
    let replaced = if key_path.exists() {
        restrict_to_owner(&key_path);
        let usable = std::fs::read(&key_path)
            .map_err(|e| e.to_string())
            .and_then(|der| {
                KeyPair::try_from(der.as_slice()).map_err(|e| e.to_string())?;
                signing_key(&der)?;
                Ok(der)
            });
        match usable {
            Ok(der) => return Ok((der, false)),
            Err(reason) => {
                warn!(%reason, key = files.key, "a stored bridge key cannot be used; generating a new one");
                set_aside(&key_path);
                true
            }
        }
    } else {
        // A certificate whose key was lost: whoever trusted it has to trust the new one.
        cert_path.exists()
    };
    if replaced {
        set_aside(&cert_path);
        for record in files.records {
            let _ = std::fs::remove_file(dir.join(record));
        }
    }
    let der = new_key()?;
    write_private(&key_path, &der).map_err(|e| format!("cannot store the TLS key: {e}"))?;
    Ok((der, replaced))
}

/// A key and what was issued over it.
#[derive(Clone, Copy)]
struct KeyFiles {
    key: &'static str,
    cert: &'static str,
    records: &'static [&'static str],
}

const BRIDGE_FILES: KeyFiles = KeyFiles {
    key: KEY_FILE,
    cert: CERT_FILE,
    records: &[NAMES_FILE, LOCAL_NAMES_FILE],
};
const CA_FILES: KeyFiles = KeyFiles {
    key: CA_KEY_FILE,
    cert: CA_CERT_FILE,
    records: &[CA_RECORD_FILE],
};

fn new_key() -> Result<Vec<u8>, String> {
    Ok(KeyPair::generate()
        .map_err(|e| e.to_string())?
        .serialize_der())
}

fn read_issued(dir: &Path, cert_file: &str, names_file: &str) -> Option<Issued> {
    let der = std::fs::read(dir.join(cert_file)).ok()?;
    let stored: StoredNames =
        serde_json::from_slice(&std::fs::read(dir.join(names_file)).ok()?).ok()?;
    Some(Issued {
        names: stored.names,
        not_after: stored.not_after,
        der,
    })
}

/// The stored certificate for clients without a server name, if it is there, belongs to
/// `key` and really names what its record says. Anything less is simply issued again over
/// the same key, so the pin does not change.
fn load_issued(dir: &Path, key: &Arc<dyn SigningKey>) -> Option<Issued> {
    let issued = read_issued(dir, CERT_FILE, NAMES_FILE)?;
    certified(&issued, None, key).keys_match().ok()?;
    // The record decides whether a start re-issues, so it must not promise more than the
    // certificate holds (files from an interrupted write, or copied from elsewhere).
    names_all(&issued.der, &issued.names).then_some(issued)
}

/// The stored `.local` certificate, if it belongs to `key` and chains to `authority` for
/// every name its record holds.
fn load_local(dir: &Path, key: &Arc<dyn SigningKey>, authority: &Authority) -> Option<Issued> {
    let issued = read_issued(dir, LOCAL_CERT_FILE, LOCAL_NAMES_FILE)?;
    certified(&issued, Some(authority), key).keys_match().ok()?;
    chain_valid_for(&authority.der, &issued.der, &issued.names, Utc::now()).then_some(issued)
}

/// Whether the certificate `der` is valid for every name in `names`, as a client that checks
/// names would see it.
fn names_all(der: &[u8], names: &CertNames) -> bool {
    let der = CertificateDer::from(der.to_vec());
    let Ok(parsed) = ParsedCertificate::try_from(&der) else {
        return false;
    };
    server_names(names).is_some_and(|names| {
        names
            .iter()
            .all(|name| rustls::client::verify_server_name(&parsed, name).is_ok())
    })
}

fn server_names(names: &CertNames) -> Option<Vec<ServerName<'static>>> {
    let dns = names
        .dns
        .iter()
        .map(|name| ServerName::try_from(name.clone()).ok());
    let ips = names.ips.iter().map(|ip| Some(ServerName::from(*ip)));
    dns.chain(ips).collect()
}

/// Whether `leaf` chains to the root `ca` (signature, validity, server use and the root's
/// name constraints) and is valid for every name in `names`, as a client that was given the
/// root would see it.
fn chain_valid_for(ca: &[u8], leaf: &[u8], names: &CertNames, now: DateTime<Utc>) -> bool {
    server_names(names).is_some_and(|names| verify_chain(ca, leaf, &names, now).is_ok())
}

/// Path validation of `leaf` against the root `ca` alone, then each of `names`.
fn verify_chain(
    ca: &[u8],
    leaf: &[u8],
    names: &[ServerName<'_>],
    now: DateTime<Utc>,
) -> Result<(), webpki::Error> {
    let ca = CertificateDer::from(ca);
    let anchor = webpki::anchor_from_trusted_cert(&ca)?;
    let leaf = CertificateDer::from(leaf);
    let end_entity = webpki::EndEntityCert::try_from(&leaf)?;
    let time = UnixTime::since_unix_epoch(std::time::Duration::from_secs(
        u64::try_from(now.timestamp()).unwrap_or_default(),
    ));
    end_entity.verify_for_usage(
        &[
            webpki::ring::ECDSA_P256_SHA256,
            webpki::ring::ECDSA_P384_SHA384,
            webpki::ring::ED25519,
        ],
        &[anchor],
        &[],
        time,
        webpki::KeyUsage::server_auth(),
        None,
        None,
    )?;
    names
        .iter()
        .try_for_each(|name| end_entity.verify_is_valid_for_subject_name(name))
}

fn store_issued(
    dir: &Path,
    cert_file: &str,
    names_file: &str,
    issued: &Issued,
) -> Result<(), String> {
    let names = serde_json::to_vec(&StoredNames {
        names: issued.names.clone(),
        not_after: issued.not_after,
    })
    .map_err(|e| e.to_string())?;
    // Certificate first: a crash in between leaves the new certificate with the record of
    // the previous one; the load checks catch a record that promises more than it holds.
    write_private(&dir.join(cert_file), &issued.der)
        .and_then(|()| write_private(&dir.join(names_file), &names))
        .map_err(|e| format!("cannot store the TLS certificate: {e}"))
}

fn colon_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .try_into()
        .expect("SHA-256 is 32 bytes")
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    #[cfg(unix)]
    {
        // `mode` only counts for a directory this call created.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Tighten a file written by a version that used the default mode. Best effort: a file that
/// cannot be changed is still usable.
fn restrict_to_owner(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            {
                warn!(%err, "could not restrict the bridge TLS key to its owner");
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Write `contents` to `path` readable by the owner only, and never half: a temporary file
/// created private, flushed to disk, then renamed into place.
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // A leftover from a crash may have any mode; start from nothing.
    let _ = std::fs::remove_file(&tmp);

    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Move an unusable file out of the way, keeping it for whoever wants to look.
fn set_aside(path: &Path) {
    if !path.exists() {
        return;
    }
    let mut aside = path.as_os_str().to_owned();
    aside.push(".unusable");
    if std::fs::rename(path, &aside).is_err() {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::client::danger::ServerCertVerifier;
    use rustls::server::ParsedCertificate;
    use tempfile::tempdir;

    const LAN: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 23));
    const OTHER_LAN: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8));

    fn load(dir: &Path, addresses: &[IpAddr]) -> Arc<BridgeCertificate> {
        load_or_create(Some(dir), "desk", addresses).unwrap()
    }

    /// Whether a client that checks names accepts `der` for `name`.
    fn names(der: &[u8], name: &str) -> bool {
        let der = CertificateDer::from(der.to_vec());
        let parsed = ParsedCertificate::try_from(&der).unwrap();
        let name = ServerName::try_from(name.to_owned()).unwrap();
        rustls::client::verify_server_name(&parsed, &name).is_ok()
    }

    /// The serial number of a v3 certificate: Certificate { tbsCertificate { [0] version,
    /// serialNumber, .. }, .. }.
    fn serial(der: &[u8]) -> Vec<u8> {
        // Skips a tag and its length, returning (content start, content length).
        fn header(der: &[u8], at: usize) -> (usize, usize) {
            let first = der[at + 1] as usize;
            if first < 0x80 {
                return (at + 2, first);
            }
            let n = first & 0x7f;
            let len = der[at + 2..at + 2 + n]
                .iter()
                .fold(0, |acc, b| (acc << 8) | *b as usize);
            (at + 2 + n, len)
        }
        let (certificate, _) = header(der, 0);
        let (tbs, _) = header(der, certificate);
        let (version, version_len) = header(der, tbs);
        let (serial, serial_len) = header(der, version + version_len);
        der[serial..serial + serial_len].to_vec()
    }

    #[test]
    fn the_certificate_persists_across_starts() {
        let dir = tempdir().unwrap();
        let tls = dir.path().join("tls");
        let first = load(&tls, &[LAN]);
        let second = load(&tls, &[LAN]);
        assert!(!first.replaced_unusable() && !second.replaced_unusable());
        assert_eq!(first.certificate_der(), second.certificate_der());
        assert_eq!(first.pin(), second.pin());
    }

    #[test]
    fn the_names_follow_the_addresses_and_the_key_stays() {
        let dir = tempdir().unwrap();
        let tls = dir.path().join("tls");
        let cert = load(&tls, &[LAN]);
        let pin = cert.pin();
        let first = cert.certificate_der();
        for name in [
            "192.168.1.23",
            "127.0.0.1",
            "::1",
            "localhost",
            "desk.local",
        ] {
            assert!(names(&first, name), "{name}");
        }
        assert!(!names(&first, "10.0.0.8"));

        // The laptop joins another network.
        assert!(cert.ensure_covers("desk", &[OTHER_LAN]).unwrap());
        let second = cert.certificate_der();
        assert!(names(&second, "10.0.0.8"));
        assert!(
            names(&second, "192.168.1.23"),
            "the earlier network is kept"
        );
        assert_ne!(
            serial(&first),
            serial(&second),
            "Firefox refuses a reused serial"
        );
        assert_eq!(cert.pin(), pin, "a pinned client keeps trusting it");
        assert!(!cert.ensure_covers("desk", &[OTHER_LAN]).unwrap());

        // Back home: nothing to do, so no new warning in a browser.
        assert!(!cert.ensure_covers("desk", &[LAN]).unwrap());
        assert_eq!(cert.certificate_der(), second);

        // Renamed: the new `.local` name in, the old one out.
        assert!(cert.ensure_covers("study", &[LAN]).unwrap());
        let renamed = cert.certificate_der();
        assert!(names(&renamed, "study.local") && !names(&renamed, "desk.local"));

        // What is in use is what the next start finds.
        let again = load_or_create(Some(&tls), "study", &[LAN]).unwrap();
        assert_eq!(again.certificate_der(), renamed);
        assert_eq!(again.pin(), pin);
    }

    #[test]
    fn handshakes_get_the_certificate_in_use() {
        let dir = tempdir().unwrap();
        let cert = load(dir.path(), &[]);
        assert!(!cert.covers(LAN));
        cert.ensure_covers("desk", &[LAN]).unwrap();
        assert!(cert.covers(LAN));
        let served = cert.current.read().unwrap().cert[0].to_vec();
        assert_eq!(served, cert.certificate_der());
        cert.current.read().unwrap().keys_match().unwrap();
    }

    #[test]
    fn addresses_from_long_ago_make_room() {
        let mut names = CertNames::default();
        for i in 0..40u8 {
            names = CertNames::wanted("desk", &[IpAddr::V4(Ipv4Addr::new(10, 0, 0, i))])
                .merged_with(Some(names));
        }
        assert_eq!(names.ips.len(), MAX_IP_NAMES);
        assert!(names.ips.contains(&IpAddr::V4(Ipv4Addr::new(10, 0, 0, 39))));
        assert!(names.ips.contains(&IpAddr::V4(Ipv4Addr::new(10, 0, 0, 26))));
        assert!(!names.ips.contains(&IpAddr::V4(Ipv4Addr::new(10, 0, 0, 25))));
    }

    #[test]
    fn a_certificate_near_its_end_is_renewed() {
        let dir = tempdir().unwrap();
        let cert = load(dir.path(), &[LAN]);
        cert.lock().issued.not_after = Utc::now() + TimeDelta::days(3);
        assert!(cert.ensure_covers("desk", &[LAN]).unwrap());
        assert!(cert.lock().issued.not_after - Utc::now() > TimeDelta::days(390));
    }

    #[cfg(unix)]
    #[test]
    fn the_key_and_its_directory_are_owner_only_also_for_files_from_older_versions() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let dir = tempdir().unwrap();
        let tls = dir.path().join("tls");
        load(&tls, &[]);
        assert_eq!(mode(&tls), 0o700);
        assert_eq!(mode(&tls.join(KEY_FILE)), 0o600);

        // What 0.1.0 left behind: default modes on the directory and the key.
        std::fs::set_permissions(&tls, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(tls.join(KEY_FILE), std::fs::Permissions::from_mode(0o664))
            .unwrap();
        load(&tls, &[]);
        assert_eq!(mode(&tls), 0o700);
        assert_eq!(mode(&tls.join(KEY_FILE)), 0o600);
    }

    /// What 0.1.0 stored: a certificate with fixed names and no record of them. The key is
    /// kept, so the pin is the old key's.
    #[test]
    fn a_certificate_from_an_older_version_is_reissued_over_its_key() {
        let dir = tempdir().unwrap();
        let old_key = KeyPair::generate().unwrap();
        let old_cert = CertificateParams::new(vec!["localhost".to_owned()])
            .unwrap()
            .self_signed(&old_key)
            .unwrap();
        std::fs::write(dir.path().join(KEY_FILE), old_key.serialize_der()).unwrap();
        std::fs::write(dir.path().join(CERT_FILE), old_cert.der()).unwrap();

        let cert = load(dir.path(), &[LAN]);
        assert!(!cert.replaced_unusable());
        assert_eq!(
            cert.spki_sha256(),
            sha256(&old_key.subject_public_key_info())
        );
        assert!(names(&cert.certificate_der(), "192.168.1.23"));
    }

    #[test]
    fn damaged_material_is_replaced_and_reported_instead_of_keeping_the_bridge_off() {
        let dir = tempdir().unwrap();
        let tls = dir.path().join("tls");
        let original = load(&tls, &[]);

        // A key cut off by a full disk or a crash.
        let key = std::fs::read(tls.join(KEY_FILE)).unwrap();
        std::fs::write(tls.join(KEY_FILE), &key[..key.len() / 2]).unwrap();
        let replaced = load(&tls, &[]);
        assert!(replaced.replaced_unusable());
        assert_ne!(replaced.pin(), original.pin());
        assert!(tls.join(format!("{KEY_FILE}.unusable")).exists());

        // The replacement is stored: the next start is quiet again.
        let next = load(&tls, &[]);
        assert!(!next.replaced_unusable());
        assert_eq!(next.pin(), replaced.pin());

        // A certificate that does not belong to the key: the key is the identity, so only
        // the certificate is issued again.
        let other = tempdir().unwrap();
        load(other.path(), &[]);
        std::fs::copy(other.path().join(CERT_FILE), tls.join(CERT_FILE)).unwrap();
        let reissued = load(&tls, &[]);
        assert!(!reissued.replaced_unusable());
        assert_eq!(reissued.pin(), replaced.pin());
        reissued.current.read().unwrap().keys_match().unwrap();

        // The key is gone and only its certificate is left.
        std::fs::remove_file(tls.join(KEY_FILE)).unwrap();
        let lost = load(&tls, &[]);
        assert!(lost.replaced_unusable());
        assert_ne!(lost.pin(), replaced.pin());
    }

    /// What an interrupted write could leave: the record of a re-issue next to the
    /// certificate from before it. Trusting the record would serve, for good, a certificate
    /// without the new address.
    #[test]
    fn a_record_that_promises_names_the_certificate_lacks_is_not_trusted() {
        let dir = tempdir().unwrap();
        let before = load(dir.path(), &[LAN]).certificate_der();
        let cert = load(dir.path(), &[LAN]);
        cert.ensure_covers("desk", &[OTHER_LAN]).unwrap();
        let pin = cert.pin();
        drop(cert);
        std::fs::write(dir.path().join(CERT_FILE), &before).unwrap();

        let again = load(dir.path(), &[OTHER_LAN]);
        assert!(names(&again.certificate_der(), "10.0.0.8"));
        assert_eq!(again.pin(), pin);
        assert!(!again.replaced_unusable());
    }

    #[test]
    fn the_certificate_fingerprint_follows_the_certificate_and_the_key_one_does_not() {
        let dir = tempdir().unwrap();
        let cert = load(dir.path(), &[LAN]);
        let (key, first) = (cert.fingerprint(), cert.certificate_fingerprint());
        assert_eq!(
            first,
            colon_hex(&sha256(&cert.certificate_der())),
            "what a viewer computes over the certificate it was shown"
        );
        cert.ensure_covers("desk", &[OTHER_LAN]).unwrap();
        assert_ne!(cert.certificate_fingerprint(), first);
        assert_eq!(cert.fingerprint(), key);
    }

    #[test]
    fn the_fingerprint_is_the_pin_in_another_spelling() {
        let dir = tempdir().unwrap();
        let cert = load(dir.path(), &[]);
        let from_pin = URL_SAFE_NO_PAD.decode(cert.pin()).unwrap();
        let from_fingerprint = hex::decode(cert.fingerprint().replace(':', "")).unwrap();
        assert_eq!(from_pin, from_fingerprint);
        assert_eq!(from_pin.len(), 32);
        assert_eq!(cert.fingerprint().len(), 32 * 3 - 1);
    }

    const LABEL: &str = "desk";

    /// A client given the root (an iPhone with the profile installed and trusted), as rustls
    /// sees it, connecting by `name` with SNI: the chain served for a server name.
    fn trusted_client_accepts(cert: &BridgeCertificate, name: &str) -> Result<(), rustls::Error> {
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from(cert.ca_certificate_der()))
            .unwrap();
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(rustls::crypto::ring::default_provider()),
        )
        .build()
        .unwrap();
        let chain = cert.pick(Some(name)).cert.clone();
        verifier
            .verify_server_cert(
                &chain[0],
                &chain[1..],
                &ServerName::try_from(name.to_owned()).unwrap(),
                &[],
                UnixTime::now(),
            )
            .map(drop)
    }

    /// A certificate for `sans` signed by the desktop's root: what someone holding the
    /// root's key could make.
    fn signed_by_root(cert: &BridgeCertificate, sans: Vec<SanType>) -> Vec<u8> {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.subject_alt_names = sans;
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let state = cert.lock();
        params
            .signed_by(&key, &state.authority.issuer())
            .unwrap()
            .der()
            .to_vec()
    }

    fn dns(name: &str) -> SanType {
        SanType::DnsName(name.to_owned().try_into().unwrap())
    }

    fn ip(text: &str) -> SanType {
        SanType::IpAddress(text.parse().unwrap())
    }

    #[test]
    fn clients_with_a_server_name_get_the_root_signed_certificate_and_others_the_old_one() {
        let dir = tempdir().unwrap();
        let cert = load(dir.path(), &[LAN]);
        // No SNI (an IP address): the self-signed certificate, alone, naming the address.
        let by_address = cert.pick(None);
        assert_eq!(by_address.cert.len(), 1);
        assert_eq!(
            by_address.cert[0].as_ref(),
            cert.certificate_der().as_slice()
        );
        assert!(names(&cert.certificate_der(), "192.168.1.23"));
        // SNI: the certificate for the name, then the root.
        let by_name = cert.pick(Some("desk.local"));
        assert_eq!(by_name.cert.len(), 2);
        assert_eq!(
            by_name.cert[0].as_ref(),
            cert.local_certificate_der().as_slice()
        );
        assert_eq!(
            by_name.cert[1].as_ref(),
            cert.ca_certificate_der().as_slice()
        );
        by_name.keys_match().unwrap();
        by_address.keys_match().unwrap();
        // Same key in both: one pin.
        for der in [cert.certificate_der(), cert.local_certificate_der()] {
            let der = CertificateDer::from(der);
            let parsed = ParsedCertificate::try_from(&der).unwrap();
            assert_eq!(
                sha256(parsed.subject_public_key_info().as_ref()),
                cert.spki_sha256()
            );
        }
        // The root-signed one names no address.
        assert!(!names(&cert.local_certificate_der(), "192.168.1.23"));
        trusted_client_accepts(&cert, "desk.local").unwrap();
        trusted_client_accepts(&cert, "localhost").unwrap();
        assert!(trusted_client_accepts(&cert, "other.local").is_err());
    }

    /// The point of the constraints: with the root's key, nothing but this desktop's own
    /// name can be vouched for. Not an address (a router page, a NAS), not another `.local`
    /// name, not a public name.
    #[test]
    fn the_root_vouches_for_this_desktops_name_only() {
        let dir = tempdir().unwrap();
        let cert = load(dir.path(), &[LAN]);
        let ca_der = cert.ca_certificate_der();
        let cases: Vec<(Vec<SanType>, &str)> = vec![
            (vec![ip("192.168.1.1")], "192.168.1.1"),
            (vec![ip("10.0.0.1")], "10.0.0.1"),
            (vec![ip("127.0.0.1")], "127.0.0.1"),
            (vec![ip("0.0.0.1")], "0.0.0.1"),
            (vec![ip("8.8.8.8")], "8.8.8.8"),
            (vec![ip("fe80::1")], "fe80::1"),
            (vec![ip("::1")], "::1"),
            (vec![dns("nas.local")], "nas.local"),
            (vec![dns("other-desk.local")], "other-desk.local"),
            (vec![dns("example.com")], "example.com"),
            (
                vec![dns("desk.local.example.com")],
                "desk.local.example.com",
            ),
            // One permitted name does not carry a forbidden one along.
            (vec![dns("desk.local"), ip("192.168.1.1")], "desk.local"),
            (vec![dns("desk.local"), dns("nas.local")], "desk.local"),
        ];
        for (sans, name) in cases {
            let leaf = signed_by_root(&cert, sans);
            let server_name = ServerName::try_from(name.to_owned()).unwrap();
            assert_eq!(
                verify_chain(&ca_der, &leaf, &[server_name], Utc::now()),
                Err(webpki::Error::NameConstraintViolation),
                "{name}"
            );
        }
        for name in ["desk.local", "localhost"] {
            let leaf = signed_by_root(&cert, vec![dns(name)]);
            let server_name = ServerName::try_from(name.to_owned()).unwrap();
            verify_chain(&ca_der, &leaf, &[server_name], Utc::now()).unwrap();
        }
    }

    #[test]
    fn the_root_is_a_constrained_ca_and_persists() {
        let dir = tempdir().unwrap();
        let first = load(dir.path(), &[LAN]);
        let der = first.ca_certificate_der();
        let ca = CertificateDer::from(der.as_slice());
        let anchor = webpki::anchor_from_trusted_cert(&ca).unwrap();
        assert!(anchor.name_constraints.is_some(), "constraints in the root");
        // The extension is marked critical: OID 2.5.29.30, then BOOLEAN TRUE.
        let critical_name_constraints = [0x06, 0x03, 0x55, 0x1d, 0x1e, 0x01, 0x01, 0xff];
        assert!(der
            .windows(critical_name_constraints.len())
            .any(|w| w == critical_name_constraints));
        assert_eq!(first.ca_fingerprint(), colon_hex(&sha256(&der)));

        // A new address re-issues the address certificate, not the root or the named one.
        let local = first.local_certificate_der();
        first.ensure_covers(LABEL, &[OTHER_LAN]).unwrap();
        assert_eq!(first.ca_certificate_der(), der);
        assert_eq!(first.local_certificate_der(), local);
        let again = load(dir.path(), &[OTHER_LAN]);
        assert_eq!(again.ca_certificate_der(), der);
        assert_eq!(again.local_certificate_der(), local);
        assert_eq!(again.certificate_der(), first.certificate_der());
        assert!(!again.ios_profile_outdated());
    }

    /// 0.1.x left a self-signed certificate and its key, no root. The next start keeps that
    /// certificate for clients without a server name (no new browser warning), makes a root
    /// and a named certificate over the same key.
    #[test]
    fn an_install_without_a_root_gets_one_and_keeps_its_certificate_and_key() {
        let dir = tempdir().unwrap();
        let tls = dir.path().join("tls");
        let old = load(&tls, &[LAN]);
        let (pin, served) = (old.pin(), old.certificate_der());
        drop(old);
        for file in [
            CA_KEY_FILE,
            CA_CERT_FILE,
            CA_RECORD_FILE,
            LOCAL_CERT_FILE,
            LOCAL_NAMES_FILE,
        ] {
            std::fs::remove_file(tls.join(file)).unwrap();
        }
        let migrated = load(&tls, &[LAN]);
        assert!(!migrated.replaced_unusable());
        assert_eq!(
            migrated.pin(),
            pin,
            "pins and the pairing QR fingerprint do not change"
        );
        assert_eq!(
            migrated.certificate_der(),
            served,
            "browsers see what they saw"
        );
        trusted_client_accepts(&migrated, "desk.local").unwrap();
        assert!(
            !migrated.ios_profile_outdated(),
            "no profile was ever handed out"
        );
    }

    /// Renamed: the root is for the old name only, so a new one is issued and an iPhone that
    /// installed the old one is told to install the new profile.
    #[test]
    fn a_rename_needs_a_new_root_and_says_so_once_a_profile_was_handed_out() {
        let dir = tempdir().unwrap();
        let cert = load(dir.path(), &[LAN]);
        let root = cert.ca_certificate_der();
        // Renamed before any profile went out: nothing to tell.
        cert.ensure_covers("study", &[LAN]).unwrap();
        assert_ne!(cert.ca_certificate_der(), root);
        trusted_client_accepts(&cert, "study.local").unwrap();
        assert!(trusted_client_accepts(&cert, "desk.local").is_err());
        assert!(!cert.ios_profile_outdated());
        // A profile built before the rename carries the old root and is not recorded: the
        // next rename has nothing to tell either.
        assert!(!cert.mark_profile_handed_out(&colon_hex(&sha256(&root))));
        cert.ensure_covers("studio", &[LAN]).unwrap();
        assert!(!cert.ios_profile_outdated());

        assert!(cert.mark_profile_handed_out(&cert.ca_fingerprint()));
        let root = cert.ca_certificate_der();
        cert.ensure_covers("den", &[LAN]).unwrap();
        assert_ne!(cert.ca_certificate_der(), root);
        assert!(cert.ios_profile_outdated());
        drop(cert);
        // Also after a restart, and also when the rename happened while the app was closed.
        let again = load_or_create(Some(dir.path()), "den", &[LAN]).unwrap();
        assert!(again.ios_profile_outdated());
        let renamed_offline = load_or_create(Some(dir.path()), "attic", &[LAN]).unwrap();
        assert!(renamed_offline.ios_profile_outdated());
        trusted_client_accepts(&renamed_offline, "attic.local").unwrap();
        // Until a profile with the current root goes out.
        assert!(renamed_offline.mark_profile_handed_out(&renamed_offline.ca_fingerprint()));
        assert!(!renamed_offline.ios_profile_outdated());
        drop(renamed_offline);
        assert!(!load_or_create(Some(dir.path()), "attic", &[LAN])
            .unwrap()
            .ios_profile_outdated());
    }

    #[test]
    fn a_damaged_root_key_is_replaced_and_reported() {
        let dir = tempdir().unwrap();
        let first = load(dir.path(), &[LAN]);
        let (root, pin) = (first.ca_certificate_der(), first.pin());
        drop(first);
        std::fs::write(dir.path().join(CA_KEY_FILE), b"not a key").unwrap();
        let replaced = load(dir.path(), &[LAN]);
        assert_ne!(replaced.ca_certificate_der(), root);
        assert_eq!(replaced.pin(), pin, "the bridge key is another file");
        assert!(
            replaced.ios_profile_outdated(),
            "a phone may have installed the old root"
        );
        trusted_client_accepts(&replaced, "desk.local").unwrap();
    }

    /// A root near its end is issued again over the same key and subject, so certificates it
    /// signed before still chain to it (and to the old root, until that one expires).
    #[test]
    fn a_root_near_its_end_is_issued_again() {
        let dir = tempdir().unwrap();
        let first = load(dir.path(), &[LAN]);
        let root = first.ca_certificate_der();
        assert!(first.mark_profile_handed_out(&first.ca_fingerprint()));
        drop(first);
        let mut record = load_authority_record(dir.path()).unwrap();
        record.not_after = Utc::now() + TimeDelta::days(100);
        store_authority_record(dir.path(), &record).unwrap();
        let renewed = load(dir.path(), &[LAN]);
        assert_ne!(renewed.ca_certificate_der(), root);
        assert!(renewed.ios_profile_outdated());
        trusted_client_accepts(&renewed, "desk.local").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_root_key_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        load(dir.path(), &[]);
        let mode = std::fs::metadata(dir.path().join(CA_KEY_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
