//! The relay tunnel: a proxy on this machine's loopback that iroh's HTTP(S) traffic (the
//! relay connection, its HTTPS probes, pkarr) is configured to use, and that forwards it
//! either directly or through the proxy the plan names for the relay, as decided per
//! connection.
//!
//! iroh takes a proxy only when its endpoint is built (`Builder::proxy_url`); changing it
//! would mean rebuilding the endpoint, the router and every open connection. With the
//! tunnel, the endpoint is given this fixed local address once, and a change of the relay
//! route takes effect at once: the tunnels open through the old route are closed, iroh's
//! relay client reconnects, and the new connection takes the new route. The node keeps its
//! identity, its connections to peers over direct paths and everything in its store.
//!
//! What goes through it: only `CONNECT host:port` (the relay, HTTPS probes, pkarr) and
//! plain-HTTP requests in absolute form (the captive-portal check), from this machine, with
//! the tunnel's own credentials, which only the endpoint knows. Peer traffic over direct
//! UDP paths never comes near it. The P2P security model is untouched: through the tunnel
//! travel the same TLS / QUIC bytes as without it.

use crate::bypass::is_never_proxied_host;
use crate::endpoint::{ProxyEndpoint, ProxyScheme};
use crate::handle::{NetEnv, ProxyFailure};
use crate::http1::{authority, read_head, split_authority, write_head, write_status, Head};
use crate::plan::{Purpose, RelayReason};
use base64::Engine as _;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use url::Url;

/// How long the endpoint may take to send its request.
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// How long reaching the destination or the proxy (and its answer) may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The user name in the tunnel's credentials.
const TUNNEL_USER: &str = "lightning";
/// The pause after a failed `accept` (out of file descriptors, say).
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Connections forwarded, by the route chosen for them, and how many of them failed. For
/// diagnostics and tests.
#[derive(Debug, Default)]
pub struct TunnelCounters {
    pub direct: AtomicU64,
    pub proxied: AtomicU64,
    pub failed: AtomicU64,
    /// Requests without the tunnel's credentials.
    pub refused: AtomicU64,
}

struct Shared {
    env: NetEnv,
    /// `Basic base64(lightning:token)`.
    expected_auth: String,
    counters: TunnelCounters,
}

/// A running relay tunnel. It stops, and closes everything it forwards, when dropped.
pub struct RelayTunnel {
    url: Url,
    addr: SocketAddr,
    shared: Arc<Shared>,
    shutdown: CancellationToken,
}

impl std::fmt::Debug for RelayTunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayTunnel")
            .field("addr", &self.addr)
            .finish()
    }
}

impl Drop for RelayTunnel {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl RelayTunnel {
    /// Listen on a free loopback port and forward as `env`'s relay route says.
    pub async fn start(env: NetEnv) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let token = random_token()?;
        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{TUNNEL_USER}:{token}"))
        );
        let url = Url::parse(&format!("http://{TUNNEL_USER}:{token}@{addr}"))
            .map_err(|err| io::Error::other(err.to_string()))?;
        let shared = Arc::new(Shared {
            env,
            expected_auth,
            counters: TunnelCounters::default(),
        });
        let shutdown = CancellationToken::new();
        tokio::spawn(accept_loop(listener, shared.clone(), shutdown.clone()));
        Ok(Self {
            url,
            addr,
            shared,
            shutdown,
        })
    }

    /// The proxy address to give iroh (`Builder::proxy_url`). It holds the tunnel's
    /// credentials: never log it.
    pub fn proxy_url(&self) -> Url {
        self.url.clone()
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn counters(&self) -> &TunnelCounters {
        &self.shared.counters
    }
}

