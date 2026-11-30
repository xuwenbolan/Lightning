//! An in-process HTTP proxy for tests: `CONNECT` tunnels and absolute-form forwarding,
//! with a record of every request, optional Basic auth, names it resolves to local test
//! servers, and a black-hole switch.

use crate::http1::{read_head, split_authority, write_head, write_status};
use base64::Engine as _;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use url::Url;

/// One request the proxy received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxiedRequest {
    /// `CONNECT`, `GET`, ...
    pub method: String,
    /// `host:port` for `CONNECT`, the absolute URL otherwise.
    pub target: String,
    /// The destination host.
    pub host: String,
    pub authorized: bool,
}

#[derive(Default)]
struct State {
    requests: Mutex<Vec<ProxiedRequest>>,
    /// `host:port` -> where it really is.
    hosts: Mutex<HashMap<String, SocketAddr>>,
    black_hole: AtomicBool,
    /// `Basic ...` the proxy requires, if any.
    auth: Mutex<Option<String>>,
}

/// A running test proxy. Stops when dropped.
pub struct TestProxy {
    pub addr: SocketAddr,
    state: Arc<State>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TestProxy {
    pub async fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the test proxy");
        let addr = listener.local_addr().expect("test proxy address");
        let state = Arc::new(State::default());
        let serving = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let state = serving.clone();
                tokio::spawn(async move {
                    let _ = handle(stream, &state).await;
                });
            }
        });
        Self { addr, state, task }
    }

    /// `http://127.0.0.1:PORT`
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Resolve `host:port` to `to` (a test server) instead of looking it up.
    pub fn map_host(&self, host_port: &str, to: SocketAddr) {
        self.state
            .hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host_port.to_ascii_lowercase(), to);
    }

    /// Answer every request with an error, as a proxy that cannot reach anything.
    pub fn set_black_hole(&self, on: bool) {
        self.state.black_hole.store(on, Ordering::Relaxed);
    }

    /// Require these credentials.
    pub fn require_auth(&self, user: &str, password: &str) {
        let value = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
        );
        *self
            .state
            .auth
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(value);
    }

    pub fn requests(&self) -> Vec<ProxiedRequest> {
        self.state
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The requests for `host`.
    pub fn requests_for(&self, host: &str) -> Vec<ProxiedRequest> {
        self.requests()
            .into_iter()
            .filter(|r| r.host.eq_ignore_ascii_case(host))
            .collect()
    }

    pub fn forget_requests(&self) {
        self.state
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

async fn handle(mut client: TcpStream, state: &State) -> std::io::Result<()> {
    let head = read_head(&mut client, Duration::from_secs(10)).await?;
    let Some((method, target, version)) = head.request_line() else {
        return write_status(&mut client, 400, "Bad Request", &[]).await;
    };
    let (method, target, version) = (method.to_owned(), target.to_owned(), version.to_owned());
    let connect = method.eq_ignore_ascii_case("CONNECT");
    let (host, port, path) = if connect {
        let Some((host, port)) = split_authority(&target) else {
            return write_status(&mut client, 400, "Bad Request", &[]).await;
        };
        (host, port, String::new())
    } else {
        let Ok(url) = Url::parse(&target) else {
            return write_status(&mut client, 400, "Bad Request", &[]).await;
        };
        let host = url.host_str().unwrap_or_default().to_owned();
        let port = url.port_or_known_default().unwrap_or(80);
        let mut path = url.path().to_owned();
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        (host, port, path)
    };
    let required = state
        .auth
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let authorized = match &required {
        Some(expected) => head.header("proxy-authorization") == Some(expected.as_str()),
        None => true,
    };
    state
        .requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(ProxiedRequest {
            method: method.clone(),
            target: target.clone(),
            host: host.clone(),
            authorized,
        });
    if !authorized {
        return write_status(&mut client, 407, "Proxy Authentication Required", &[]).await;
    }
    if state.black_hole.load(Ordering::Relaxed) {
        return write_status(&mut client, 502, "Bad Gateway", &[]).await;
    }
    let mapped = state
        .hosts
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&format!("{}:{port}", host.to_ascii_lowercase()))
        .copied();
    let server = match mapped {
        Some(addr) => TcpStream::connect(addr).await,
        None => TcpStream::connect((host.as_str(), port)).await,
    };
    let Ok(mut server) = server else {
        return write_status(&mut client, 502, "Bad Gateway", &[]).await;
    };
    if connect {
        write_head(&mut client, "HTTP/1.1 200 Connection Established", &[]).await?;
    } else {
        let headers: Vec<(&str, &str)> = head
            .headers
            .iter()
            .filter(|(n, _)| {
                !n.eq_ignore_ascii_case("proxy-authorization")
                    && !n.eq_ignore_ascii_case("proxy-connection")
                    && !n.eq_ignore_ascii_case("connection")
            })
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .chain([("Connection", "close")])
            .collect();
        write_head(&mut server, &format!("{method} {path} {version}"), &headers).await?;
    }
    if !head.rest.is_empty() {
        server.write_all(&head.rest).await?;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
    Ok(())
}
