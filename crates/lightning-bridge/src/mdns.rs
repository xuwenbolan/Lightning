use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::collections::HashMap;
use tracing::{info, warn};

pub const SERVICE_TYPE: &str = "_lightning._tcp.local.";

pub struct MdnsAdvertiser {
    daemon: Option<ServiceDaemon>,
    fullname: Option<String>,
}

impl MdnsAdvertiser {
    /// Advertise the LAN Bridge over mDNS so iOS Shortcuts and peers can reach `<host>.local:<port>`.
    pub fn start(instance_name: &str, port: u16, version: &str) -> Self {
        let Ok(daemon) = ServiceDaemon::new() else {
            warn!("failed to initialize mDNS daemon; LAN broadcast disabled");
            return Self {
                daemon: None,
                fullname: None,
            };
        };

        let host_label: String = instance_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        let host_label = if host_label.is_empty() {
            "lightning".to_string()
        } else {
            host_label.to_lowercase()
        };
        let host_name = format!("{host_label}.local.");

        let mut props = HashMap::new();
        props.insert("device".to_string(), instance_name.to_string());
        props.insert("version".to_string(), version.to_string());
        props.insert("proto".to_string(), "lightning-bridge/1".to_string());

        match ServiceInfo::new(SERVICE_TYPE, instance_name, &host_name, (), port, props)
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
                info!(%fullname, port, "advertised Lightning LAN bridge over mDNS");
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
        if let (Some(daemon), Some(fullname)) = (self.daemon.take(), self.fullname.take()) {
            let _ = daemon.unregister(&fullname);
            let _ = daemon.shutdown();
        }
    }
}

impl Drop for MdnsAdvertiser {
    fn drop(&mut self) {
        if let (Some(daemon), Some(fullname)) = (self.daemon.take(), self.fullname.take()) {
            let _ = daemon.unregister(&fullname);
            let _ = daemon.shutdown();
        }
    }
}
