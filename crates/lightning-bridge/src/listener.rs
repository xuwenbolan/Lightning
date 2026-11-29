//! The accept loop. Everything here happens before a request is authenticated, so all of it
//! is bounded: how many connections exist at once (in total and per address), how long a TLS
//! handshake, a request head or an idle keep-alive connection may take, how long a peer may
//! leave a write stalled, and how fast the loop retries when `accept` itself fails.

use crate::delegate::BridgeDelegate;
use crate::server::BridgeLimits;
use crate::tls::BridgeCertificate;
use axum::{Extension, Router};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio::time::Sleep;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, warn};

const ACCEPT_BACKOFF_MIN: Duration = Duration::from_millis(100);
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(1);

pub(crate) struct ListenerConfig {
    pub(crate) limits: BridgeLimits,
    pub(crate) tls: Option<Tls>,
    pub(crate) app: Router,
    pub(crate) delegate: Arc<dyn BridgeDelegate>,
    /// For the host label in the certificate ([`crate::mdns::host_label`]).
    pub(crate) desktop_id: Arc<str>,
    /// The mDNS announcement, if on: it moves with the certificate when the name changed.
    pub(crate) mdns: Option<crate::mdns::SharedMdns>,
}

pub(crate) struct Tls {
    pub(crate) certificate: Arc<BridgeCertificate>,
    pub(crate) acceptor: TlsAcceptor,
    /// Answers plain HTTP that arrives on the TLS port (see [`crate::http::https_redirect`]).
    pub(crate) redirect: Router,
}

/// The first byte of every TLS connection: a handshake record.
const TLS_HANDSHAKE_RECORD: u8 = 0x16;

/// The address a request came from, in the request's extensions.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerIp(pub(crate) IpAddr);

/// Accept and serve connections until `shutdown` turns true or its sender is dropped, then
/// end every connection: requests in flight get `shutdown_grace` to finish, the rest are cut.
pub(crate) async fn run(
    listener: TcpListener,
    config: ListenerConfig,
    mut shutdown: watch::Receiver<bool>,
) {
    let slots = Slots::new(&config.limits);
    let grace = config.limits.shutdown_grace;
    let config = Arc::new(config);
    let mut connections = JoinSet::new();
    let mut backoff = ACCEPT_BACKOFF_MIN;

    loop {
        tokio::select! {
            biased;
            _ = stop_requested(&mut shutdown) => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    backoff = ACCEPT_BACKOFF_MIN;
                    let Some(local) = stream
                        .local_addr()
                        .ok()
                        .map(|local| local.ip())
                        .filter(|local| config.delegate.accepts_connections_on(*local))
                    else {
                        continue;
                    };
                    // Over the limit: close at once. Queueing would only move the pile-up
                    // into the kernel's backlog.
                    let Some(slot) = slots.try_acquire(peer.ip()) else {
                        continue;
                    };
                    let config = config.clone();
                    let shutdown = shutdown.clone();
                    connections.spawn(async move {
                        serve(stream, local, peer.ip(), &config, shutdown).await;
                        drop(slot);
                    });
                }
                Err(err) if is_per_connection_error(&err) => {}
                Err(err) => {
                    // Out of file descriptors or memory. `accept` fails again immediately
                    // until something is closed, so retrying at once would spin a core.
                    debug!(%err, "LAN bridge could not accept a connection; backing off");
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = stop_requested(&mut shutdown) => break,
                    }
                    backoff = (backoff * 2).min(ACCEPT_BACKOFF_MAX);
                }
            },
        }
    }

    drop(listener);
    let drained = tokio::time::timeout(grace, async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        connections.shutdown().await;
    }
}

/// Resolves once shutdown was requested. A dropped sender counts: the handle is gone, so
/// nobody could ever ask.
async fn stop_requested(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stop| *stop).await;
}

/// Errors that concern only the connection that was being accepted (the peer gave up while
/// it sat in the backlog). The next `accept` is unaffected.
fn is_per_connection_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    )
}

