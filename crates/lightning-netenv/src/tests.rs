//! The factory and the relay tunnel against the in-process test proxy, and the audit that
//! every HTTP client in the workspace comes from the factory.

use crate::testing::TestProxy;
use crate::*;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A server that answers every request with `200 ok` and closes.
async fn ok_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = crate::http1::read_head(&mut stream, Duration::from_secs(5)).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });
    addr
}

/// A server that sends back whatever it gets.
async fn echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = stream.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    addr
}

fn manual(proxy: &str) -> ProxySettings {
    ProxySettings {
        mode: ProxyMode::Manual,
        manual: Some(ProxyEndpoint::parse(proxy).unwrap()),
        ..ProxySettings::automatic()
    }
}

#[tokio::test]
async fn clients_go_through_the_proxy_except_to_the_local_network() {
    let proxy = TestProxy::start().await;
    let server = ok_server().await;
    proxy.map_host(&format!("updates.example.test:{}", server.port()), server);
    let env = NetEnv::with_settings(manual(&proxy.url()));
    let client = env.http_client(Purpose::Updater).build().unwrap();

    let remote = format!("http://updates.example.test:{}/latest.json", server.port());
    let body = client
        .get(&remote)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
    let seen = proxy.requests_for("updates.example.test");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].method, "GET");

    // This machine (and the LAN) never: the proxy sees nothing.
    proxy.forget_requests();
    let local = format!("http://127.0.0.1:{}/", server.port());
    assert_eq!(client.get(&local).send().await.unwrap().status(), 200);
    assert!(proxy.requests().is_empty(), "{:?}", proxy.requests());

    // The plan is read per request: switching the proxy off takes effect for this client.
    env.set_settings(ProxySettings::off());
    proxy.forget_requests();
    let err = client.get(&remote).send().await;
    assert!(err.is_err(), "the name only resolves through the proxy");
    assert!(proxy.requests().is_empty());
}

#[tokio::test]
async fn https_destinations_are_tunnelled() {
    let proxy = TestProxy::start().await;
    // Nothing listens behind the name: what matters is that the client asked the proxy.
    proxy.set_black_hole(true);
    let env = NetEnv::with_settings(manual(&proxy.url()));
    let client = env.http_client(Purpose::Telemetry).build().unwrap();
    let _ = client.get("https://telemetry.example.test/v1").send().await;
    let seen = proxy.requests_for("telemetry.example.test");
    assert_eq!(seen.len(), 1);
    assert_eq!(
        (seen[0].method.as_str(), seen[0].target.as_str()),
        ("CONNECT", "telemetry.example.test:443")
    );
}

#[tokio::test]
async fn openlist_credentials_never_cross_a_remote_proxy_in_clear_text() {
    let env = NetEnv::with_settings(manual("http://proxy.example.test:3128"));
    let client = env.http_client(Purpose::OpenList).build().unwrap();
    let url = url::Url::parse("http://openlist.example.test/dav").unwrap();
    assert!(env.check_credentials(Purpose::OpenList, &url).is_err());
    // Even without the check, the request cannot leave: it is sent nowhere.
    let sent = tokio::time::timeout(
        Duration::from_secs(10),
        client
            .get(url.clone())
            .basic_auth("user", Some("secret"))
            .send(),
    )
    .await
    .expect("fails fast");
    assert!(sent.is_err());
}

async fn connect_through(tunnel: &RelayTunnel, target: &str, auth: bool) -> (TcpStream, String) {
    let mut stream = TcpStream::connect(tunnel.local_addr()).await.unwrap();
    let url = tunnel.proxy_url();
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if auth {
        use base64::Engine as _;
        let token = format!("{}:{}", url.username(), url.password().unwrap());
        request.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            base64::engine::general_purpose::STANDARD.encode(token)
        ));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let head = crate::http1::read_head(&mut stream, Duration::from_secs(10))
        .await
        .unwrap();
    (stream, head.first_line)
}

async fn echo(stream: &mut TcpStream, data: &[u8]) -> Vec<u8> {
    stream.write_all(data).await.unwrap();
    let mut back = vec![0u8; data.len()];
    tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut back))
        .await
        .unwrap()
        .unwrap();
    back
}

