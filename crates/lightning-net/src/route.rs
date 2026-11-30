//! Which way a connection runs: over the local network, directly over the internet, or
//! through a relay ([`ChannelKind`]). What the route chip of a transfer shows and what
//! decides whether the clipboard may travel ("剪贴板只在同一局域网内同步").
//!
//! A direct path is judged on both of its ends. The remote address alone cannot tell a
//! peer in the same room from one behind a tunnel: with a TUN-mode proxy or VPN that takes
//! in local traffic, packets to `192.168.1.5` leave through the tunnel and come back from
//! the proxy program, yet the peer's address is the same. The local end shows it: the
//! socket then sends and receives on the tunnel interface's address (`198.18.0.1`,
//! `172.19.0.1/30`, `100.x/32`, ...), and the peer is not in that interface's subnet. So
//! when the local address of a path is known, the path is on the LAN only when the peer is
//! in a subnet of the interface that owns that address (any of its addresses: an interface
//! often has a DHCPv6 `/128` next to its SLAAC `/64`, and the socket may send from either).

use iroh::endpoint::{Connection, LocalTransportAddr, Path};
use iroh::TransportAddr;
use lightning_proto::ChannelKind;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The selected path of `conn` (or, before one is selected, the first one listed) and its
/// round-trip time: LAN, direct over the internet, or relay.
pub fn classify_connection(conn: &Connection) -> (ChannelKind, Option<u32>) {
    let paths = conn.paths();
    let path = paths
        .iter()
        .find(|p| p.is_selected())
        .or_else(|| paths.iter().next());
    let Some(path) = path else {
        return (ChannelKind::Unknown, None);
    };
    let rtt_ms = Some(path.rtt().as_millis().min(u32::MAX as u128) as u32);
    (path_kind(&path), rtt_ms)
}

/// Whether `conn` runs, right now, over a direct path on the local network: the only way the
/// clipboard may travel.
///
/// Stricter than [`classify_connection`] in one way: only the selected path counts, never
/// the first one listed while none is selected.
pub fn connection_on_lan(conn: &Connection) -> bool {
    let paths = conn.paths();
    paths
        .iter()
        .find(|p| p.is_selected())
        .is_some_and(|path| path_kind(&path) == ChannelKind::LanDirect)
}

fn path_kind(path: &Path<'_>) -> ChannelKind {
    match path.remote_addr() {
        TransportAddr::Relay(_) => ChannelKind::Relay,
        TransportAddr::Ip(remote) => {
            let local = match path.local_addr() {
                LocalTransportAddr::Ip(local) => *local,
                _ => None,
            };
            classify_direct(remote.ip(), local)
        }
        _ => ChannelKind::Unknown,
    }
}

/// A direct path from this machine's address `local` (when the socket knows it) to
/// `remote`: [`ChannelKind::LanDirect`] or [`ChannelKind::P2pDirect`]. Judged against this
/// machine's interfaces as they are now.
pub fn classify_direct(remote: IpAddr, local: Option<IpAddr>) -> ChannelKind {
    let mut interfaces = Interfaces::lock();
    let local = local
        .map(|ip| ip.to_canonical())
        .filter(|ip| !ip.is_unspecified());
    // An address picked up since the last look (Wi-Fi joined a moment ago): look again.
    if let Some(local) = local {
        if !local.is_loopback() && !interfaces.knows(local) {
            interfaces.refresh_if_older_than(Duration::from_secs(1));
        }
    }
    classify_direct_with(remote, local, interfaces.list())
}

/// [`classify_direct`] against the given interface addresses: each one's interface name,
/// address and prefix length.
pub(crate) fn classify_direct_with(
    remote: IpAddr,
    local: Option<IpAddr>,
    interfaces: &[OwnAddr],
) -> ChannelKind {
    let lan = |yes: bool| {
        if yes {
            ChannelKind::LanDirect
        } else {
            ChannelKind::P2pDirect
        }
    };
    let remote = remote.to_canonical();
    let local = local
        .map(|ip| ip.to_canonical())
        .filter(|ip| !ip.is_unspecified());
    if is_overlay(remote) || local.is_some_and(is_overlay) {
        return ChannelKind::P2pDirect;
    }
    if remote.is_loopback() {
        // This machine. Only ever reached from a loopback address.
        return lan(local.is_none_or(|ip| ip.is_loopback()));
    }
    if let Some(local) = local {
        if local.is_loopback() {
            return ChannelKind::P2pDirect;
        }
        if let Some((name, _, _)) = interfaces.iter().find(|(_, ip, _)| *ip == local) {
            // The interface the path runs on decides: the peer is in one of its subnets or
            // it is not. A tunnel interface's subnet holds no LAN peer.
            return lan(interfaces
                .iter()
                .filter(|(other, _, _)| other == name)
                .any(|(_, own, prefix)| same_subnet(*own, *prefix, remote)));
        }
    }
    // The socket did not say which address it used (old systems), or it is not one of the
    // interfaces read: judge by the peer's address alone.
    lan(is_local_range(remote)
        || interfaces
            .iter()
            .any(|(_, own, prefix)| same_subnet(*own, *prefix, remote)))
}

