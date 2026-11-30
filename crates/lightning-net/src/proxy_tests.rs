//! The endpoint behind a proxy: the relay connection goes through the in-process CONNECT
//! proxy (via the relay tunnel), follows a route change without a restart, and traffic
//! between nodes on the local network never touches the proxy.

use crate::control::NoopControlDelegate;
use crate::node::{DiscoveryConfig, P2pNode, PeerAddr, StoreConfig};
use crate::DataAccessAuthorizer;
use iroh::SecretKey;
use lightning_netenv::testing::TestProxy;
use lightning_netenv::{NetEnv, ProxyEndpoint, ProxyMode, ProxySettings};
use lightning_proto::ChannelKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

/// A relay that only resolves through the test proxy (which answers it with an error):
/// whatever reaches for it is seen there.
const RELAY_HOST: &str = "relay.proxy-test.example";

fn through(proxy: &TestProxy) -> ProxySettings {
    ProxySettings {
        mode: ProxyMode::Manual,
        manual: Some(ProxyEndpoint::parse(&proxy.url()).unwrap()),
        ..ProxySettings::automatic()
    }
}

async fn node(net: &NetEnv) -> P2pNode {
    P2pNode::start(
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::Production {
            relays: crate::RelayChoice::Custom {
                relays: vec![crate::RelaySpec::new(format!("https://{RELAY_HOST}"))],
                with_defaults: false,
            },
            lan_discovery: false,
            net: Some(net.clone()),
        },
        Arc::new(NoopControlDelegate),
        DataAccessAuthorizer::new(),
    )
    .await
    .expect("start node")
}

/// Where `node` listens, as an address on this machine.
fn loopback_addr(node: &P2pNode) -> SocketAddr {
    let port = node
        .endpoint()
        .bound_sockets()
        .into_iter()
        .find(SocketAddr::is_ipv4)
        .expect("an IPv4 socket")
        .port();
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn relay_traffic_goes_through_the_proxy_and_lan_traffic_does_not() {
    let proxy = TestProxy::start().await;
    // Nothing behind the proxy works: only what does not need it can succeed.
    proxy.set_black_hole(true);
    let net = NetEnv::with_settings(through(&proxy));
    let a = node(&net).await;
    let b = node(&net).await;

    wait_for("the relay connection through the proxy", || {
        proxy
            .requests_for(RELAY_HOST)
            .iter()
            .any(|r| r.method == "CONNECT" && r.target == format!("{RELAY_HOST}:443"))
    })
    .await;
    let counters = a.relay_tunnel_counters().expect("a relay tunnel");
    assert_eq!(counters.direct.load(Ordering::Relaxed), 0);

    // Two nodes on this machine reach each other directly although the proxy carries
    // nothing; the proxy never hears of their addresses.
    assert!(b.remember_address(
        &a.node_id(),
        &PeerAddr {
            relay_url: None,
            direct: vec![loopback_addr(&a)],
        },
    ));
    let (channel, _) = b
        .ping_node(&a.node_id(), Duration::from_secs(20))
        .await
        .expect("a direct path on this machine");
    assert_ne!(channel, ChannelKind::Relay);
    let local =
        |host: &str| host == "127.0.0.1" || host.starts_with("192.168.") || host.starts_with("10.");
    assert!(
        !proxy.requests().iter().any(|r| local(&r.host)),
        "{:?}",
        proxy.requests()
    );

    // Proxy off: the endpoint reconnects to its relay without it, at once and without a
    // restart; the proxy hears nothing more.
    net.set_settings(ProxySettings::off());
    wait_for("the relay tunnel to go direct", || {
        counters.direct.load(Ordering::Relaxed) > 0
    })
    .await;
    proxy.forget_requests();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        proxy.requests_for(RELAY_HOST).is_empty(),
        "{:?}",
        proxy.requests()
    );

    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
}

#[tokio::test]
async fn without_direct_paths_the_endpoint_is_relay_only() {
    let net = NetEnv::with_settings(ProxySettings {
        p2p_direct: false,
        ..ProxySettings::off()
    });
    let node = node(&net).await;
    assert!(
        node.endpoint().bound_sockets().is_empty(),
        "{:?}",
        node.endpoint().bound_sockets()
    );
    assert_eq!(node.endpoint_addr().ip_addrs().count(), 0);
    node.shutdown().await.unwrap();
}