/// 128 random bits, hex. The token only keeps other programs on this computer from using
/// the tunnel as an open proxy; it protects no data.
fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("no randomness for the relay tunnel"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The URL of a destination of the tunnel, as the plan sees it.
fn target_url(host: &str, port: u16, tls_target: bool) -> Option<Url> {
    let scheme = if tls_target { "https" } else { "http" };
    Url::parse(&format!("{scheme}://{}/", authority(host, port))).ok()
}

/// How a destination of the tunnel is reached now: directly (`upstream: None`), through a
/// proxy, or not at all (a `proxy_only` rule without a proxy that can tunnel).
struct Upstream {
    blocked: bool,
    upstream: Option<ProxyEndpoint>,
    /// What to report the outcome against (a measured choice), if anything.
    choice: Option<(crate::select::DestKey, crate::select::Candidate)>,
}

/// The relay route a destination of the tunnel takes now. Waits (briefly) for its PAC
/// answer where a PAC script decides.
async fn upstream_for(env: &NetEnv, host: &str, port: u16, tls_target: bool) -> Upstream {
    let direct = Upstream {
        blocked: false,
        upstream: None,
        choice: None,
    };
    if is_never_proxied_host(host) {
        return direct;
    }
    let Some(url) = target_url(host, port, tls_target) else {
        return direct;
    };
    env.prepare_pac(Purpose::Relay, &url).await;
    let (relay, choice) = env.relay_decide(Some(&url));
    Upstream {
        blocked: relay.reason == RelayReason::Blocked,
        upstream: relay.proxy,
        choice,
    }
}

/// Whether a connection to `host:port` through `upstream` may stay open.
fn still_allowed(
    env: &NetEnv,
    host: &str,
    port: u16,
    tls_target: bool,
    upstream: Option<&ProxyEndpoint>,
) -> bool {
    if is_never_proxied_host(host) {
        return upstream.is_none();
    }
    match target_url(host, port, tls_target) {
        Some(url) => env.relay_route_allowed(&url, upstream),
        None => upstream.is_none(),
    }
}

async fn accept_loop(listener: TcpListener, shared: Arc<Shared>, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            accepted = listener.accept() => {
                let (stream, peer) = match accepted {
                    Ok(accepted) => accepted,
                    Err(err) => {
                        // Out of file descriptors and the like: wait instead of spinning.
                        debug!(%err, "the relay tunnel could not accept a connection");
                        tokio::time::sleep(ACCEPT_BACKOFF).await;
                        continue;
                    }
                };
                if !peer.ip().is_loopback() {
                    continue;
                }
                let shared = shared.clone();
                let cancel = shutdown.child_token();
                tokio::spawn(async move {
                    tokio::select! {
                        () = cancel.cancelled() => {}
                        result = serve(stream, &shared) => {
                            if let Err(err) = result {
                                debug!(%err, "relay tunnel connection ended");
                            }
                        }
                    }
                });
            }
        }
    }
}

/// The bytes after a head that must go on to the other side, then a stream.
type BoxedIo = Box<dyn Io>;
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

async fn serve(mut client: TcpStream, shared: &Shared) -> io::Result<()> {
    let head = read_head(&mut client, HEAD_TIMEOUT).await?;
    let authorized = head
        .header("proxy-authorization")
        .is_some_and(|value| constant_time_eq(value.as_bytes(), shared.expected_auth.as_bytes()));
    if !authorized {
        shared.counters.refused.fetch_add(1, Ordering::Relaxed);
        return write_status(
            &mut client,
            407,
            "Proxy Authentication Required",
            &[("Proxy-Authenticate", "Basic realm=\"lightning\"")],
        )
        .await;
    }
    let Some((method, target, _)) = head.request_line() else {
        return write_status(&mut client, 400, "Bad Request", &[]).await;
    };
    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = split_authority(target) else {
            return write_status(&mut client, 400, "Bad Request", &[]).await;
        };
        // Subscribed before the route is decided, so that no change is missed.
        let changes = shared.env.subscribe();
        let mut route = upstream_for(&shared.env, &host, port, true).await;
        if route.blocked {
            shared.counters.failed.fetch_add(1, Ordering::Relaxed);
            debug!("a proxy-only rule applies to the relay and no proxy can carry it");
            return write_status(&mut client, 502, "Bad Gateway", &[]).await;
        }
        count(shared, route.upstream.is_some());
        let started = Instant::now();
        let mut opened = open_tunnel(&shared.env, route.upstream.as_ref(), &host, port).await;
        shared
            .env
            .observe_relay(&route.choice, opened.is_ok(), started.elapsed());
        if opened.is_err() && route.choice.is_some() {
            // A measured choice falls back at once: the failure just noted rules this route
            // out for a while, so the decision now names the other one (if it may).
            let retry = upstream_for(&shared.env, &host, port, true).await;
            if !retry.blocked && retry.upstream != route.upstream {
                debug!(
                    via_proxy = retry.upstream.is_some(),
                    "the relay route failed; trying the other"
                );
                count(shared, retry.upstream.is_some());
                let started = Instant::now();
                opened = open_tunnel(&shared.env, retry.upstream.as_ref(), &host, port).await;
                shared
                    .env
                    .observe_relay(&retry.choice, opened.is_ok(), started.elapsed());
                route = retry;
            }
        }
        let upstream = route.upstream;
        match opened {
            Ok((mut server, early)) => {
                write_head(&mut client, "HTTP/1.1 200 Connection Established", &[]).await?;
                if !early.is_empty() {
                    client.write_all(&early).await?;
                }
                if !head.rest.is_empty() {
                    server.write_all(&head.rest).await?;
                }
                let route = Route {
                    host: &host,
                    port,
                    tls_target: true,
                    upstream,
                };
                splice_while_routed(client, server, shared, changes, route).await
            }
            Err(err) => {
                shared.counters.failed.fetch_add(1, Ordering::Relaxed);
                debug!(%err, "the relay tunnel could not reach its destination");
                write_status(&mut client, 502, "Bad Gateway", &[]).await
            }
        }
    } else {
        forward_plain(client, head, shared).await
    }
}

