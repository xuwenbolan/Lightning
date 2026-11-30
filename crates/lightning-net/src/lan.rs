//! Finding peers on the local network without asking anyone on the internet.
//!
//! iroh 1.5 has no local discovery of its own: the production preset looks peers up through
//! n0's DNS and pkarr servers and meets them on n0's relays. Two paired desktops on one Wi-Fi
//! without internet access (or behind a network that blocks those servers) would never find
//! each other, and every first contact would start on a relay.
//!
//! So each node announces itself over mDNS (`_lightning-p2p._udp.local.`: its node id and
//! the UDP ports iroh listens on) and listens for the others' announcements. What it hears
//! goes into the node's address hints, which iroh consults next to its other lookups when it
//! dials a node by id. A hint is only that: the connection is still authenticated by the
//! node id in the handshake, so a wrong or forged announcement costs a failed attempt on one
//! address, never a connection to the wrong peer.
//!
//! What this makes visible on the local network: that a Lightning node runs on this machine,
//! its node id and its ports. The node id is no secret (it is in every link this node hands
//! out) and is not enough to fetch anything.

use iroh::{address_lookup::MemoryLookup, Endpoint, EndpointAddr, EndpointId};
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use tracing::{debug, warn};

const SERVICE_TYPE: &str = "_lightning-p2p._udp.local.";
const KEY_ID: &str = "id";
const KEY_V6_PORT: &str = "p6";
const KEY_VERSION: &str = "v";
/// Peers whose announcements are kept at once. Anyone on the network can announce, so what
/// is kept from them is bounded: the peers heard from longest ago are forgotten first.
const MAX_LAN_PEERS: usize = 256;
/// Addresses taken from one announcement. A machine has a handful of interfaces.
const MAX_ADDRS_PER_PEER: usize = 16;

/// The announcement and the listener, for as long as the node runs.
pub(crate) struct LanDiscovery {
    daemon: ServiceDaemon,
    fullname: String,
    listener: tokio::task::JoinHandle<()>,
}

impl LanDiscovery {
    /// Announce `endpoint` and feed what is heard from others into `hints`, a lookup of its
    /// own that holds nothing else (each announcement replaces the peer's entry in it). `None`
    /// when the network does not allow it (no multicast, no interface); the node works
    /// without.
    pub(crate) fn start(endpoint: &Endpoint, hints: MemoryLookup) -> Option<Self> {
        let own_id = endpoint.id();
        let sockets = endpoint.bound_sockets();
        let v4_port = sockets.iter().find(|s| s.is_ipv4()).map(SocketAddr::port);
        let v6_port = sockets.iter().find(|s| s.is_ipv6()).map(SocketAddr::port);
        let port = v4_port.or(v6_port)?;

        let daemon = match ServiceDaemon::new() {
            Ok(daemon) => daemon,
            Err(err) => {
                debug!(%err, "no mDNS on this network; peers are found through the relay only");
                return None;
            }
        };
        let label = format!("lightning-{}", own_id.fmt_short());
        let mut properties = HashMap::from([
            (KEY_ID.to_owned(), own_id.to_string()),
            (KEY_VERSION.to_owned(), "1".to_owned()),
        ]);
        if let Some(v6) = v6_port {
            properties.insert(KEY_V6_PORT.to_owned(), v6.to_string());
        }
        let announcement = ServiceInfo::new(
            SERVICE_TYPE,
            &label,
            &format!("{label}.local."),
            (),
            port,
            properties,
        )
        .map(ServiceInfo::enable_addr_auto);
        let fullname = match announcement.and_then(|info| {
            let fullname = info.get_fullname().to_owned();
            daemon.register(info).map(|()| fullname)
        }) {
            Ok(fullname) => fullname,
            Err(err) => {
                warn!(%err, "could not announce this node on the local network");
                let _ = daemon.shutdown();
                return None;
            }
        };
        let events = match daemon.browse(SERVICE_TYPE) {
            Ok(events) => events,
            Err(err) => {
                warn!(%err, "could not look for peers on the local network");
                let _ = daemon.unregister(&fullname);
                let _ = daemon.shutdown();
                return None;
            }
        };
        let listener = tokio::spawn(async move {
            let mut heard = HeardPeers::new(hints);
            while let Ok(event) = events.recv_async().await {
                if let ServiceEvent::ServiceResolved(info) = event {
                    if let Some(addr) = announced_addr(&info, own_id) {
                        debug!(peer = %addr.id.fmt_short(), "found a peer on the local network");
                        heard.heard(addr);
                    }
                }
            }
        });
        Some(Self {
            daemon,
            fullname,
            listener,
        })
    }

