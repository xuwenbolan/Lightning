use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tracing::{debug, warn};

pub const SERVICE_TYPE: &str = "_lightning._tcp.local.";

/// The DNS label this desktop answers to as `<label>.local`: the device name reduced to
/// letters, digits and hyphens, then a hyphen and the first four characters of the desktop
/// id. Also a name in the bridge's TLS certificate.
///
/// The suffix keeps the name apart from the one the operating system itself announces for
/// the machine (Windows and macOS answer to `<computer name>.local`, which the plain
/// reduction can equal) and from a second install with the same device name: two
/// responders for one name make mDNS rename one of them, or answer for the wrong machine.
pub fn host_label(device_name: &str, desktop_id: &str) -> String {
    let reduced: String = device_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect::<String>()
        .to_lowercase();
    // A DNS label may not start or end with a hyphen ("张三-MacBook" reduces to
    // "-macbook"); certificates refuse such a name.
    let mut label = reduced.trim_matches('-').to_owned();
    if label.is_empty() {
        label = "lightning".to_owned();
    }
    let suffix: String = desktop_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(4)
        .collect::<String>()
        .to_lowercase();
    if suffix.is_empty() {
        label.truncate(63);
        return label.trim_end_matches('-').to_owned();
    }
    // A DNS label holds at most 63 bytes (all ASCII here).
    label.truncate(63 - 1 - suffix.len());
    let label = label.trim_end_matches('-');
    format!("{label}-{suffix}")
}

/// The TXT record: `proto`, `id` (the short desktop id from the pairing QR, not the
/// configuration's device id) and, with TLS, `fp` (the certificate key pin from the QR). A
/// native client browses `_lightning._tcp`, picks the record whose `id` it paired with and
/// connects only if the server's key matches its pin; `fp` lets it skip records of other
/// desktops without connecting. Both are as stable as the desktop itself, which is what makes
/// rediscovery possible, and say nothing a connection to the port would not.
pub fn txt_properties(desktop_id: &str, tls_pin: Option<&str>) -> HashMap<String, String> {
    let mut props = HashMap::new();
    props.insert("proto".to_owned(), "lightning-bridge/1".to_owned());
    if !desktop_id.is_empty() {
        props.insert("id".to_owned(), desktop_id.to_owned());
    }
    if let Some(pin) = tls_pin {
        props.insert("fp".to_owned(), pin.to_owned());
    }
    props
}

/// The bridge's advertiser, shared by its handle and its listener: whichever of them sees the
/// device name change moves the announcement ([`MdnsAdvertiser::follow`]).
pub(crate) type SharedMdns = Arc<Mutex<MdnsAdvertiser>>;

/// Announce under the label of `device_name` from now on, if mDNS is on.
pub(crate) fn follow(mdns: Option<&SharedMdns>, device_name: &str) {
    if let Some(mdns) = mdns {
        mdns.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .follow(device_name);
    }
}

pub struct MdnsAdvertiser {
    daemon: Option<ServiceDaemon>,
    fullname: Option<String>,
    /// The host label announced now ([`host_label`]), or the one that failed to register.
    label: String,
    port: u16,
    desktop_id: String,
    tls_pin: Option<String>,
}

impl MdnsAdvertiser {
    /// Announce the bridge on the LAN so a paired phone can keep reaching it as
    /// `<label>.local:<port>` when the desktop's address changes.
    ///
    /// The announcement is readable by everyone on the network, so it carries the least it
    /// can: the host label (the address a client has to type anyway), the protocol, and what
    /// a paired native client needs to recognise this desktop at a new address (see
    /// [`txt_properties`]). Not the device name as the user wrote it, and not the app version.
    pub fn start(device_name: &str, port: u16, desktop_id: &str, tls_pin: Option<&str>) -> Self {
        let mut advertiser = Self {
            daemon: None,
            fullname: None,
            label: host_label(device_name, desktop_id),
            port,
            desktop_id: desktop_id.to_owned(),
            tls_pin: tls_pin.map(str::to_owned),
        };
        match ServiceDaemon::new() {
            Ok(daemon) => {
                advertiser.daemon = Some(daemon);
                advertiser.register();
            }
            Err(_) => warn!("failed to initialize mDNS daemon; LAN broadcast disabled"),
        }
        advertiser
    }

    /// The host label announced now.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Announce the bridge under the label of `device_name` if that is not the one announced
    /// now (the device was renamed while the bridge runs): the old name is withdrawn, so
    /// `<old label>.local` stops answering, and the new one answers. Returns whether the label
    /// changed. Announces nothing after the advertiser was stopped.
    pub fn follow(&mut self, device_name: &str) -> bool {
        let label = host_label(device_name, &self.desktop_id);
        if label == self.label {
            return false;
        }
        if let (Some(daemon), Some(fullname)) = (&self.daemon, self.fullname.take()) {
            let _ = daemon.unregister(&fullname);
        }
        self.label = label;
        self.register();
        true
    }

