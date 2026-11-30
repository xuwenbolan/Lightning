//! Proxy apps in TUN mode (docs/proxy-and-routes.md §4, work package P4): Clash Meta /
//! mihomo, sing-box, Surge's enhanced mode and the like put a virtual interface in front of
//! the internet and often answer DNS with fake IPs from 198.18.0.0/15.
//!
//! Detection takes four cheap signals and needs two of them to agree (a VPN alone, which
//! also routes through a tunnel interface, gives one):
//! 1. internet traffic leaves through a tunnel interface (`utun*`, `tun*`, Wintun `Meta`,
//!    `sing-box`, ...): the source address the system picks for a public destination
//!    belongs to it;
//! 2. an interface has an address in 198.18.0.0/15;
//! 3. the system resolver answers a public name with a fake IP;
//! 4. a system DNS server is a fake IP, or an address of the tunnel interface.
//!
//! When a TUN is there, the local network is checked too: the route the system picks to
//! the local gateway (and to peers' last LAN addresses) must leave through a physical
//! interface, or the proxy app is capturing LAN traffic and nearby devices may not be found.
//! Lightning never changes the proxy app's configuration; Settings tells the user.

use crate::bypass::is_fake_ip;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

/// Name prefixes of the interfaces proxy apps and VPNs route through (lowercase).
const TUNNEL_PREFIXES: &[&str] = &["utun", "tun", "tap", "wg"];
/// Names of the proxy apps' own adapters (lowercase), as names or description prefixes.
const PROXY_APP_NAMES: &[&str] = &[
    "meta", "mihomo", "clash", "sing-box", "singbox", "wintun", "surge",
];
/// Words in a Windows adapter description that mean a tunnel driver (lowercase).
const TUNNEL_DESCRIPTIONS: &[&str] = &["wintun", "tap-windows", "tap adapter", "wireguard"];

/// A public address the egress check "connects" a UDP socket to. Nothing is sent: connecting
/// a UDP socket only asks the system which route and source address it would use.
const EGRESS_PROBE_V4: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
/// How long the fake-IP DNS probe may take.
const DNS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// The name the fake-IP probe resolves: the relay Lightning reaches anyway.
pub const FAKE_IP_PROBE_HOST: &str = "euc1-1.relay.n0.iroh.link";

/// What Settings shows about a proxy app in TUN mode. Serialized for the desktop app.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TunState {
    /// A proxy app in TUN mode carries this machine's internet traffic.
    pub detected: bool,
    /// The tunnel interface the traffic leaves through (`utun4`, `Meta`), when detected.
    pub interface: Option<String>,
    /// DNS answers come from the fake-IP range (198.18.0.0/15).
    pub fake_ip: bool,
    /// Traffic to the local network still leaves through a physical interface. `false`:
    /// the proxy app captures it (Settings shows how to make it bypass the LAN). `None`:
    /// not checked (no TUN, or no local network to check against).
    pub lan_bypassed: Option<bool>,
}

/// One network interface, as the checks need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NicInfo {
    /// The system's name (`en0`, `utun4`; on Windows the adapter's GUID).
    pub name: String,
    /// The name people see (Windows: `Meta`, `Wi-Fi`), when the system has one.
    pub friendly_name: Option<String>,
    /// The adapter's description (Windows: `Meta Tunnel`, `Wintun Userspace Tunnel`).
    pub description: Option<String>,
    /// The system classifies it as a tunnel or virtual point-to-point interface.
    pub tunnel_type: bool,
    pub up: bool,
    pub loopback: bool,
    /// Addresses with their prefix length.
    pub addrs: Vec<(IpAddr, u8)>,
    /// The gateway of this interface, when the system says.
    pub gateway: Option<IpAddr>,
    /// DNS servers of this interface (or the system's, on the default one).
    pub dns_servers: Vec<IpAddr>,
}

/// Whether `name` is a generic interface name (`utun4`, `Meta`, `sing-box`) rather than one
/// a person gave an adapter: what diagnostics may show.
pub fn is_generic_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.len() <= 24
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ')
        && TUNNEL_PREFIXES
            .iter()
            .chain(PROXY_APP_NAMES)
            .any(|p| lower.starts_with(p))
}