async fn serve(
    stream: TcpStream,
    local: IpAddr,
    peer: IpAddr,
    config: &ListenerConfig,
    shutdown: watch::Receiver<bool>,
) {
    let _ = stream.set_nodelay(true);
    let limits = &config.limits;
    if let Some(tls) = &config.tls {
        // An address typed without `https://` arrives as plain HTTP. Without an answer in
        // HTTP the browser shows a cryptic error; with one it goes to the page.
        let mut first = [0u8; 1];
        match tokio::time::timeout(limits.handshake_timeout, stream.peek(&mut first)).await {
            Ok(Ok(1)) if first[0] != TLS_HANDSHAKE_RECORD => {
                let stream = StallGuard::new(stream, limits.transfer_idle_timeout);
                serve_http(stream, peer, tls.redirect.clone(), config, shutdown).await;
                return;
            }
            Ok(Ok(1)) => {}
            _ => return,
        }
    }
    let stream = StallGuard::new(stream, limits.transfer_idle_timeout);
    match &config.tls {
        Some(tls) => {
            cover_local_address(tls, local, config).await;
            let handshake =
                tokio::time::timeout(limits.handshake_timeout, tls.acceptor.accept(stream)).await;
            if let Ok(Ok(tls)) = handshake {
                serve_http(tls, peer, config.app.clone(), config, shutdown).await;
            }
        }
        None => serve_http(stream, peer, config.app.clone(), config, shutdown).await,
    }
}

/// A connection arrived on a local address the certificate does not name (the desktop
/// joined another network, or got a new lease): re-issue it before the handshake, so the
/// phone is shown a certificate for the address it used. Only addresses that passed
/// `accepts_connections_on` get here, i.e. this machine's own.
pub(crate) async fn cover_local_address(tls: &Tls, local: IpAddr, config: &ListenerConfig) {
    if tls.certificate.covers(local) {
        return;
    }
    let certificate = tls.certificate.clone();
    let device_name = config.delegate.device_name();
    // If the name changed, the certificate below is issued for the new one: announce that.
    crate::mdns::follow(config.mdns.as_ref(), &device_name);
    let label = crate::mdns::host_label(&device_name, &config.desktop_id);
    let mut addresses = config.delegate.lan_addresses();
    addresses.push(local);
    let reissued =
        tokio::task::spawn_blocking(move || certificate.ensure_covers(&label, &addresses)).await;
    if let Ok(Err(err)) = reissued {
        // The old certificate still works for anything that does not check names.
        warn!(%err, "could not re-issue the bridge certificate for a new address");
    }
}

async fn serve_http<S>(
    stream: S,
    peer: IpAddr,
    app: Router,
    config: &ListenerConfig,
    mut shutdown: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut builder = http1::Builder::new();
    // hyper starts this timer whenever it waits for a request head, the first one and each
    // one after it on a keep-alive connection: it bounds slow headers and idle connections
    // alike. Without a timer the setting is silently inert.
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(config.limits.header_read_timeout);
    let app = app.layer(Extension(PeerIp(peer)));
    let connection = builder.serve_connection(TokioIo::new(stream), TowerToHyperService::new(app));
    tokio::pin!(connection);
    tokio::select! {
        _ = connection.as_mut() => {}
        _ = stop_requested(&mut shutdown) => {
            // Finish the request in flight, if any, and close instead of waiting for another.
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        }
    }
}

/// Connection slots: a total, and a share of it per remote address so that one host cannot
/// take them all.
struct Slots {
    total: Arc<Semaphore>,
    per_ip: Arc<Mutex<HashMap<IpAddr, usize>>>,
    max_per_ip: usize,
}

struct Slot {
    ip: IpAddr,
    per_ip: Arc<Mutex<HashMap<IpAddr, usize>>>,
    _total: OwnedSemaphorePermit,
}

impl Slots {
    fn new(limits: &BridgeLimits) -> Self {
        Self {
            total: Arc::new(Semaphore::new(limits.max_connections)),
            per_ip: Arc::default(),
            max_per_ip: limits.max_connections_per_ip,
        }
    }

