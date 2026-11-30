//! The endpoint's side of the network environment (docs/proxy-and-routes.md §6, P3):
//!
//! - iroh's HTTP(S) traffic (the relay connection, its HTTPS probes, pkarr) goes through a
//!   [`RelayTunnel`] on loopback, which forwards it directly or through the proxy the
//!   service's [`NetEnv`] names for the relay, and follows changes without a restart;
//! - `network.proxy.p2p_direct = false` makes the endpoint relay-only;
//! - addresses in 198.18.0.0/15 (the fake IPs of proxy apps in TUN mode) are never
//!   published, put into tickets or remembered for a peer.
//!
//! QUIC over direct UDP paths never goes through a proxy, and nothing here changes who may
//! fetch what: data still flows only after the control-channel authorization and a lease.

use crate::error::NetError;
use crate::node::{P2pNode, PeerAddr};
use iroh::address_lookup::AddrFilter;
use iroh::endpoint::Builder;
use iroh::{EndpointAddr, TransportAddr};
use lightning_netenv::{is_fake_ip, NetEnv, RelayTunnel, TunnelCounters};
use std::borrow::Cow;

/// What the endpoint was built with, kept for as long as it runs.
pub(crate) struct EndpointProxy {
    tunnel: Option<RelayTunnel>,
}

impl EndpointProxy {
    pub(crate) fn none() -> Self {
        Self { tunnel: None }
    }
}

/// Apply the network environment to an endpoint about to be built: the relay tunnel as its
/// proxy, relay-only when direct paths are off, and the fake-IP filter. Without `net` only
/// the filter applies (and iroh's traffic goes direct, as before).
pub(crate) async fn apply(
    mut builder: Builder,
    net: Option<&NetEnv>,
) -> Result<(Builder, EndpointProxy), NetError> {
    builder = builder.addr_filter(without_fake_ips_filter());
    let Some(net) = net else {
        return Ok((builder, EndpointProxy::none()));
    };
    let tunnel = RelayTunnel::start(net.clone())
        .await
        .map_err(|err| NetError::Iroh(format!("could not start the relay tunnel: {err}")))?;
    builder = builder.proxy_url(tunnel.proxy_url());
    if !net.settings().p2p_direct {
        builder = builder.clear_ip_transports();
    }
    Ok((
        builder,
        EndpointProxy {
            tunnel: Some(tunnel),
        },
    ))
}

/// Publishes every address but the fake IPs.
fn without_fake_ips_filter() -> AddrFilter {
    AddrFilter::new(|addrs| {
        if addrs.iter().any(is_fake) {
            Cow::Owned(addrs.iter().filter(|a| !is_fake(a)).cloned().collect())
        } else {
            Cow::Borrowed(addrs)
        }
    })
}

fn is_fake(addr: &TransportAddr) -> bool {
    matches!(addr, TransportAddr::Ip(socket) if is_fake_ip(socket.ip()))
}

/// `addr` without its fake-IP addresses.
pub(crate) fn without_fake_ips(addr: EndpointAddr) -> EndpointAddr {
    if !addr.ip_addrs().any(|ip| is_fake_ip(ip.ip())) {
        return addr;
    }
    let mut clean = EndpointAddr::new(addr.id);
    for relay in addr.relay_urls() {
        clean = clean.with_relay_url(relay.clone());
    }
    for ip in addr.ip_addrs().filter(|ip| !is_fake_ip(ip.ip())) {
        clean = clean.with_ip_addr(*ip);
    }
    clean
}

/// `addr` without its fake-IP addresses.
pub(crate) fn peer_addr_without_fake_ips(addr: &PeerAddr) -> PeerAddr {
    PeerAddr {
        relay_url: addr.relay_url.clone(),
        direct: addr
            .direct
            .iter()
            .copied()
            .filter(|socket| !is_fake_ip(socket.ip()))
            .collect(),
    }
}

impl P2pNode {
    /// The relay this node is connected to, or would use: for the connection test.
    pub fn home_relay_url(&self) -> Option<String> {
        self.endpoint()
            .addr()
            .relay_urls()
            .next()
            .map(|url| url.to_string())
    }

    /// What the relay tunnel has forwarded, by route. `None` for a node without one
    /// (loopback nodes, nodes started without a network environment).
    pub fn relay_tunnel_counters(&self) -> Option<&TunnelCounters> {
        self.endpoint_proxy
            .tunnel
            .as_ref()
            .map(RelayTunnel::counters)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;
    use std::net::SocketAddr;

    #[test]
    fn fake_ips_are_never_published_or_handed_out() {
        let id = SecretKey::generate().public();
        let fake: SocketAddr = "198.18.0.5:4000".parse().unwrap();
        let real: SocketAddr = "192.168.1.5:4000".parse().unwrap();
        let addr = EndpointAddr::new(id).with_ip_addr(fake).with_ip_addr(real);
        let clean = without_fake_ips(addr);
        assert_eq!(clean.ip_addrs().copied().collect::<Vec<_>>(), vec![real]);

        let filter = without_fake_ips_filter();
        let addrs = vec![TransportAddr::Ip(fake), TransportAddr::Ip(real)];
        assert_eq!(
            filter.apply(&addrs).as_ref(),
            &vec![TransportAddr::Ip(real)]
        );

        let peer = PeerAddr {
            relay_url: None,
            direct: vec![fake, real],
        };
        assert_eq!(peer_addr_without_fake_ips(&peer).direct, vec![real]);
    }
}
