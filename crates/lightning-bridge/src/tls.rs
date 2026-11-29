//! The bridge's TLS identity.
//!
//! The identity is the private key, not the certificate. The key is generated once and kept;
//! the certificate is re-issued over the same key whenever the names a phone reaches this
//! desktop by change (a new LAN address, a renamed desktop) or it is about to expire. A client
//! that pins the SHA-256 of the key's SubjectPublicKeyInfo (a native app, from the pairing
//! QR) keeps working across every re-issue, and a client that checks names finds the address
//! it used in the certificate.
//!
//! A browser cannot pin anything: it warns about a self-signed certificate whatever names it
//! carries, and its first visit is trust on first use.
//!
//! A new certificate replaces the old one without restarting the listener: the acceptor asks
//! [`BridgeCertificate`] for the current certificate on every handshake.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Datelike, TimeDelta, Utc};
use rcgen::{
    date_time_ymd, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, PublicKeyData, SanType, SerialNumber,
};
use rustls::pki_types::ServerName;
use rustls::server::{ClientHello, ParsedCertificate, ResolvesServerCert};
use rustls::sign::{CertifiedKey, SigningKey};
use rustls::ServerConfig;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, warn};

const CERT_FILE: &str = "bridge_cert.der";
const KEY_FILE: &str = "bridge_key.der";
/// What the stored certificate was issued for, so a start can tell whether it still fits
/// without parsing X.509.
const NAMES_FILE: &str = "bridge_cert.json";

/// The longest validity browsers accept for a server certificate.
const VALIDITY: TimeDelta = TimeDelta::days(397);
/// Re-issued this long before it expires.
const RENEW_BEFORE: TimeDelta = TimeDelta::days(30);
/// Addresses the certificate names at most: the current ones, then earlier ones, newest
/// first. A laptop that moves between a few networks settles on one certificate that covers
/// all of them, instead of a new one (and a new browser warning) at every move.
const MAX_IP_NAMES: usize = 16;

/// Load the bridge's key (creating it the first time) and a certificate over it that names
/// `host_label.local`, localhost and `addresses`.
///
/// The private key is the bridge's identity towards every paired phone, so it is kept
/// readable by the owner only: the directory is created private, the key file is written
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
    let (key_der, replaced_unusable) = load_or_create_key(cert_dir)?;
    let key_pair = KeyPair::try_from(key_der.as_slice()).map_err(|e| e.to_string())?;
    let signing_key = signing_key(&key_der)?;
    let spki_sha256 = sha256(&key_pair.subject_public_key_info());

    let wanted = CertNames::wanted(host_label, addresses);
    let stored = cert_dir.and_then(|dir| load_issued(dir, &signing_key));
    let issued = match stored {
        Some(issued) if !issued.needs_reissue(&wanted, Utc::now()) => issued,
        stored => {
            let issued = issue(&key_pair, wanted.merged_with(stored.map(|i| i.names)))?;
            if let Some(dir) = cert_dir {
                store_issued(dir, &issued)?;
            }
            issued
        }
    };
    let current = certified(&issued, &signing_key);
    Ok(Arc::new(BridgeCertificate {
        dir: cert_dir.map(Path::to_path_buf),
        key_pair,
        signing_key,
        spki_sha256,
        replaced_unusable,
        issued: Mutex::new(issued),
        current: RwLock::new(current),
    }))
}

pub struct BridgeCertificate {
    dir: Option<PathBuf>,
    key_pair: KeyPair,
    signing_key: Arc<dyn SigningKey>,
    spki_sha256: [u8; 32],
    replaced_unusable: bool,
    /// Held while a certificate is issued, so that two connections arriving on a new address
    /// issue one certificate, not two.
    issued: Mutex<Issued>,
    /// What handshakes are answered with.
    current: RwLock<Arc<CertifiedKey>>,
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
    /// certificate viewers show it (Chrome: "Public key SHA-256"). The same across re-issues.
    pub fn fingerprint(&self) -> String {
        colon_hex(&self.spki_sha256)
    }