/// Address space that belongs to tunnels and overlays, not to the room the user is in:
/// 100.64.0.0/10 (RFC 6598 shared space: Tailscale, ZeroTier, carrier networks),
/// 198.18.0.0/15 (benchmarking space, the default of TUN-mode proxies: Clash, mihomo,
/// Surge, sing-box fake-IP) and Tailscale's IPv6 range fd7a:115c:a1e0::/48.
fn is_overlay(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            (a == 100 && (b & 0xc0) == 64) || (a == 198 && (b & 0xfe) == 18)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

/// Loopback, private and link-local IPv4, IPv6 unique-local and link-local.
fn is_local_range(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

fn same_subnet(own: IpAddr, prefix: u8, other: IpAddr) -> bool {
    match (own, other) {
        // A prefix this short is no LAN, whatever an interface claims.
        (IpAddr::V4(own), IpAddr::V4(other)) if (8..=32).contains(&prefix) => {
            let mask = u32::MAX << (32 - u32::from(prefix));
            u32::from(own) & mask == u32::from(other) & mask
        }
        (IpAddr::V6(own), IpAddr::V6(other)) if (32..=128).contains(&prefix) => {
            let mask = u128::MAX << (128 - u32::from(prefix));
            u128::from(own) & mask == u128::from(other) & mask
        }
        _ => false,
    }
}

/// One address of this machine: the name of its interface, the address, its prefix length.
pub(crate) type OwnAddr = (String, IpAddr, u8);

/// Each interface address, and when they were read.
type InterfaceList = Option<(Instant, Vec<OwnAddr>)>;

/// This machine's interface addresses (loopback left out), read at most every
/// [`Interfaces::FRESH_FOR`]: paths are classified several times a second.
struct Interfaces {
    guard: std::sync::MutexGuard<'static, InterfaceList>,
}

impl Interfaces {
    const FRESH_FOR: Duration = Duration::from_secs(30);

    fn lock() -> Self {
        static CACHE: Mutex<InterfaceList> = Mutex::new(None);
        let mut this = Self {
            guard: CACHE.lock().unwrap_or_else(PoisonError::into_inner),
        };
        this.refresh_if_older_than(Self::FRESH_FOR);
        this
    }

    fn refresh_if_older_than(&mut self, age: Duration) {
        if self
            .guard
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() < age)
        {
            return;
        }
        let list = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|interface| !interface.is_loopback())
            .map(|interface| match interface.addr {
                if_addrs::IfAddr::V4(v4) => (interface.name, IpAddr::V4(v4.ip), v4.prefixlen),
                if_addrs::IfAddr::V6(v6) => (interface.name, IpAddr::V6(v6.ip), v6.prefixlen),
            })
            .collect();
        *self.guard = Some((Instant::now(), list));
    }

    fn knows(&self, ip: IpAddr) -> bool {
        self.list().iter().any(|(_, own, _)| *own == ip)
    }

    fn list(&self) -> &[OwnAddr] {
        self.guard
            .as_ref()
            .map(|(_, list)| list.as_slice())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChannelKind::{LanDirect, P2pDirect};

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// A laptop on home Wi-Fi with a global IPv6 prefix, plus the interfaces the usual
    /// tunnels add.
    fn laptop() -> Vec<OwnAddr> {
        [
            ("en0", "192.168.1.10", 24),
            ("en0", "2001:db8:1:2::10", 64),
            ("en0", "fe80::10", 64),
            // A DHCPv6 address: a /128 of its own, next to the SLAAC /64.
            ("en0", "2001:db8:1:2::abcd", 128),
            ("utun4", "198.18.0.1", 16),      // Clash / mihomo TUN
            ("utun5", "172.19.0.1", 30),      // sing-box TUN
            ("utun5", "fe80::5", 64),         // a tunnel's own link-local address
            ("utun6", "100.101.102.103", 32), // Tailscale
            ("tun0", "10.8.0.2", 24),         // OpenVPN tun0
        ]
        .into_iter()
        .map(|(name, addr, prefix)| (name.to_owned(), ip(addr), prefix))
        .collect()
    }

    #[test]
    fn a_peer_in_the_subnet_of_the_interface_in_use_is_on_the_lan() {
        let ifs = laptop();
        let on =
            |remote: &str, local: &str| classify_direct_with(ip(remote), Some(ip(local)), &ifs);
        assert_eq!(on("192.168.1.20", "192.168.1.10"), LanDirect);
        assert_eq!(on("2001:db8:1:2::99", "2001:db8:1:2::10"), LanDirect);
        assert_eq!(on("fe80::99", "fe80::10"), LanDirect);
        // An IPv4 peer seen on a dual-stack socket.
        assert_eq!(on("::ffff:192.168.1.20", "::ffff:192.168.1.10"), LanDirect);
        // Sent from the interface's /128 address: its /64 still holds the peer.
        assert_eq!(on("2001:db8:1:2::99", "2001:db8:1:2::abcd"), LanDirect);
        // Same machine.
        assert_eq!(on("127.0.0.1", "127.0.0.1"), LanDirect);
        assert_eq!(on("::1", "::1"), LanDirect);
    }

    #[test]
    fn a_lan_peer_reached_through_a_tun_interface_is_not_on_the_lan() {
        let ifs = laptop();
        let on =
            |remote: &str, local: &str| classify_direct_with(ip(remote), Some(ip(local)), &ifs);
        // A TUN-mode proxy that takes in local traffic: the peer's address is a LAN one, but
        // the packets go through the tunnel (and the proxy program).
        assert_eq!(on("192.168.1.20", "198.18.0.1"), P2pDirect);
        assert_eq!(on("192.168.1.20", "172.19.0.1"), P2pDirect);
        assert_eq!(on("192.168.1.20", "10.8.0.2"), P2pDirect);
        // Another address of the tunnel interface does not make the LAN its own.
        assert_eq!(on("2001:db8:1:2::99", "fe80::5"), P2pDirect);
        // VPN overlays, whichever end shows it.
        assert_eq!(on("100.64.0.9", "100.101.102.103"), P2pDirect);
        assert_eq!(on("192.168.1.20", "100.101.102.103"), P2pDirect);
        assert_eq!(on("fd7a:115c:a1e0::5", "fd7a:115c:a1e0::6"), P2pDirect);
        // A peer in the tunnel's own subnet is a peer of the tunnel, not of the room.
        assert_eq!(on("198.18.0.2", "198.18.0.1"), P2pDirect);
        // Another private network routed to (a VPN's or the office's): direct, not the LAN.
        assert_eq!(on("10.0.5.5", "192.168.1.10"), P2pDirect);
        // The internet.
        assert_eq!(on("8.8.8.8", "192.168.1.10"), P2pDirect);
        assert_eq!(on("2001:4860::8888", "2001:db8:1:2::10"), P2pDirect);
        // A loopback socket reaches only this machine.
        assert_eq!(on("192.168.1.20", "127.0.0.1"), P2pDirect);
    }

    #[test]
    fn without_the_local_address_the_peer_address_decides() {
        let ifs = laptop();
        let on = |remote: &str| classify_direct_with(ip(remote), None, &ifs);
        for lan in [
            "127.0.0.1",
            "192.168.1.20",
            "10.0.0.5",
            "172.16.4.4",
            "169.254.10.10",
            "::1",
            "fe80::1",
            "fd12:3456::1",
            "::ffff:192.168.1.20",
            "2001:db8:1:2::99", // global, but in one of this machine's subnets
        ] {
            assert_eq!(on(lan), LanDirect, "{lan}");
        }
        for not in [
            "8.8.8.8",
            "100.64.0.1",     // carrier-grade NAT
            "100.109.120.90", // Tailscale
            "198.18.3.4",     // TUN fake-IP space
            "fd7a:115c:a1e0::1",
            "2001:4860::8888",
            "2001:db8:9::10",
            "::ffff:8.8.8.8",
        ] {
            assert_eq!(on(not), P2pDirect, "{not}");
        }
        // An unspecified local address says nothing.
        assert_eq!(
            classify_direct_with(ip("192.168.1.20"), Some(ip("0.0.0.0")), &ifs),
            LanDirect
        );
    }

    #[test]
    fn a_local_address_not_among_the_interfaces_falls_back_to_the_peer_address() {
        let ifs = laptop();
        assert_eq!(
            classify_direct_with(ip("192.168.7.7"), Some(ip("192.168.7.10")), &ifs),
            LanDirect
        );
        assert_eq!(
            classify_direct_with(ip("8.8.8.8"), Some(ip("192.168.7.10")), &ifs),
            P2pDirect
        );
        // ...but an overlay address is one whether listed or not.
        assert_eq!(
            classify_direct_with(ip("192.168.7.7"), Some(ip("198.18.0.1")), &[]),
            P2pDirect
        );
    }

    #[test]
    fn subnets_compare_within_one_family_and_never_the_world() {
        assert!(same_subnet(
            ip("2001:db8:1:2::10"),
            64,
            ip("2001:db8:1:2::99")
        ));
        assert!(!same_subnet(
            ip("2001:db8:1:2::10"),
            64,
            ip("2001:db8:1:3::99")
        ));
        assert!(same_subnet(ip("203.0.113.10"), 24, ip("203.0.113.77")));
        assert!(!same_subnet(ip("203.0.113.10"), 24, ip("203.0.114.77")));
        assert!(!same_subnet(
            ip("203.0.113.10"),
            24,
            ip("::ffff:203.0.113.77")
        ));
        assert!(!same_subnet(ip("203.0.113.10"), 0, ip("8.8.8.8")));
        assert!(!same_subnet(ip("10.0.0.1"), 7, ip("11.0.0.1")));
        assert!(!same_subnet(ip("2001:db8::1"), 0, ip("2001:4860::8888")));
    }

    #[test]
    fn the_machine_interfaces_classify_without_panicking() {
        // Whatever this machine has: loopback is the LAN, the internet is not.
        assert_eq!(
            classify_direct(ip("127.0.0.1"), Some(ip("127.0.0.1"))),
            LanDirect
        );
        assert_eq!(classify_direct(ip("8.8.8.8"), None), P2pDirect);
    }
}