#[tokio::test]
async fn the_relay_tunnel_follows_the_relay_route_and_reconnects_on_change() {
    let proxy = TestProxy::start().await;
    let relay = echo_server().await;
    proxy.map_host("relay.example.test:443", relay);
    let env = NetEnv::with_settings(manual(&proxy.url()));
    let tunnel = RelayTunnel::start(env.clone()).await.unwrap();

    // Without the tunnel's credentials: refused, nothing forwarded.
    let (_, line) = connect_through(&tunnel, "relay.example.test:443", false).await;
    assert!(line.contains("407"), "{line}");
    assert!(proxy.requests().is_empty());

    // Through the proxy.
    let (mut stream, line) = connect_through(&tunnel, "relay.example.test:443", true).await;
    assert!(line.contains("200"), "{line}");
    assert_eq!(echo(&mut stream, b"relay bytes").await, b"relay bytes");
    assert_eq!(proxy.requests_for("relay.example.test").len(), 1);
    assert_eq!(
        tunnel
            .counters()
            .proxied
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    // A route change closes the tunnels opened along the old route.
    env.set_settings(ProxySettings::off());
    let mut buf = [0u8; 1];
    let closed = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buf)).await;
    assert!(matches!(closed, Ok(Ok(0)) | Ok(Err(_))), "{closed:?}");

    // The local network goes direct whatever the route.
    env.set_settings(manual(&proxy.url()));
    proxy.forget_requests();
    let (mut stream, line) = connect_through(&tunnel, &relay.to_string(), true).await;
    assert!(line.contains("200"), "{line}");
    assert_eq!(echo(&mut stream, b"lan").await, b"lan");
    assert!(proxy.requests().is_empty());
}

#[tokio::test]
async fn a_change_for_one_destination_closes_only_its_tunnels() {
    let proxy = TestProxy::start().await;
    let relay = echo_server().await;
    proxy.map_host("relay.corp.test:443", relay);
    proxy.map_host("other.example.test:443", relay);
    let env = NetEnv::with_settings(manual(&proxy.url()));
    let tunnel = RelayTunnel::start(env.clone()).await.unwrap();
    let (mut own, line) = connect_through(&tunnel, "relay.corp.test:443", true).await;
    assert!(line.contains("200"), "{line}");
    let (mut other, line) = connect_through(&tunnel, "other.example.test:443", true).await;
    assert!(line.contains("200"), "{line}");
    assert_eq!(echo(&mut own, b"a").await, b"a");

    // The custom relay goes direct from now on; the relay route in general does not change.
    let mut settings = manual(&proxy.url());
    settings.no_proxy = BypassList::from_entries(&["corp.test"]);
    let before = env.relay_route(None);
    env.set_settings(settings);
    assert_eq!(env.relay_route(None), before);

    let mut buf = [0u8; 1];
    let closed = tokio::time::timeout(Duration::from_secs(10), own.read(&mut buf)).await;
    assert!(matches!(closed, Ok(Ok(0)) | Ok(Err(_))), "{closed:?}");
    // The tunnel whose route stayed the same carries on.
    assert_eq!(echo(&mut other, b"still here").await, b"still here");
}

#[tokio::test]
async fn a_proxy_the_tunnel_cannot_use_is_reported() {
    let proxy = TestProxy::start().await;
    proxy.require_auth("alice", "right");
    let env = NetEnv::with_settings(manual(&format!("http://alice:wrong@{}", proxy.addr)));
    let tunnel = RelayTunnel::start(env.clone()).await.unwrap();
    let (_, line) = connect_through(&tunnel, "relay.example.test:443", true).await;
    assert!(line.contains("502"), "{line}");
    assert_eq!(
        env.status().proxy.error_code.as_deref(),
        Some("proxy_refused")
    );

    // Nothing listens on this port any more.
    let gone = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap()
    };
    env.set_settings(manual(&format!("http://{gone}")));
    let (_, line) = connect_through(&tunnel, "relay.example.test:443", true).await;
    assert!(line.contains("502"), "{line}");
    assert_eq!(
        env.status().proxy.error_code.as_deref(),
        Some("proxy_unreachable")
    );
}

/// Every `reqwest` client outside this crate must come from [`NetEnv::http_client`]. Test
/// code (files under `tests`, `tests.rs`, `*_tests.rs`, `testing.rs`, and what follows a
/// file's `#[cfg(test)]` module) may build its own.
fn system_proxy(proxy: &str) -> SystemProxySnapshot {
    let ep = ProxyEndpoint::parse(proxy).unwrap();
    SystemProxySnapshot {
        source: Some(ProxySource::MacScDynamicStore),
        http: Some(ep.clone()),
        https: Some(ep),
        ..SystemProxySnapshot::none()
    }
}