    fn register(&mut self) {
        let Some(daemon) = &self.daemon else {
            return;
        };
        let host_name = format!("{}.local.", self.label);
        let props = txt_properties(&self.desktop_id, self.tls_pin.as_deref());
        match ServiceInfo::new(SERVICE_TYPE, &self.label, &host_name, (), self.port, props)
            .map(|s| s.enable_addr_auto())
        {
            Ok(info_svc) => {
                let fullname = info_svc.get_fullname().to_string();
                if let Err(err) = daemon.register(info_svc) {
                    warn!(%err, "failed to register mDNS service");
                    return;
                }
                // No name in the log: it is derived from the device name.
                debug!(
                    port = self.port,
                    "advertised Lightning LAN bridge over mDNS"
                );
                self.fullname = Some(fullname);
            }
            Err(err) => warn!(%err, "failed to construct mDNS ServiceInfo"),
        }
    }

    pub fn stop(mut self) {
        self.withdraw();
    }

    /// Stop announcing for good: unregister and shut the daemon down.
    pub(crate) fn withdraw(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            if let Some(fullname) = self.fullname.take() {
                let _ = daemon.unregister(&fullname);
            }
            let _ = daemon.shutdown();
        }
    }
}

impl Drop for MdnsAdvertiser {
    fn drop(&mut self) {
        self.withdraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_labels_are_plain_dns_labels() {
        let id = "3FA2b9c8d7e6f501";
        assert_eq!(
            host_label("Win11-Workstation", id),
            "win11-workstation-3fa2"
        );
        assert_eq!(host_label("Cico's MacBook Pro", id), "cicosmacbookpro-3fa2");
        assert_eq!(host_label("书房电脑", id), "lightning-3fa2");
        assert_eq!(host_label("", id), "lightning-3fa2");
        // No hyphen at either end, whatever the name reduces to.
        assert_eq!(host_label("张三-MacBook", id), "macbook-3fa2");
        assert_eq!(host_label("MacBook-张三", id), "macbook-3fa2");
        assert_eq!(host_label("---", id), "lightning-3fa2");
        assert_eq!(host_label("-x-", ""), "x");
        let long = format!("-{}", "a".repeat(80));
        let label = host_label(&long, id);
        assert!(label.len() <= 63 && !label.starts_with('-'), "{label}");
        for name in ["张三-MacBook", "-a-", &long, "a--b"] {
            let dns = format!("{}.local", host_label(name, id));
            assert!(
                rustls::pki_types::ServerName::try_from(dns.clone()).is_ok(),
                "{dns}"
            );
        }
        // Not the name the system announces for the machine, and not another install's.
        assert_ne!(host_label("Win11-Workstation", id), "win11-workstation");
        assert_ne!(
            host_label("Office PC", id),
            host_label("Office PC", "9c0d000000000000")
        );
        let long = host_label(&"a".repeat(100), id);
        assert_eq!(long.len(), 63);
        assert!(long.ends_with("-3fa2"));
        assert_eq!(host_label("Desk", ""), "desk");
    }

    #[test]
    fn the_record_carries_the_desktop_id_and_pin_and_nothing_personal() {
        let props = txt_properties("q1w2e3r4t5y6u7i8", Some("pin"));
        assert_eq!(props.len(), 3);
        assert_eq!(props["proto"], "lightning-bridge/1");
        assert_eq!(props["id"], "q1w2e3r4t5y6u7i8");
        assert_eq!(props["fp"], "pin");
        // Plain HTTP has no certificate to pin.
        assert!(!txt_properties("q1w2e3r4t5y6u7i8", None).contains_key("fp"));
    }

    #[test]
    fn a_rename_moves_the_announcement_to_the_new_label() {
        let id = "3FA2b9c8d7e6f501";
        let mut advertiser = MdnsAdvertiser::start("Desk", 47999, id, Some("pin"));
        assert_eq!(advertiser.label(), "desk-3fa2");
        // Names that reduce to the same label change nothing.
        assert!(!advertiser.follow("DESK"));
        assert!(advertiser.follow("Study"));
        assert_eq!(advertiser.label(), "study-3fa2");
        assert!(!advertiser.follow("Study"));
        advertiser.withdraw();
        // Stopped: nothing is announced any more, whatever the name.
        assert!(advertiser.follow("Den"));
        assert!(advertiser.fullname.is_none() && advertiser.daemon.is_none());
    }
}