    pub(crate) fn stop(&self) {
        self.listener.abort();
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

/// What was heard on the local network, as address hints: the latest announcement of each
/// peer (a peer that moved to another address does not leave its old ones behind), for at
/// most [`MAX_LAN_PEERS`] peers.
struct HeardPeers {
    hints: MemoryLookup,
    /// Oldest first.
    order: VecDeque<EndpointId>,
}

impl HeardPeers {
    fn new(hints: MemoryLookup) -> Self {
        Self {
            hints,
            order: VecDeque::new(),
        }
    }

    fn heard(&mut self, addr: EndpointAddr) {
        let id = addr.id;
        self.hints.set_endpoint_info(addr);
        if let Some(at) = self.order.iter().position(|known| *known == id) {
            self.order.remove(at);
        }
        self.order.push_back(id);
        while self.order.len() > MAX_LAN_PEERS {
            if let Some(oldest) = self.order.pop_front() {
                self.hints.remove_endpoint_info(oldest);
            }
        }
    }
}

/// The address another node announced, if the announcement is one of ours and not our own.
fn announced_addr(info: &ResolvedService, own_id: EndpointId) -> Option<EndpointAddr> {
    let id: EndpointId = info.get_property_val_str(KEY_ID)?.parse().ok()?;
    if id == own_id {
        return None;
    }
    let v4_port = info.get_port();
    let v6_port = info
        .get_property_val_str(KEY_V6_PORT)
        .and_then(|p| p.parse::<u16>().ok());
    let mut addr = EndpointAddr::new(id);
    for ip in info
        .get_addresses()
        .iter()
        .map(|ip| ip.to_ip_addr())
        .take(MAX_ADDRS_PER_PEER)
    {
        let socket = match ip {
            IpAddr::V4(_) => SocketAddr::new(ip, v4_port),
            // A link-local address is useless without the interface it belongs to, which an
            // announcement does not say.
            IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80 => continue,
            IpAddr::V6(_) => match v6_port {
                Some(port) => SocketAddr::new(ip, port),
                None => continue,
            },
        };
        addr = addr.with_ip_addr(socket);
    }
    let usable = addr.ip_addrs().next().is_some();
    usable.then_some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    fn announcement(id: &str, addresses: &str, v6_port: Option<&str>) -> ResolvedService {
        let mut properties = HashMap::from([(KEY_ID.to_owned(), id.to_owned())]);
        if let Some(port) = v6_port {
            properties.insert(KEY_V6_PORT.to_owned(), port.to_owned());
        }
        ServiceInfo::new(
            SERVICE_TYPE,
            "lightning-test",
            "lightning-test.local.",
            addresses,
            41000,
            properties,
        )
        .unwrap()
        .as_resolved_service()
    }

    #[test]
    fn an_announcement_becomes_the_peers_lan_addresses() {
        let own = SecretKey::generate().public();
        let peer = SecretKey::generate().public();

        let info = announcement(
            &peer.to_string(),
            "192.168.1.20,fd00::20,fe80::20",
            Some("41001"),
        );
        let addr = announced_addr(&info, own).unwrap();
        assert_eq!(addr.id, peer);
        let mut found: Vec<String> = addr.ip_addrs().map(|a| a.to_string()).collect();
        found.sort();
        assert_eq!(found, ["192.168.1.20:41000", "[fd00::20]:41001"]);

        // Without the IPv6 port only the IPv4 address is usable.
        let info = announcement(&peer.to_string(), "192.168.1.20,fd00::20", None);
        assert_eq!(announced_addr(&info, own).unwrap().ip_addrs().count(), 1);

        // Our own announcement, someone else's service, nothing usable.
        assert!(
            announced_addr(&announcement(&own.to_string(), "192.168.1.2", None), own).is_none()
        );
        assert!(announced_addr(&announcement("not an id", "192.168.1.2", None), own).is_none());
        assert!(announced_addr(&announcement(&peer.to_string(), "fe80::1", None), own).is_none());
    }

    #[test]
    fn what_is_heard_is_the_latest_and_bounded() {
        let hints = MemoryLookup::new();
        let mut heard = HeardPeers::new(hints.clone());
        let peer = SecretKey::generate().public();
        let at = |ip: &str| -> SocketAddr { format!("{ip}:41000").parse().unwrap() };
        heard.heard(EndpointAddr::new(peer).with_ip_addr(at("192.168.1.20")));
        heard.heard(EndpointAddr::new(peer).with_ip_addr(at("192.168.1.21")));
        let known: Vec<_> = hints
            .get_endpoint_info(peer)
            .unwrap()
            .into_endpoint_addr()
            .ip_addrs()
            .copied()
            .collect();
        assert_eq!(known, [at("192.168.1.21")], "the old address is not kept");

        // Announcements from ever new ids do not pile up.
        for _ in 0..MAX_LAN_PEERS + 10 {
            let other = SecretKey::generate().public();
            heard.heard(EndpointAddr::new(other).with_ip_addr(at("192.168.1.30")));
        }
        assert_eq!(heard.order.len(), MAX_LAN_PEERS);
        assert!(
            hints.get_endpoint_info(peer).is_none(),
            "the oldest went first"
        );
        let newest = *heard.order.back().unwrap();
        assert!(hints.get_endpoint_info(newest).is_some());
    }
}