fn count(shared: &Shared, proxied: bool) {
    let counter = if proxied {
        &shared.counters.proxied
    } else {
        &shared.counters.direct
    };
    counter.fetch_add(1, Ordering::Relaxed);
}

/// A plain-HTTP request in absolute form (`GET http://host/path`): sent on directly in
/// origin form, or to the upstream proxy as it came, without the tunnel's credentials and
/// for this one request only.
async fn forward_plain(mut client: TcpStream, head: Head, shared: &Shared) -> io::Result<()> {
    let Some((method, target, version)) = head.request_line() else {
        return write_status(&mut client, 400, "Bad Request", &[]).await;
    };
    let Some(url) = Url::parse(target).ok().filter(|u| u.scheme() == "http") else {
        return write_status(&mut client, 400, "Bad Request", &[]).await;
    };
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return write_status(&mut client, 400, "Bad Request", &[]).await;
    };
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let changes = shared.env.subscribe();
    let route = upstream_for(&shared.env, &host, port, false).await;
    if route.blocked {
        shared.counters.failed.fetch_add(1, Ordering::Relaxed);
        return write_status(&mut client, 502, "Bad Gateway", &[]).await;
    }
    let upstream = route.upstream;
    count(shared, upstream.is_some());
    let server = match &upstream {
        Some(proxy) => dial_proxy(proxy).await,
        None => dial(&host, port).await.map(|s| Box::new(s) as BoxedIo),
    };
    let mut server = match server {
        Ok(server) => server,
        Err(err) => {
            shared.counters.failed.fetch_add(1, Ordering::Relaxed);
            note_failure(&shared.env, upstream.as_ref(), "proxy_unreachable");
            debug!(%err, "the relay tunnel could not forward a request");
            return write_status(&mut client, 502, "Bad Gateway", &[]).await;
        }
    };
    let line = match &upstream {
        Some(_) => format!("{method} {target} {version}"),
        None => {
            let mut path = url.path().to_owned();
            if let Some(query) = url.query() {
                path.push('?');
                path.push_str(query);
            }
            format!("{method} {path} {version}")
        }
    };
    let upstream_auth = upstream.as_ref().and_then(proxy_authorization);
    let mut headers: Vec<(&str, &str)> = head
        .headers
        .iter()
        .filter(|(name, _)| {
            ![
                "proxy-authorization",
                "proxy-connection",
                "connection",
                "keep-alive",
            ]
            .iter()
            .any(|hop| name.eq_ignore_ascii_case(hop))
        })
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    headers.push(("Connection", "close"));
    if let Some(auth) = upstream_auth.as_deref() {
        headers.push(("Proxy-Authorization", auth));
    }
    write_head(&mut server, &line, &headers).await?;
    if !head.rest.is_empty() {
        server.write_all(&head.rest).await?;
    }
    let route = Route {
        host: &host,
        port,
        tls_target: false,
        upstream,
    };
    splice_while_routed(client, server, shared, changes, route).await
}