/// A port nothing listens on.
async fn dead_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn a_failed_system_proxy_falls_back_to_direct_for_the_next_connection() {
    let env = NetEnv::with_settings(ProxySettings {
        probe: false,
        ..ProxySettings::automatic()
    });
    let dead = dead_port().await;
    env.set_system_snapshot(Some(system_proxy(&format!("http://127.0.0.1:{dead}"))));
    let url = url::Url::parse("https://files.fallback-test.example/").unwrap();
    assert_eq!(
        env.route(Purpose::OpenList, &url).reason,
        RouteReason::System
    );

    // The real client's connector reports the failed connection through the proxy (which
    // also proves the destination is read from reqwest's connector request).
    let client = env.http_client(Purpose::OpenList).build().unwrap();
    assert!(client.get(url.clone()).send().await.is_err());
    let next = env.route(Purpose::OpenList, &url);
    assert_eq!(
        (next.kind, next.reason),
        (RouteKind::Direct, RouteReason::Fallback)
    );
    let report = env.diagnostics().choices;
    assert_eq!(report.len(), 1);
    assert!(report[0].proxy_failed_recently);
    // Measuring a link host sends it nothing: only its proxy is tried.
    let other = url::Url::parse("https://other.fallback-test.example/").unwrap();
    assert!(env.measure(Purpose::CloudDownload, &other).await.is_proxy());
    assert_eq!(env.diagnostics().choices.len(), 1);

    // A host from a share link falls back too, but is never probed.
    let link = url::Url::parse("https://someone.fallback-test.example/d/f").unwrap();
    let downloads = env.http_client(Purpose::CloudDownload).build().unwrap();
    assert!(downloads.get(link.clone()).send().await.is_err());
    assert_eq!(
        env.route(Purpose::CloudDownload, &link).reason,
        RouteReason::Fallback
    );

    // `system` mode follows the system strictly: no fallback.
    let mut strict = env.settings();
    strict.mode = ProxyMode::System;
    env.set_settings(strict);
    assert!(env.route(Purpose::OpenList, &url).is_proxy());
}

#[tokio::test]
async fn background_probes_measure_both_routes() {
    let proxy = TestProxy::start().await;
    let server = ok_server().await;
    let host = format!("probe-target.example.test:{}", server.port());
    proxy.map_host(&host, server);
    let env = NetEnv::with_settings(ProxySettings::automatic());
    env.set_system_snapshot(Some(system_proxy(&proxy.url())));
    let url = url::Url::parse(&format!("http://{host}/dav")).unwrap();
    // Direct cannot resolve the name, the proxy can: measured, the proxy stays.
    let decision = env.measure(Purpose::OpenList, &url).await;
    assert!(decision.is_proxy(), "{decision:?}");
    assert!(proxy
        .requests_for("probe-target.example.test")
        .iter()
        .any(|r| r.target.ends_with("/")));
    let report = env.diagnostics().choices;
    assert_eq!(report[0].kind, "openlist");
    assert!(report[0].proxy_score.unwrap() > 0.0);
    assert_eq!(report[0].direct_score, Some(0.0));
}

