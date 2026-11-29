use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::collections::HashMap;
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
    let mut label: String = device_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect::<String>()
        .to_lowercase();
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
        return label;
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

pub struct MdnsAdvertiser {
    daemon: Option<ServiceDaemon>,
    fullname: Option<String>,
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
        let Ok(daemon) = ServiceDaemon::new() else {
            warn!("failed to initialize mDNS daemon; LAN broadcast disabled");
            return Self {
                daemon: None,
                fullname: None,
            };
        };

        let label = host_label(device_name, desktop_id);
        let host_name = format!("{label}.local.");
        let props = txt_properties(desktop_id, tls_pin);

        match ServiceInfo::new(SERVICE_TYPE, &label, &host_name, (), port, props)
            .map(|s| s.enable_addr_auto())
        {
            Ok(info_svc) => {
                let fullname = info_svc.get_fullname().to_string();
                if let Err(err) = daemon.register(info_svc) {
                    warn!(%err, "failed to register mDNS service");
                    return Self {
                        daemon: Some(daemon),
                        fullname: None,
                    };
                }
                // No name in the log: it is derived from the device name.
                debug!(port, "advertised Lightning LAN bridge over mDNS");
                Self {
                    daemon: Some(daemon),
                    fullname: Some(fullname),
                }
            }
            Err(err) => {
                warn!(%err, "failed to construct mDNS ServiceInfo");
                Self {
                    daemon: Some(daemon),
                    fullname: None,
                }
            }
        }
    }

    pub fn stop(mut self) {
        self.withdraw();
    }

    fn withdraw(&mut self) {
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
}
