//! Anonymous usage statistics, opt-in.
//!
//! Nothing is collected, and nothing leaves the device, unless all three hold: the user
//! turned telemetry on, a telemetry server address is configured (`telemetry.endpoint_url`;
//! there is no built-in one), and `DO_NOT_TRACK` is not set. The events themselves are the
//! closed allowlist in `lightning_proto::TelemetryEvent`. When collecting, the service sends
//! what it has every [`FLUSH_INTERVAL`] and once more on shutdown.

use crate::config::TelemetryConfig;
use async_trait::async_trait;
use lightning_netenv::{NetEnv, Purpose};
use lightning_proto::TelemetryEvent;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, PoisonError, RwLock,
};
use std::time::Duration;
use tracing::debug;

/// How often collected events are sent.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// Events kept while waiting to be sent; the oldest go first.
const MAX_QUEUE: usize = 128;

#[async_trait]
pub trait TelemetrySink: Send + Sync {
    fn is_enabled(&self) -> bool;
    fn set_enabled(&self, enabled: bool);
    /// Follow changed settings (the switch and the server address).
    fn configure(&self, cfg: &TelemetryConfig) {
        self.set_enabled(cfg.enabled);
    }
    fn record(&self, event: TelemetryEvent);
    async fn flush(&self);
}