/// A stream to `host:port`, directly or through a `CONNECT` tunnel of `upstream`, and the
/// bytes the proxy sent after its answer.
async fn open_tunnel(
    env: &NetEnv,
    upstream: Option<&ProxyEndpoint>,
    host: &str,
    port: u16,
) -> io::Result<(BoxedIo, Vec<u8>)> {
    let Some(proxy) = upstream else {
        return Ok((Box::new(dial(host, port).await?), Vec::new()));
    };
    let mut stream = match dial_proxy(proxy).await {
        Ok(stream) => stream,
        Err(err) => {
            note_failure(env, Some(proxy), "proxy_unreachable");
            return Err(err);
        }
    };
    let target = authority(host, port);
    let auth = proxy_authorization(proxy);
    let mut headers = vec![
        ("Host", target.as_str()),
        ("Proxy-Connection", "Keep-Alive"),
    ];
    if let Some(auth) = auth.as_deref() {
        headers.push(("Proxy-Authorization", auth));
    }
    let answer = async {
        write_head(&mut stream, &format!("CONNECT {target} HTTP/1.1"), &headers).await?;
        read_head(&mut stream, CONNECT_TIMEOUT).await
    }
    .await;
    let answer = match answer {
        Ok(answer) => answer,
        Err(err) => {
            note_failure(env, Some(proxy), "proxy_unreachable");
            return Err(err);
        }
    };
    match answer.status() {
        Some(status) if (200..300).contains(&status) => {
            env.record_relay_failure(None);
            Ok((stream, answer.rest))
        }
        status => {
            note_failure(env, Some(proxy), "proxy_refused");
            Err(io::Error::other(format!(
                "the proxy refused the tunnel ({})",
                status.map_or_else(|| "no status".to_owned(), |s| s.to_string())
            )))
        }
    }
}

fn note_failure(env: &NetEnv, proxy: Option<&ProxyEndpoint>, code: &'static str) {
    if let Some(proxy) = proxy {
        warn!(proxy = %proxy.display(), code, "the relay connection could not use the proxy");
        env.record_relay_failure(Some(ProxyFailure {
            code,
            proxy: proxy.display(),
        }));
    }
}

fn proxy_authorization(proxy: &ProxyEndpoint) -> Option<String> {
    let user = proxy.username.as_deref()?;
    let pass = proxy.password.as_deref().unwrap_or_default();
    Some(format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
    ))
}

/// Connect to `host:port`, trying its addresses the "happy eyeballs" way (RFC 8305): the
/// families alternate and each attempt starts [`ATTEMPT_STAGGER`] after the previous one,
/// so a network with broken IPv6 (or IPv4) costs a quarter of a second, not a timeout.
/// This is what iroh does when it dials a relay itself.
async fn dial(host: &str, port: u16) -> io::Result<TcpStream> {
    tokio::time::timeout(CONNECT_TIMEOUT, dial_staggered(host, port))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connecting timed out"))?
}

/// The delay between two connection attempts to the addresses of one name.
const ATTEMPT_STAGGER: Duration = Duration::from_millis(250);
/// At most this many addresses of one name are tried.
const MAX_ATTEMPTS: usize = 8;

async fn dial_staggered(host: &str, port: u16) -> io::Result<TcpStream> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
    let mut attempts = tokio::task::JoinSet::new();
    for (i, addr) in interleave_families(addrs)
        .into_iter()
        .take(MAX_ATTEMPTS)
        .enumerate()
    {
        let delay = ATTEMPT_STAGGER * u32::try_from(i).unwrap_or(u32::MAX);
        attempts.spawn(async move {
            tokio::time::sleep(delay).await;
            TcpStream::connect(addr).await
        });
    }
    let mut last_error = None;
    while let Some(attempt) = attempts.join_next().await {
        match attempt {
            Ok(Ok(stream)) => {
                attempts.abort_all();
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(err)) => last_error = Some(err),
            Err(_) => {}
        }
    }
    Err(last_error
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the name has no address")))
}

/// The addresses with the families alternating, the first family first.
fn interleave_families(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let Some(first) = addrs.first().map(SocketAddr::is_ipv6) else {
        return addrs;
    };
    let (mut lead, mut other): (std::collections::VecDeque<_>, std::collections::VecDeque<_>) =
        addrs.into_iter().partition(|a| a.is_ipv6() == first);
    let mut out = Vec::with_capacity(lead.len() + other.len());
    loop {
        match (lead.pop_front(), other.pop_front()) {
            (None, None) => return out,
            (a, b) => out.extend(a.into_iter().chain(b)),
        }
    }
}