    fn try_acquire(&self, ip: IpAddr) -> Option<Slot> {
        let total = self.total.clone().try_acquire_owned().ok()?;
        let mut per_ip = self.per_ip.lock().unwrap_or_else(PoisonError::into_inner);
        let held = per_ip.entry(ip).or_insert(0);
        if *held >= self.max_per_ip {
            if *held == 0 {
                per_ip.remove(&ip);
            }
            return None;
        }
        *held += 1;
        Some(Slot {
            ip,
            per_ip: self.per_ip.clone(),
            _total: total,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut per_ip = self.per_ip.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = per_ip.get_mut(&self.ip) {
            *held -= 1;
            if *held == 0 {
                per_ip.remove(&self.ip);
            }
        }
    }
}

/// Fails a write that makes no progress for `timeout`.
///
/// A phone that walks out of Wi-Fi range in the middle of a download sends no FIN: the
/// socket's buffer fills and the write would stay pending for as long as TCP keeps retrying,
/// holding a connection slot and an open file. Reads need no such guard here: every read the
/// server waits on has its own timeout (handshake, request head, request body).
struct StallGuard<S> {
    inner: S,
    timeout: Duration,
    /// Armed while a write is pending.
    stalled_since: Option<Pin<Box<Sleep>>>,
}

impl<S> StallGuard<S> {
    fn new(inner: S, timeout: Duration) -> Self {
        Self {
            inner,
            timeout,
            stalled_since: None,
        }
    }

    fn watch<T>(
        &mut self,
        cx: &mut Context<'_>,
        polled: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if polled.is_ready() {
            self.stalled_since = None;
            return polled;
        }
        let timeout = self.timeout;
        let timer = self
            .stalled_since
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
        match timer.as_mut().poll(cx) {
            Poll::Ready(()) => {
                self.stalled_since = None;
                Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for StallGuard<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for StallGuard<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.watch(cx, polled)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        self.watch(cx, polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let polled = Pin::new(&mut self.inner).poll_flush(cx);
        self.watch(cx, polled)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let polled = Pin::new(&mut self.inner).poll_shutdown(cx);
        self.watch(cx, polled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn limits(total: usize, per_ip: usize) -> BridgeLimits {
        BridgeLimits {
            max_connections: total,
            max_connections_per_ip: per_ip,
            ..BridgeLimits::default()
        }
    }

    #[test]
    fn one_address_cannot_take_every_slot_and_slots_come_back() {
        let slots = Slots::new(&limits(5, 2));
        let a: IpAddr = "192.168.1.10".parse().unwrap();
        let b: IpAddr = "192.168.1.11".parse().unwrap();
        let c: IpAddr = "192.168.1.12".parse().unwrap();

        let a1 = slots.try_acquire(a).unwrap();
        let _a2 = slots.try_acquire(a).unwrap();
        assert!(slots.try_acquire(a).is_none(), "per-address limit");
        let _b1 = slots.try_acquire(b).unwrap();
        let _b2 = slots.try_acquire(b).unwrap();
        let _c1 = slots.try_acquire(c).unwrap();
        assert!(slots.try_acquire(c).is_none(), "total limit");

        drop(a1);
        // The refused attempts held nothing: both the address's slot and the total are free.
        let _c2 = slots.try_acquire(c).unwrap();
        assert!(slots.try_acquire(a).is_none(), "total limit again");
        assert_eq!(slots.per_ip.lock().unwrap().len(), 3);
    }

    #[test]
    fn only_errors_of_the_accepted_connection_skip_the_backoff() {
        assert!(is_per_connection_error(
            &io::ErrorKind::ConnectionAborted.into()
        ));
        assert!(is_per_connection_error(
            &io::ErrorKind::ConnectionReset.into()
        ));
        // EMFILE / ENFILE / ENOMEM surface as these.
        assert!(!is_per_connection_error(&io::Error::other(
            "too many open files"
        )));
        assert!(!is_per_connection_error(&io::ErrorKind::OutOfMemory.into()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_that_never_progresses_times_out_and_a_slow_one_does_not() {
        // One byte of buffer and a reader that never reads: the second write stays pending.
        let (writer, mut reader) = tokio::io::duplex(1);
        let mut guarded = StallGuard::new(writer, Duration::from_secs(60));
        guarded.write_all(b"a").await.unwrap();

        let stalled = tokio::spawn(async move {
            let err = guarded.write_all(b"bc").await.unwrap_err();
            (guarded, err.kind())
        });
        tokio::time::sleep(Duration::from_secs(59)).await;
        assert!(!stalled.is_finished());
        tokio::time::sleep(Duration::from_secs(2)).await;
        let (mut guarded, kind) = stalled.await.unwrap();
        assert_eq!(kind, io::ErrorKind::TimedOut);

        // A reader that takes a byte every 40 s is slow, not gone: each bit of progress
        // starts the clock again.
        let slow_reader = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut byte = [0u8; 1];
            for _ in 0..4 {
                tokio::time::sleep(Duration::from_secs(40)).await;
                reader.read_exact(&mut byte).await.unwrap();
            }
            reader
        });
        guarded.write_all(b"def").await.unwrap();
        drop(slow_reader.await.unwrap());
    }
}