pub fn is_do_not_track_env_set() -> bool {
    std::env::var("DO_NOT_TRACK")
        .map(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

pub struct NoopTelemetrySink;

#[async_trait]
impl TelemetrySink for NoopTelemetrySink {
    fn is_enabled(&self) -> bool {
        false
    }
    fn set_enabled(&self, _enabled: bool) {}
    fn record(&self, _event: TelemetryEvent) {}
    async fn flush(&self) {}
}

/// Buffers allowlisted events in memory and sends them in batches with a short timeout.
/// A batch that cannot be sent is dropped, never retried, so telemetry never costs the
/// user anything noticeable.
pub struct BatchTelemetrySink {
    enabled: AtomicBool,
    /// Only an address that passed the settings check: https, or http to this computer.
    endpoint: RwLock<Option<reqwest::Url>>,
    /// `DO_NOT_TRACK`, read once: it wins over every setting.
    do_not_track: bool,
    queue: Mutex<Vec<TelemetryEvent>>,
    /// `None` if no client could be built: then nothing is ever sent.
    client: Option<reqwest::Client>,
}

impl BatchTelemetrySink {
    /// A sink whose requests take the proxy the environment variables name, if any.
    pub fn from_config(cfg: &TelemetryConfig) -> Arc<Self> {
        Self::with_net(cfg, is_do_not_track_env_set(), &NetEnv::standalone())
    }

    /// A sink whose requests take the routes of a service's network environment.
    pub fn from_config_with_net(cfg: &TelemetryConfig, net: &NetEnv) -> Arc<Self> {
        Self::with_net(cfg, is_do_not_track_env_set(), net)
    }

    #[cfg(test)]
    fn new(cfg: &TelemetryConfig, do_not_track: bool) -> Arc<Self> {
        Self::with_net(cfg, do_not_track, &NetEnv::direct())
    }

    fn with_net(cfg: &TelemetryConfig, do_not_track: bool, net: &NetEnv) -> Arc<Self> {
        // The address is https, or http to this computer (which never takes a proxy), so
        // nothing crosses a proxy unencrypted.
        let client = net
            .http_client(Purpose::Telemetry)
            .timeout(Duration::from_secs(3))
            // The address is the one the user configured; a redirect is not.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok();
        let sink = Arc::new(Self {
            enabled: AtomicBool::new(false),
            endpoint: RwLock::new(None),
            do_not_track,
            queue: Mutex::new(Vec::new()),
            client,
        });
        sink.configure(cfg);
        sink
    }

    pub fn queued_len(&self) -> usize {
        self.queue().len()
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, Vec<TelemetryEvent>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn endpoint(&self) -> Option<reqwest::Url> {
        self.endpoint
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl TelemetrySink for BatchTelemetrySink {
    /// Whether events are being collected: the switch is on, a server is configured and
    /// `DO_NOT_TRACK` is not set.
    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed) && !self.do_not_track && self.endpoint().is_some()
    }

    fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            self.queue().clear();
        }
    }

    fn configure(&self, cfg: &TelemetryConfig) {
        let endpoint = cfg.usable_endpoint();
        let changed = {
            let mut current = self
                .endpoint
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let changed = *current != endpoint;
            *current = endpoint;
            changed
        };
        // Events collected for one server are not sent to another.
        if changed {
            self.queue().clear();
        }
        self.set_enabled(cfg.enabled);
    }

    fn record(&self, event: TelemetryEvent) {
        if !self.is_enabled() {
            return;
        }
        let mut q = self.queue();
        if q.len() >= MAX_QUEUE {
            q.remove(0);
        }
        q.push(event);
    }

    async fn flush(&self) {
        if !self.is_enabled() {
            self.queue().clear();
            return;
        }
        let Some(url) = self.endpoint() else {
            return;
        };
        let batch: Vec<TelemetryEvent> = std::mem::take(&mut *self.queue());
        if batch.is_empty() {
            return;
        }
        let Some(client) = &self.client else {
            return;
        };
        // Best effort; the outcome is not worth more than a debug line.
        let sent = client.post(url).json(&batch).send().await;
        debug!(
            count = batch.len(),
            ok = sent.as_ref().is_ok_and(|r| r.status().is_success()),
            "telemetry batch sent"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lightning_proto::{ChannelKind, ShareMode, SizeBucket};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use uuid::Uuid;

    fn event(install_id: Uuid) -> TelemetryEvent {
        TelemetryEvent::TransferFinished {
            install_id,
            mode: ShareMode::P2pSeeding,
            channel: ChannelKind::LanDirect,
            size_bucket: SizeBucket::Medium10To100Mb,
            duration_ms: 420,
            success: true,
            error_code: None,
            timestamp: Utc::now(),
        }
    }

    fn config(enabled: bool, endpoint: Option<&str>) -> TelemetryConfig {
        TelemetryConfig {
            enabled,
            install_id: Uuid::new_v4(),
            endpoint_url: endpoint.map(String::from),
        }
    }

    #[test]
    fn nothing_is_collected_without_consent_a_server_or_with_do_not_track() {
        assert!(!TelemetryConfig::default().enabled);
        let server = Some("https://t.example.com/collect");
        for (cfg, dnt, collects) in [
            (config(false, server), false, false),
            // On, but nowhere to send to: nothing is collected either.
            (config(true, None), false, false),
            // A cleartext server on the internet is not used.
            (config(true, Some("http://t.example.com")), false, false),
            (config(true, server), true, false),
            (config(true, server), false, true),
        ] {
            let sink = BatchTelemetrySink::new(&cfg, dnt);
            sink.record(event(cfg.install_id));
            assert_eq!(sink.is_enabled(), collects, "{cfg:?} dnt={dnt}");
            assert_eq!(sink.queued_len(), usize::from(collects));
        }
    }

    #[test]
    fn turning_it_off_or_changing_the_server_drops_what_was_collected() {
        let cfg = config(true, Some("https://t.example.com/collect"));
        let sink = BatchTelemetrySink::new(&cfg, false);
        sink.record(event(cfg.install_id));
        assert_eq!(sink.queued_len(), 1);

        sink.configure(&TelemetryConfig {
            endpoint_url: Some("https://other.example.com/collect".into()),
            ..cfg.clone()
        });
        assert_eq!(sink.queued_len(), 0);
        sink.record(event(cfg.install_id));
        assert_eq!(sink.queued_len(), 1);

        sink.set_enabled(false);
        assert_eq!(sink.queued_len(), 0);
        sink.record(event(cfg.install_id));
        assert_eq!(sink.queued_len(), 0);
    }

    /// The batch really goes to the configured server, as JSON.
    #[tokio::test]
    async fn flush_posts_the_batch_to_the_configured_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/collect", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = conn.read(&mut buf).await.unwrap();
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            if k.eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    if body.len() >= length {
                        conn.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                            .await
                            .unwrap();
                        return text;
                    }
                }
                if n == 0 {
                    return text;
                }
            }
        });

        let cfg = config(true, Some(&url));
        let sink = BatchTelemetrySink::new(&cfg, false);
        sink.record(event(cfg.install_id));
        sink.record(event(cfg.install_id));
        sink.flush().await;
        assert_eq!(sink.queued_len(), 0);

        let request = server.await.unwrap();
        assert!(request.starts_with("POST /collect "), "{request}");
        let body = request.split_once("\r\n\r\n").unwrap().1;
        let sent: Vec<TelemetryEvent> = serde_json::from_str(body).unwrap();
        assert_eq!(sent.len(), 2);
    }
}