/// A connection to the proxy itself: TCP, and TLS for an `https://` proxy.
async fn dial_proxy(proxy: &ProxyEndpoint) -> io::Result<BoxedIo> {
    let tcp = dial(&proxy.host, proxy.port).await?;
    match proxy.scheme {
        ProxyScheme::Http => Ok(Box::new(tcp)),
        ProxyScheme::Https => {
            let name = rustls_pki_types::ServerName::try_from(proxy.host.clone())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad proxy host name"))?;
            let tls = tokio::time::timeout(CONNECT_TIMEOUT, tls_connector()?.connect(name, tcp))
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "TLS to the proxy timed out")
                })??;
            Ok(Box::new(tls))
        }
        // The plan never hands the relay a SOCKS proxy.
        ProxyScheme::Socks5 { .. } | ProxyScheme::Socks4 => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the relay connection cannot use a SOCKS proxy",
        )),
    }
}

/// TLS to an `https://` proxy, verified against the system's root certificates.
fn tls_connector() -> io::Result<tokio_rustls::TlsConnector> {
    static CONFIG: OnceLock<Option<Arc<rustls::ClientConfig>>> = OnceLock::new();
    let config = CONFIG.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        let loaded = rustls_native_certs::load_native_certs();
        let (added, _ignored) = roots.add_parsable_certificates(loaded.certs);
        if added == 0 {
            warn!("no system root certificates: an https:// proxy cannot be verified");
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        match rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
        {
            Ok(builder) => Some(Arc::new(
                builder.with_root_certificates(roots).with_no_client_auth(),
            )),
            Err(err) => {
                warn!(%err, "TLS setup for https:// proxies failed");
                None
            }
        }
    });
    config
        .clone()
        .map(tokio_rustls::TlsConnector::from)
        .ok_or_else(|| io::Error::other("TLS to proxies is not available"))
}

/// The route one forwarded connection took.
struct Route<'a> {
    host: &'a str,
    port: u16,
    tls_target: bool,
    upstream: Option<ProxyEndpoint>,
}

/// [`splice`] until the route for the connection's destination is no longer the one it
/// took: then the connection is closed, and the endpoint's reconnect takes the new route.
/// Each connection checks its own destination, so a change that only concerns some hosts
/// (a `no_proxy` entry for a custom relay, say) closes exactly the connections it moves.
async fn splice_while_routed(
    client: TcpStream,
    server: BoxedIo,
    shared: &Shared,
    mut changes: tokio::sync::watch::Receiver<u64>,
    route: Route<'_>,
) -> io::Result<()> {
    let moved = async {
        while changes.changed().await.is_ok() {
            let allowed = still_allowed(
                &shared.env,
                route.host,
                route.port,
                route.tls_target,
                route.upstream.as_ref(),
            );
            if !allowed {
                debug!("the relay route changed; reconnecting through the new one");
                return;
            }
        }
        // The environment is gone: nothing will move the route any more.
        std::future::pending::<()>().await;
    };
    tokio::select! {
        result = splice(client, server) => result,
        () = moved => Ok(()),
    }
}

/// Copy both ways until either side is done.
async fn splice(mut client: TcpStream, mut server: BoxedIo) -> io::Result<()> {
    match tokio::io::copy_bidirectional(&mut client, &mut server).await {
        Ok(_) => Ok(()),
        // A side that hangs up is how tunnels end.
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
            ) =>
        {
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_families_alternate() {
        let v4 = |n: u8| SocketAddr::from(([10, 0, 0, n], 443));
        let v6 = |n: u16| SocketAddr::from(([0x2001, 0xdb8, 0, 0, 0, 0, 0, n], 443));
        assert_eq!(
            interleave_families(vec![v6(1), v6(2), v6(3), v4(1)]),
            vec![v6(1), v4(1), v6(2), v6(3)]
        );
        assert_eq!(interleave_families(vec![v4(1), v4(2)]), vec![v4(1), v4(2)]);
        assert!(interleave_families(Vec::new()).is_empty());
    }

    #[tokio::test]
    async fn a_dead_address_does_not_hold_up_a_live_one() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // "localhost" may give ::1 (where nothing listens) before 127.0.0.1.
        let started = std::time::Instant::now();
        dial("localhost", port).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