#[tokio::test]
async fn a_pac_answer_is_waited_for_before_the_first_connection() {
    let proxy = TestProxy::start().await;
    let server = ok_server().await;
    let host = format!("pac-target.example.test:{}", server.port());
    proxy.map_host(&host, server);
    let env = NetEnv::with_settings(ProxySettings {
        mode: ProxyMode::System,
        ..ProxySettings::automatic()
    });
    let answer = ProxyEndpoint::parse(&proxy.url()).unwrap();
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = asked.clone();
    env.set_pac_evaluator(std::sync::Arc::new(move |_, url: &url::Url| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(100));
        // The script is asked about the origin only, never the path.
        if url.path() != "/" || url.query().is_some() {
            return Err(PacError(format!("asked about {url}")));
        }
        if url.host_str() == Some("pac-target.example.test") {
            Ok(vec![PacEntry::Proxy(answer.clone())])
        } else {
            Ok(vec![PacEntry::Direct])
        }
    }));
    env.set_system_snapshot(Some(SystemProxySnapshot {
        source: Some(ProxySource::WinInet),
        pac: Some(PacSource::Url("http://127.0.0.1:1/proxy.pac".into())),
        ..SystemProxySnapshot::none()
    }));
    assert!(env.status().proxy.pac_detected);
    let client = env.http_client(Purpose::Updater).build().unwrap();
    let body = client
        .get(format!("http://{host}/latest.json?channel=stable"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
    assert_eq!(proxy.requests_for("pac-target.example.test").len(), 1);
    let url = url::Url::parse(&format!("http://{host}/other")).unwrap();
    assert_eq!(env.route(Purpose::Updater, &url).reason, RouteReason::Pac);
    // One evaluation per host, cached.
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn under_a_tun_auto_mode_sends_nothing_to_the_system_proxy() {
    let proxy = TestProxy::start().await;
    let env = NetEnv::with_settings(ProxySettings::automatic());
    env.set_system_snapshot(Some(system_proxy(&proxy.url())));
    env.set_tun_state(TunState {
        detected: true,
        interface: Some("utun4".into()),
        fake_ip: true,
        lan_bypassed: Some(false),
    });
    let client = env.http_client(Purpose::Updater).build().unwrap();
    let _ = client
        .get("http://tun-target.example.test/latest.json")
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    assert!(proxy.requests().is_empty());
    let status = env.status();
    assert_eq!(status.proxy.reason, RouteReason::Tun);
    assert_eq!(status.relay.reason, RelayReason::Tun);
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(
        json["tun"],
        serde_json::json!({"detected": true, "interface": "utun4", "fake_ip": true, "lan_bypassed": false})
    );
}

#[tokio::test]
async fn a_proxy_only_rule_without_a_proxy_sends_nothing() {
    let env = NetEnv::with_settings(ProxySettings {
        rules: vec![RouteRule::parse("host:private.example.test", RuleMode::ProxyOnly).unwrap()],
        ..ProxySettings::automatic()
    });
    let server = ok_server().await;
    let url = url::Url::parse(&format!(
        "http://dav.private.example.test:{}/",
        server.port()
    ))
    .unwrap();
    assert_eq!(env.route(Purpose::OpenList, &url).kind, RouteKind::Blocked);
    let client = env.http_client(Purpose::CloudDownload).build().unwrap();
    assert!(client.get(url).send().await.is_err());
}

#[tokio::test]
async fn a_proxy_only_rule_waits_for_the_pac_answer_instead_of_blocking() {
    let proxy = TestProxy::start().await;
    let server = ok_server().await;
    let host = format!("dav.only.example.test:{}", server.port());
    proxy.map_host(&host, server);
    let env = NetEnv::with_settings(ProxySettings {
        rules: vec![RouteRule::parse("host:only.example.test", RuleMode::ProxyOnly).unwrap()],
        probe: false,
        ..ProxySettings::automatic()
    });
    let answer = ProxyEndpoint::parse(&proxy.url()).unwrap();
    env.set_pac_evaluator(std::sync::Arc::new(move |_, _: &url::Url| {
        std::thread::sleep(Duration::from_millis(150));
        Ok(vec![PacEntry::Proxy(answer.clone())])
    }));
    env.set_system_snapshot(Some(SystemProxySnapshot {
        source: Some(ProxySource::WinInet),
        pac: Some(PacSource::Wpad),
        ..SystemProxySnapshot::none()
    }));
    let client = env.http_client(Purpose::OpenList).build().unwrap();
    let body = client
        .get(format!("http://{host}/dav"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
    assert_eq!(proxy.requests_for("dav.only.example.test").len(), 1);
}

#[tokio::test]
async fn the_relay_tunnel_tries_direct_when_the_measured_proxy_fails() {
    let env = NetEnv::with_settings(ProxySettings {
        probe: false,
        ..ProxySettings::automatic()
    });
    let dead = dead_port().await;
    env.set_system_snapshot(Some(system_proxy(&format!("http://127.0.0.1:{dead}"))));
    let tunnel = RelayTunnel::start(env.clone()).await.unwrap();
    let (_stream, answer) = connect_through(&tunnel, "relay.fallback-test.example:443", true).await;
    // Neither works here (the name resolves nowhere), but both were tried, the proxy first.
    assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
    let counters = tunnel.counters();
    assert_eq!(
        counters.proxied.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        counters.direct.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    // Both failed just now: back to the plan's answer until one works.
    let relay = url::Url::parse("https://relay.fallback-test.example/").unwrap();
    assert_eq!(env.relay_route(Some(&relay)).reason, RelayReason::Proxy);
    let report = env.diagnostics().choices;
    assert!(report[0].proxy_failed_recently && report[0].direct_failed_recently);
}

#[test]
fn every_http_client_comes_from_the_factory() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let scanned = rust_files(crates);
    assert!(scanned.len() > 50, "the workspace sources were not found");
    let mut offenders = Vec::new();
    for file in scanned {
        let path = file.to_string_lossy().replace('\\', "/");
        if path.contains("/crates/lightning-netenv/")
            || path.contains("/tests/")
            || path.ends_with("tests.rs")
            || path.ends_with("/testing.rs")
            || path.contains("/target/")
        {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        let production = text
            .split("#[cfg(test)]\nmod tests")
            .next()
            .unwrap_or_default();
        for needle in [
            "Client::builder(",
            "Client::new(",
            "ClientBuilder::new(",
            ".no_proxy()",
            "Proxy::all(",
            "Proxy::http(",
            "Proxy::https(",
            "Proxy::custom(",
        ] {
            if production.contains(needle) {
                offenders.push(format!("{path}: {needle}"));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "HTTP clients built outside the factory: {offenders:#?}"
    );
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            out.extend(rust_files(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}