impl NicInfo {
    /// The name shown to the user.
    pub fn display_name(&self) -> &str {
        self.friendly_name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&self.name)
    }

    /// Looks like the interface of a proxy app in TUN mode or a VPN.
    pub fn is_tunnel(&self) -> bool {
        let starts = |name: &str| {
            let name = name.trim().to_ascii_lowercase();
            TUNNEL_PREFIXES
                .iter()
                .chain(PROXY_APP_NAMES)
                .any(|p| name.starts_with(p))
        };
        self.tunnel_type
            || starts(&self.name)
            || self.friendly_name.as_deref().is_some_and(starts)
            || self.description.as_deref().is_some_and(|d| {
                let d = d.to_ascii_lowercase();
                TUNNEL_DESCRIPTIONS.iter().any(|w| d.contains(w))
                    || PROXY_APP_NAMES.iter().any(|p| d.starts_with(p))
            })
    }

    fn has_addr(&self, ip: IpAddr) -> bool {
        self.addrs.iter().any(|(a, _)| *a == ip)
    }
}

/// What the checks found, before they are judged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TunObservation {
    pub nics: Vec<NicInfo>,
    /// The source address the system picks for traffic to the internet.
    pub egress: Option<IpAddr>,
    /// The system resolver answered a public name with a fake IP.
    pub fake_ip_dns: bool,
}

/// The signals that agreed, for diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
pub struct TunSignals {
    pub egress_through_tunnel: bool,
    pub fake_ip_address: bool,
    pub fake_ip_dns: bool,
    pub fake_ip_dns_server: bool,
}

impl TunSignals {
    fn count(self) -> usize {
        [
            self.egress_through_tunnel,
            self.fake_ip_address,
            self.fake_ip_dns,
            self.fake_ip_dns_server,
        ]
        .into_iter()
        .filter(|s| *s)
        .count()
    }
}

/// Judge the observation: is a proxy app in TUN mode there, and through which interface.
/// The local network check is separate ([`lan_bypassed`]). Pure.
pub fn evaluate(obs: &TunObservation) -> (TunState, TunSignals, Option<&NicInfo>) {
    let up: Vec<&NicInfo> = obs.nics.iter().filter(|n| n.up && !n.loopback).collect();
    let egress_nic = obs
        .egress
        .and_then(|ip| up.iter().copied().find(|n| n.has_addr(ip)));
    let egress_tunnel = egress_nic.filter(|n| n.is_tunnel());
    let fake_nic = up
        .iter()
        .copied()
        .find(|n| n.addrs.iter().any(|(a, _)| is_fake_ip(*a)));
    let tunnel = egress_tunnel.or(fake_nic);
    let signals = TunSignals {
        egress_through_tunnel: egress_tunnel.is_some(),
        fake_ip_address: fake_nic.is_some() || obs.egress.is_some_and(is_fake_ip),
        fake_ip_dns: obs.fake_ip_dns,
        fake_ip_dns_server: up
            .iter()
            .flat_map(|n| n.dns_servers.iter())
            .any(|dns| is_fake_ip(*dns) || tunnel.is_some_and(|t| t.has_addr(*dns))),
    };
    let detected = signals.count() >= 2;
    let state = TunState {
        detected,
        interface: detected
            .then(|| tunnel.map(|n| n.display_name().to_owned()))
            .flatten(),
        fake_ip: detected && obs.fake_ip_dns,
        lan_bypassed: None,
    };
    (state, signals, detected.then_some(tunnel).flatten())
}

/// The addresses to check the local network route against: the gateway (or the first host)
/// of each private IPv4 network on a physical interface, then `extra` (peers' last LAN
/// addresses). Pure.
pub fn lan_targets(nics: &[NicInfo], extra: &[IpAddr]) -> Vec<IpAddr> {
    let mut targets = Vec::new();
    for nic in nics
        .iter()
        .filter(|n| n.up && !n.loopback && !n.is_tunnel())
    {
        for (addr, prefix) in &nic.addrs {
            let IpAddr::V4(v4) = addr else { continue };
            if !v4.is_private() || !(8..=30).contains(prefix) {
                continue;
            }
            let mask = u32::MAX << (32 - u32::from(*prefix));
            let network = u32::from(*v4) & mask;
            let in_net = |ip: Ipv4Addr| u32::from(ip) & mask == network;
            let target = match nic.gateway {
                Some(IpAddr::V4(gw)) if in_net(gw) && gw != *v4 => gw,
                _ => {
                    let first = Ipv4Addr::from(network + 1);
                    if first == *v4 {
                        Ipv4Addr::from(network + 2)
                    } else {
                        first
                    }
                }
            };
            targets.push(IpAddr::V4(target));
        }
    }
    for ip in extra {
        if crate::bypass::is_local_ip(*ip)
            && !ip.is_loopback()
            && !is_fake_ip(*ip)
            && !ip.is_unspecified()
            && !ip.is_multicast()
        {
            targets.push(*ip);
        }
    }
    targets.sort();
    targets.dedup();
    targets
}