    /// The same SHA-256 in base64url without padding: the pin a native client compares with
    /// the key the server presents. The pairing QR and the mDNS record carry this.
    pub fn pin(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.spki_sha256)
    }

    /// SHA-256 of the certificate served right now (DER), colon hex: what phone certificate
    /// viewers (Android, iOS) show as the fingerprint. Unlike [`fingerprint`](Self::fingerprint)
    /// it changes whenever the certificate is re-issued, so read it when it is shown.
    pub fn certificate_fingerprint(&self) -> String {
        colon_hex(&sha256(&self.lock_issued().der))
    }

    pub fn spki_sha256(&self) -> [u8; 32] {
        self.spki_sha256
    }

    /// The stored key could not be used (or was lost) and a new one was generated: clients
    /// that pinned or installed the old one have to trust this one.
    pub fn replaced_unusable(&self) -> bool {
        self.replaced_unusable
    }

    /// The certificate handshakes are answered with right now.
    pub fn certificate_der(&self) -> Vec<u8> {
        self.lock_issued().der.clone()
    }

    /// Whether the current certificate names `ip`.
    pub fn covers(&self, ip: IpAddr) -> bool {
        self.lock_issued().names.ips.contains(&ip)
    }

    /// Make sure the certificate names `host_label.local` and `addresses`, re-issuing it over
    /// the same key if it does not (or is about to expire). Returns whether it was re-issued.
    /// Writes files: call it where blocking is fine.
    pub fn ensure_covers(&self, host_label: &str, addresses: &[IpAddr]) -> Result<bool, String> {
        let wanted = CertNames::wanted(host_label, addresses);
        let mut issued = self.lock_issued();
        if !issued.needs_reissue(&wanted, Utc::now()) {
            return Ok(false);
        }
        let next = issue(
            &self.key_pair,
            wanted.merged_with(Some(issued.names.clone())),
        )?;
        if let Some(dir) = &self.dir {
            store_issued(dir, &next)?;
        }
        *self.current.write().unwrap_or_else(PoisonError::into_inner) =
            certified(&next, &self.signing_key);
        *issued = next;
        debug!(
            addresses = issued.names.ips.len(),
            "re-issued the bridge certificate"
        );
        Ok(true)
    }

    fn lock_issued(&self) -> MutexGuard<'_, Issued> {
        self.issued.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ResolvesServerCert for BridgeCertificate {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(
            self.current
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
    }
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

fn issue(key_pair: &KeyPair, names: CertNames) -> Result<Issued, String> {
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
    // Valid from yesterday, for a phone whose clock is a little behind.
    let now = Utc::now();
    let not_before = (now - TimeDelta::days(1)).date_naive();
    let not_after = (now + VALIDITY).date_naive();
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
    // Random: every certificate over this key has the same issuer name, and Firefox refuses
    // a second certificate with an issuer and serial it has seen before. rcgen's default
    // serial is derived from the key, i.e. the same every time.
    let mut serial = uuid::Uuid::new_v4().into_bytes().to_vec();
    serial[0] &= 0x7f;
    params.serial_number = Some(SerialNumber::from(serial));
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

    let cert = params.self_signed(key_pair).map_err(|e| e.to_string())?;
    Ok(Issued {
        names,
        not_after: not_after.and_time(chrono::NaiveTime::MIN).and_utc(),
        der: cert.der().to_vec(),
    })
}

fn certified(issued: &Issued, key: &Arc<dyn SigningKey>) -> Arc<CertifiedKey> {
    Arc::new(CertifiedKey::new(
        vec![CertificateDer::from(issued.der.clone())],
        key.clone(),
    ))
}

fn signing_key(key_der: &[u8]) -> Result<Arc<dyn SigningKey>, String> {
    let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der.to_vec()));
    rustls::crypto::ring::sign::any_supported_type(&der).map_err(|e| e.to_string())
}

/// The stored key, or a new one. A key that is there but unusable (cut off, damaged) is set
/// aside and replaced, together with its certificate: refusing to start would leave the
/// bridge off for good, since nothing else ever rewrites these files. The second value says
/// whether an identity was replaced.
fn load_or_create_key(dir: Option<&Path>) -> Result<(Vec<u8>, bool), String> {
    let Some(dir) = dir else {
        return Ok((new_key()?, false));
    };
    let key_path = dir.join(KEY_FILE);
    let cert_path = dir.join(CERT_FILE);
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
                warn!(%reason, "the stored bridge key cannot be used; generating a new one");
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
        let _ = std::fs::remove_file(dir.join(NAMES_FILE));
    }
    let der = new_key()?;
    write_private(&key_path, &der).map_err(|e| format!("cannot store the TLS key: {e}"))?;
    Ok((der, replaced))
}

fn new_key() -> Result<Vec<u8>, String> {
    Ok(KeyPair::generate()
        .map_err(|e| e.to_string())?
        .serialize_der())
}

/// The stored certificate, if it is there, belongs to `key` and really names what its record
/// says. Anything less is simply issued again over the same key, so the pin does not change.
fn load_issued(dir: &Path, key: &Arc<dyn SigningKey>) -> Option<Issued> {
    let der = std::fs::read(dir.join(CERT_FILE)).ok()?;
    let stored: StoredNames =
        serde_json::from_slice(&std::fs::read(dir.join(NAMES_FILE)).ok()?).ok()?;
    let issued = Issued {
        names: stored.names,
        not_after: stored.not_after,
        der,
    };
    certified(&issued, key).keys_match().ok()?;
    // The record decides whether a start re-issues, so it must not promise more than the
    // certificate holds (files from an interrupted write, or copied from elsewhere).
    names_all(&issued.der, &issued.names).then_some(issued)
}

/// Whether the certificate `der` is valid for every name in `names`, as a client that checks
/// names would see it.
fn names_all(der: &[u8], names: &CertNames) -> bool {
    let der = CertificateDer::from(der.to_vec());
    let Ok(parsed) = ParsedCertificate::try_from(&der) else {
        return false;
    };
    let dns = names
        .dns
        .iter()
        .map(|name| ServerName::try_from(name.clone()).ok());
    let ips = names.ips.iter().map(|ip| Some(ServerName::from(*ip)));
    dns.chain(ips).all(|name| {
        name.is_some_and(|name| rustls::client::verify_server_name(&parsed, &name).is_ok())
    })
}

fn store_issued(dir: &Path, issued: &Issued) -> Result<(), String> {
    let names = serde_json::to_vec(&StoredNames {
        names: issued.names.clone(),
        not_after: issued.not_after,
    })
    .map_err(|e| e.to_string())?;
    // Certificate first: a crash in between leaves the new certificate with the record of
    // the previous one, whose names it includes (a re-issue keeps the earlier addresses), so
    // the next start at worst issues once more. The other order would leave a record that
    // promises names the stored certificate lacks; `load_issued` checks for that as well.
    write_private(&dir.join(CERT_FILE), &issued.der)
        .and_then(|()| write_private(&dir.join(NAMES_FILE), &names))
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
        cert.lock_issued().not_after = Utc::now() + TimeDelta::days(3);
        assert!(cert.ensure_covers("desk", &[LAN]).unwrap());
        assert!(cert.lock_issued().not_after - Utc::now() > TimeDelta::days(390));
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
}
