use crate::config::TelemetryConfig;
use async_trait::async_trait;
use lightning_proto::TelemetryEvent;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tracing::debug;

#[async_trait]
pub trait TelemetrySink: Send + Sync {
    fn is_enabled(&self) -> bool;
    fn set_enabled(&self, enabled: bool);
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

/// Privacy-friendly opt-out telemetry collector.
/// Buffers strictly allowlisted events in memory and sends batches with a short timeout;
/// silently drops on network error so it never degrades transfer performance.
pub struct BatchTelemetrySink {
    enabled: AtomicBool,
    endpoint_url: Option<String>,
    queue: Mutex<Vec<TelemetryEvent>>,
    max_queue: usize,
    client: reqwest::Client,
}

impl BatchTelemetrySink {
    pub fn from_config(cfg: &TelemetryConfig) -> Arc<Self> {
        let effective = cfg.enabled && !is_do_not_track_env_set();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .user_agent("Lightning-Telemetry/0.1.0")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Arc::new(Self {
            enabled: AtomicBool::new(effective),
            endpoint_url: cfg.endpoint_url.clone(),
            queue: Mutex::new(Vec::new()),
            max_queue: 128,
            client,
        })
    }

    pub fn queued_len(&self) -> usize {
        self.queue.lock().expect("telemetry queue lock").len()
    }
}

#[async_trait]
impl TelemetrySink for BatchTelemetrySink {
    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed) && !is_do_not_track_env_set()
    }

    fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            self.queue.lock().expect("telemetry queue lock").clear();
        }
    }

    fn record(&self, event: TelemetryEvent) {
        if !self.is_enabled() {
            return;
        }
        let mut q = self.queue.lock().expect("telemetry queue lock");
        if q.len() >= self.max_queue {
            q.remove(0);
        }
        q.push(event);
    }

    async fn flush(&self) {
        if !self.is_enabled() {
            return;
        }
        let batch: Vec<TelemetryEvent> = {
            let mut q = self.queue.lock().expect("telemetry queue lock");
            if q.is_empty() {
                return;
            }
            std::mem::take(&mut *q)
        };

        let Some(ref url) = self.endpoint_url else {
            debug!(
                count = batch.len(),
                "telemetry endpoint unset; dropping batch locally"
            );
            return;
        };

        // Best-effort fire-and-forget; never propagate telemetry errors.
        let _ = self.client.post(url).json(&batch).send().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use lightning_proto::{ChannelKind, ShareMode, SizeBucket};
    use uuid::Uuid;

    #[test]
    fn telemetry_defaults_off_respects_toggle_and_contains_no_pii() {
        // P1: Privacy-first personal tool defaults to telemetry OFF (opt-in)
        assert!(!TelemetryConfig::default().enabled);

        let cfg = TelemetryConfig {
            enabled: true,
            install_id: Uuid::new_v4(),
            endpoint_url: None,
        };
        let sink = BatchTelemetrySink::from_config(&cfg);
        assert!(sink.is_enabled());

        let ev = TelemetryEvent::TransferFinished {
            install_id: cfg.install_id,
            mode: ShareMode::P2pSeeding,
            channel: ChannelKind::LanDirect,
            size_bucket: SizeBucket::Medium10To100Mb,
            duration_ms: 420,
            success: true,
            error_code: None,
            timestamp: Utc::now(),
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(!json.contains("filename"));
        assert!(!json.contains("clipboard"));
        assert!(!json.contains("ip"));
        assert!(!json.contains("password"));

        sink.record(ev.clone());
        assert_eq!(sink.queued_len(), 1);

        // Turning telemetry off immediately clears queue and stops recording
        sink.set_enabled(false);
        assert_eq!(sink.queued_len(), 0);
        sink.record(ev);
        assert_eq!(sink.queued_len(), 0);
    }
}