/// Whether traffic to the local network leaves through a physical interface: for each
/// target, the source address `source_for` says the system picks. Captured when that
/// address is the tunnel's (or a fake IP). `None` when no target could be judged. Pure.
pub fn lan_bypassed(
    nics: &[NicInfo],
    tunnel: Option<&NicInfo>,
    targets: &[IpAddr],
    source_for: impl Fn(IpAddr) -> Option<IpAddr>,
) -> Option<bool> {
    let mut judged = false;
    for target in targets {
        let Some(source) = source_for(*target) else {
            continue;
        };
        let via_tunnel = is_fake_ip(source)
            || tunnel.is_some_and(|t| t.has_addr(source))
            || nics.iter().any(|n| n.is_tunnel() && n.has_addr(source));
        if via_tunnel {
            return Some(false);
        }
        if nics.iter().any(|n| !n.is_tunnel() && n.has_addr(source)) {
            judged = true;
        }
    }
    judged.then_some(true)
}

/// The source address the system would use for traffic to `target`. Nothing is sent.
pub fn source_address_for(target: IpAddr) -> Option<IpAddr> {
    let bind: SocketAddr = match target {
        IpAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        IpAddr::V6(_) => (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = UdpSocket::bind(bind).ok()?;
    socket.connect((target, 9)).ok()?;
    let local = socket.local_addr().ok()?.ip();
    (!local.is_unspecified()).then_some(local)
}

/// The machine's interfaces now. Blocking, quick.
pub fn read_interfaces() -> Vec<NicInfo> {
    netdev::get_interfaces()
        .into_iter()
        .map(|iface| {
            let tunnel_type = matches!(
                iface.if_type,
                netdev::interface::types::InterfaceType::Tunnel
                    | netdev::interface::types::InterfaceType::ProprietaryVirtual
            ) || iface.is_tun();
            let mut addrs: Vec<(IpAddr, u8)> = iface
                .ipv4
                .iter()
                .map(|net| (IpAddr::V4(net.addr()), net.prefix_len()))
                .collect();
            addrs.extend(
                iface
                    .ipv6
                    .iter()
                    .map(|net| (IpAddr::V6(net.addr()), net.prefix_len())),
            );
            let gateway = iface.gateway.as_ref().and_then(|gw| {
                gw.ipv4
                    .first()
                    .map(|ip| IpAddr::V4(*ip))
                    .or_else(|| gw.ipv6.first().map(|ip| IpAddr::V6(*ip)))
            });
            NicInfo {
                up: iface.is_up(),
                loopback: iface.is_loopback(),
                name: iface.name,
                friendly_name: iface.friendly_name,
                description: iface.description,
                tunnel_type,
                addrs,
                gateway,
                dns_servers: iface.dns_servers,
            }
        })
        .collect()
}

/// Whether the system resolver answers `host` with a fake IP. `false` when it cannot
/// resolve it (offline): no signal.
pub async fn resolves_to_fake_ip(host: &str) -> bool {
    let lookup = tokio::net::lookup_host((host, 443));
    match tokio::time::timeout(DNS_PROBE_TIMEOUT, lookup).await {
        Ok(Ok(addrs)) => addrs.into_iter().any(|a| is_fake_ip(a.ip())),
        _ => false,
    }
}

/// A fingerprint of the network the machine is on: the interface internet traffic leaves
/// through and the gateways of the physical interfaces (never shown, never sent). 0 when
/// nothing is known. Pure.
pub fn interfaces_fingerprint(obs: &TunObservation) -> u64 {
    use std::hash::{Hash, Hasher};
    let up: Vec<&NicInfo> = obs.nics.iter().filter(|n| n.up && !n.loopback).collect();
    let egress = obs
        .egress
        .and_then(|ip| up.iter().find(|n| n.has_addr(ip)))
        .map(|n| n.name.clone());
    let mut gateways: Vec<(String, IpAddr)> = up
        .iter()
        .filter(|n| !n.is_tunnel())
        .filter_map(|n| n.gateway.map(|gw| (n.name.clone(), gw)))
        .collect();
    gateways.sort();
    if egress.is_none() && gateways.is_empty() {
        return 0;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    egress.hash(&mut hasher);
    gateways.hash(&mut hasher);
    hasher.finish().max(1)
}

/// Run every check now: interfaces, the egress route, the fake-IP DNS probe and, when a TUN
/// is there, the local network route (to the gateways and to `lan_peers`). Also gives the
/// [`interfaces_fingerprint`].
pub async fn detect(lan_peers: &[IpAddr]) -> (TunState, TunSignals, u64) {
    let fake_ip_dns = resolves_to_fake_ip(FAKE_IP_PROBE_HOST).await;
    let lan_peers = lan_peers.to_vec();
    let checked = tokio::task::spawn_blocking(move || {
        let obs = TunObservation {
            nics: read_interfaces(),
            egress: source_address_for(IpAddr::V4(EGRESS_PROBE_V4)),
            fake_ip_dns,
        };
        let (mut state, signals, tunnel) = evaluate(&obs);
        if state.detected {
            let targets = lan_targets(&obs.nics, &lan_peers);
            state.lan_bypassed = lan_bypassed(&obs.nics, tunnel, &targets, source_address_for);
        }
        (state, signals, interfaces_fingerprint(&obs))
    })
    .await;
    checked.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nic(name: &str, addrs: &[(&str, u8)]) -> NicInfo {
        NicInfo {
            name: name.into(),
            friendly_name: None,
            description: None,
            tunnel_type: false,
            up: true,
            loopback: false,
            addrs: addrs
                .iter()
                .map(|(a, p)| (a.parse().unwrap(), *p))
                .collect(),
            gateway: None,
            dns_servers: Vec::new(),
        }
    }

    fn ip(raw: &str) -> IpAddr {
        raw.parse().unwrap()
    }

    #[test]
    fn clash_tun_on_macos_with_fake_ip() {
        let mut wifi = nic("en0", &[("192.168.1.20", 24)]);
        wifi.gateway = Some(ip("192.168.1.1"));
        let obs = TunObservation {
            nics: vec![wifi, nic("utun4", &[("198.18.0.1", 16)])],
            egress: Some(ip("198.18.0.1")),
            fake_ip_dns: true,
        };
        let (state, signals, tunnel) = evaluate(&obs);
        assert!(state.detected);
        assert_eq!(state.interface.as_deref(), Some("utun4"));
        assert!(state.fake_ip);
        assert_eq!(signals.count(), 3);
        assert_eq!(tunnel.unwrap().name, "utun4");
    }

    #[test]
    fn mihomo_on_windows_by_friendly_name_without_fake_ip() {
        let mut meta = nic(
            "{6A9C1E2B-0000-4000-8000-000000000001}",
            &[("172.19.0.1", 30)],
        );
        meta.friendly_name = Some("Meta".into());
        meta.description = Some("Meta Tunnel".into());
        meta.dns_servers = vec![ip("172.19.0.2")];
        let mut tunnel_dns = meta.clone();
        tunnel_dns.dns_servers = vec![ip("172.19.0.1")];
        let mut ethernet = nic("{GUID-ETH}", &[("10.0.0.5", 24)]);
        ethernet.friendly_name = Some("Ethernet".into());
        // Egress through the tunnel plus its own address as DNS server: two signals.
        let obs = TunObservation {
            nics: vec![ethernet.clone(), tunnel_dns],
            egress: Some(ip("172.19.0.1")),
            fake_ip_dns: false,
        };
        let (state, signals, _) = evaluate(&obs);
        assert!(signals.egress_through_tunnel && signals.fake_ip_dns_server);
        assert!(state.detected);
        assert_eq!(state.interface.as_deref(), Some("Meta"));
        assert!(!state.fake_ip);
        // Only one signal (a VPN looks like this): not a TUN proxy.
        let obs = TunObservation {
            nics: vec![ethernet, meta],
            egress: Some(ip("172.19.0.1")),
            fake_ip_dns: false,
        };
        let (state, signals, _) = evaluate(&obs);
        assert_eq!(signals.count(), 1);
        assert_eq!(state, TunState::default());
    }

    #[test]
    fn a_plain_network_and_an_idle_utun_are_not_a_tun() {
        let obs = TunObservation {
            nics: vec![
                nic("en0", &[("192.168.1.20", 24)]),
                nic("utun0", &[("fe80::1", 64)]),
            ],
            egress: Some(ip("192.168.1.20")),
            fake_ip_dns: false,
        };
        let (state, signals, _) = evaluate(&obs);
        assert_eq!(signals.count(), 0);
        assert!(!state.detected);
        assert_eq!(state.interface, None);
    }

    #[test]
    fn description_identifies_a_wintun_adapter() {
        let mut n = nic("{GUID}", &[]);
        n.description = Some("Wintun Userspace Tunnel".into());
        assert!(n.is_tunnel());
        let mut n = nic("{GUID}", &[]);
        n.description = Some("Intel(R) Wi-Fi 6 AX201".into());
        n.friendly_name = Some("Wi-Fi".into());
        assert!(!n.is_tunnel());
        assert!(nic("sing-box", &[]).is_tunnel());
    }

    #[test]
    fn lan_targets_are_gateways_or_first_hosts_of_private_networks() {
        let mut wifi = nic("en0", &[("192.168.1.20", 24), ("2001:db8::2", 64)]);
        wifi.gateway = Some(ip("192.168.1.254"));
        let lan = nic("en1", &[("10.0.0.1", 8)]);
        let public = nic("en2", &[("203.0.113.5", 24)]);
        let tun = nic("utun4", &[("198.18.0.1", 16)]);
        let targets = lan_targets(
            &[wifi, lan, public, tun],
            &[ip("192.168.1.30"), ip("8.8.8.8"), ip("198.18.0.7")],
        );
        assert_eq!(
            targets,
            vec![ip("10.0.0.2"), ip("192.168.1.30"), ip("192.168.1.254")]
        );
    }

    #[test]
    fn the_lan_check_follows_the_source_address_the_system_picks() {
        let wifi = nic("en0", &[("192.168.1.20", 24)]);
        let tun = nic("utun4", &[("198.18.0.1", 16)]);
        let nics = vec![wifi, tun.clone()];
        let targets = [ip("192.168.1.1")];
        assert_eq!(
            lan_bypassed(&nics, Some(&tun), &targets, |_| Some(ip("192.168.1.20"))),
            Some(true)
        );
        assert_eq!(
            lan_bypassed(&nics, Some(&tun), &targets, |_| Some(ip("198.18.0.1"))),
            Some(false)
        );
        assert_eq!(lan_bypassed(&nics, Some(&tun), &targets, |_| None), None);
        assert_eq!(lan_bypassed(&nics, Some(&tun), &[], |_| None), None);
    }

    #[test]
    fn the_source_address_check_sends_nothing_and_finds_loopback() {
        assert_eq!(source_address_for(ip("127.0.0.1")), Some(ip("127.0.0.1")));
    }

    #[test]
    fn the_network_fingerprint_follows_egress_and_gateways() {
        let mut wifi = nic("en0", &[("192.168.1.20", 24)]);
        wifi.gateway = Some(ip("192.168.1.1"));
        let home = TunObservation {
            nics: vec![wifi.clone()],
            egress: Some(ip("192.168.1.20")),
            fake_ip_dns: false,
        };
        let mut office_wifi = wifi;
        office_wifi.gateway = Some(ip("192.168.1.254"));
        let office = TunObservation {
            nics: vec![office_wifi],
            ..home.clone()
        };
        let a = interfaces_fingerprint(&home);
        assert_ne!(a, 0);
        assert_eq!(a, interfaces_fingerprint(&home.clone()));
        assert_ne!(a, interfaces_fingerprint(&office));
        assert_eq!(interfaces_fingerprint(&TunObservation::default()), 0);
    }
}
