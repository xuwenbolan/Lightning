//! Settling a choice between a proxy and direct, per destination, by measurement
//! (docs/proxy-and-routes.md §5, work package P5). This is the proxy-or-direct choice for one
//! destination; which relay or path a transfer takes is not decided here.
//!
//! - Observations: background probes (an unauthenticated GET, through each candidate) and
//!   real connections (the client factory and the relay tunnel report every connection
//!   they make). The last [`WINDOW`] per candidate count, real ones [`REAL_WEIGHT`] times.
//! - Score: `success_rate² / (1 + p50_latency / 200 ms)`. (The design's throughput term is
//!   not measured by this version: connections are short and the transfers that would show
//!   it are not attributed to a candidate.)
//! - A candidate that failed in the last [`EXCLUDE_AFTER_FAILURE`] is not chosen, which is
//!   the fallback: the next connection takes the other one. A measured switch needs the
//!   other candidate to score [`HYSTERESIS`] times better, so the choice does not flap.
//! - Choices are kept per network ([`RouteCacheStore`], SQLite in the app): six hours when
//!   one worked, ten minutes when neither did. Only Lightning's own services are kept
//!   (OpenList, relays, updates, telemetry), never a host from a share link.

use crate::plan::{ChoicePolicy, Purpose, RouteReason};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

/// Observations kept per candidate.
pub const WINDOW: usize = 8;
/// How much a real connection counts against a probe.
pub const REAL_WEIGHT: u32 = 4;
/// A candidate that failed this recently is not chosen.
pub const EXCLUDE_AFTER_FAILURE: Duration = Duration::from_secs(60);
/// A measured switch needs this much better a score.
pub const HYSTERESIS: f64 = 1.25;
/// How long a choice where neither candidate worked is kept.
pub const NEGATIVE_TTL: Duration = Duration::from_secs(10 * 60);
/// A choice that keeps working is written again after this long (its expiry moves on).
const RESAVE_AFTER: Duration = Duration::from_secs(10 * 60);
/// The latency a failure without one counts as.
const FAILED_LATENCY: Duration = Duration::from_secs(10);

/// One of the two routes of a choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Candidate {
    Direct,
    Proxy,
}

/// A choice kept for a network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedRoute {
    /// `<kind>:<host>:<port>|<proxy host:port>`, kind `openlist`, `relay`, `updater` or
    /// `telemetry`.
    pub destination: String,
    /// The network's fingerprint (hex).
    pub network: String,
    pub choice: Candidate,
    /// The choice worked when it was made; `false`: neither candidate did.
    pub ok: bool,
    /// Unix seconds.
    pub expires_at: i64,
}

/// Where choices are kept across restarts (the app's state database). Called from blocking
/// contexts; keep it quick.
pub trait RouteCacheStore: Send + Sync {
    /// The unexpired choices for `network`.
    fn load(&self, network: &str) -> Vec<CachedRoute>;
    /// Keep `route`, replacing the one for the same destination and network.
    fn save(&self, route: &CachedRoute);
}

/// What is measured, for Settings and diagnostics. No host names.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChoiceReport {
    /// `openlist`, `download`, `relay`, `updater`, `telemetry` or `probe`.
    pub kind: &'static str,
    pub choice: Candidate,
    pub direct_score: Option<f64>,
    pub proxy_score: Option<f64>,
    pub direct_failed_recently: bool,
    pub proxy_failed_recently: bool,
}

/// A destination of a choice: the kind of service, its host and port, and the proxy that is
/// the other candidate.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct DestKey {
    kind: &'static str,
    text: String,
}

impl DestKey {
    pub(crate) fn new(purpose: Purpose, url: &Url, proxy: &str) -> Self {
        let kind = match purpose {
            Purpose::OpenList => "openlist",
            Purpose::CloudDownload => "download",
            Purpose::Relay => "relay",
            Purpose::Updater => "updater",
            Purpose::Telemetry => "telemetry",
            Purpose::Probe => "probe",
        };
        let text = format!(
            "{kind}:{}:{}|{proxy}",
            url.host_str().unwrap_or_default().to_ascii_lowercase(),
            url.port_or_known_default().unwrap_or_default()
        );
        Self { kind, text }
    }

    /// Kept across restarts: Lightning's own services only.
    fn persistent(&self) -> bool {
        matches!(self.kind, "openlist" | "relay" | "updater" | "telemetry")
    }
}

#[derive(Debug, Clone, Copy)]
struct Obs {
    ok: bool,
    latency: Duration,
    weight: u32,
}

#[derive(Debug, Default)]
struct Track {
    obs: VecDeque<Obs>,
    failed_at: Option<Instant>,
}

impl Track {
    fn push(&mut self, obs: Obs, now: Instant) {
        if self.obs.len() == WINDOW {
            self.obs.pop_front();
        }
        self.obs.push_back(obs);
        self.failed_at = if obs.ok { None } else { Some(now) };
    }

    fn failed_recently(&self, now: Instant) -> bool {
        self.failed_at
            .is_some_and(|at| now.duration_since(at) < EXCLUDE_AFTER_FAILURE)
    }

    /// `success_rate² / (1 + p50 / 200 ms)`, `None` before any observation.
    fn score(&self) -> Option<f64> {
        let total: u32 = self.obs.iter().map(|o| o.weight).sum();
        if total == 0 {
            return None;
        }
        let ok: u32 = self.obs.iter().filter(|o| o.ok).map(|o| o.weight).sum();
        let rate = f64::from(ok) / f64::from(total);
        let mut latencies: Vec<Duration> = self
            .obs
            .iter()
            .filter(|o| o.ok)
            .map(|o| o.latency)
            .collect();
        latencies.sort();
        let p50 = latencies
            .get(latencies.len() / 2)
            .copied()
            .unwrap_or(FAILED_LATENCY);
        Some(rate * rate / (1.0 + p50.as_secs_f64() / 0.2))
    }
}

#[derive(Debug, Default)]
struct Dest {
    direct: Track,
    proxy: Track,
    /// The measured choice; `None`: the proxy (the plan's answer) until measured.
    chosen: Option<Candidate>,
    /// From the cache: no background probe before this.
    quiet_until: Option<Instant>,
    probed: bool,
    /// When the choice was last written to the store.
    saved_at: Option<Instant>,
}

impl Dest {
    fn track(&mut self, c: Candidate) -> &mut Track {
        match c {
            Candidate::Direct => &mut self.direct,
            Candidate::Proxy => &mut self.proxy,
        }
    }
}

struct State {
    network: u64,
    dests: HashMap<DestKey, Dest>,
}

/// The measured choices of one environment.
pub(crate) struct Selector {
    state: Mutex<State>,
    store: RwLock<Option<Arc<dyn RouteCacheStore>>>,
    ttl: RwLock<Duration>,
}

impl Default for Selector {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                network: 0,
                dests: HashMap::new(),
            }),
            store: RwLock::new(None),
            ttl: RwLock::new(crate::plan::DEFAULT_CACHE_TTL),
        }
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

impl Selector {
    pub(crate) fn set_store(&self, store: Option<Arc<dyn RouteCacheStore>>) {
        *self.store.write().unwrap_or_else(PoisonError::into_inner) = store;
        let network = self.network();
        if network != 0 {
            self.enter_network(network, true);
        }
    }

    pub(crate) fn set_ttl(&self, ttl: Duration) {
        *self.ttl.write().unwrap_or_else(PoisonError::into_inner) = ttl;
    }

    pub(crate) fn network(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .network
    }

    /// The machine is on network `fingerprint` (0: unknown). A new network starts afresh
    /// from what was kept for it. Whether it changed.
    pub(crate) fn enter_network(&self, fingerprint: u64, force: bool) -> bool {
        let store = self
            .store
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.network == fingerprint && !force {
            return false;
        }
        state.network = fingerprint;
        state.dests.clear();
        drop(state);
        let (Some(store), true) = (store, fingerprint != 0) else {
            return true;
        };
        let network = format!("{fingerprint:016x}");
        let kept = store.load(&network);
        let now_unix = unix_now();
        let now = Instant::now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.network != fingerprint {
            return true;
        }
        for route in kept.into_iter().filter(|r| r.expires_at > now_unix) {
            let Some(kind) = ["openlist", "relay", "updater", "telemetry"]
                .into_iter()
                .find(|k| route.destination.starts_with(&format!("{k}:")))
            else {
                continue;
            };
            let key = DestKey {
                kind,
                text: route.destination.clone(),
            };
            let left = u64::try_from(route.expires_at - now_unix).unwrap_or_default();
            let dest = state.dests.entry(key).or_default();
            dest.chosen = Some(route.choice);
            dest.probed = true;
            if !route.ok {
                dest.quiet_until = Some(now + Duration::from_secs(left).min(NEGATIVE_TTL));
            }
        }
        true
    }

    /// The candidate for `key` now, and the reason when it is not the plan's own.
    pub(crate) fn pick(
        &self,
        key: &DestKey,
        policy: ChoicePolicy,
    ) -> (Candidate, Option<RouteReason>) {
        if policy == ChoicePolicy::ProxyOnly {
            return (Candidate::Proxy, None);
        }
        let now = Instant::now();
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(dest) = state.dests.get(key) else {
            return (Candidate::Proxy, None);
        };
        let proxy_down = dest.proxy.failed_recently(now);
        let direct_down = dest.direct.failed_recently(now);
        if proxy_down && !direct_down {
            return (Candidate::Direct, Some(RouteReason::Fallback));
        }
        if policy == ChoicePolicy::PreferProxy {
            return (Candidate::Proxy, None);
        }
        if direct_down && !proxy_down {
            return (Candidate::Proxy, None);
        }
        match dest.chosen {
            Some(Candidate::Direct) => (Candidate::Direct, Some(RouteReason::Measured)),
            _ => (Candidate::Proxy, None),
        }
    }

    /// Note what a connection through `candidate` found. Real traffic counts more than
    /// probes.
    pub(crate) fn observe(
        &self,
        key: &DestKey,
        candidate: Candidate,
        ok: bool,
        latency: Duration,
        real: bool,
    ) {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let network = state.network;
        let dest = state.dests.entry(key.clone()).or_default();
        dest.track(candidate).push(
            Obs {
                ok,
                latency: if ok { latency } else { FAILED_LATENCY },
                weight: if real { REAL_WEIGHT } else { 1 },
            },
            now,
        );
        let before = dest.chosen.unwrap_or(Candidate::Proxy);
        let after = match (dest.direct.score(), dest.proxy.score()) {
            (Some(direct), Some(proxy)) => match before {
                Candidate::Proxy if direct > proxy * HYSTERESIS => Candidate::Direct,
                Candidate::Direct if proxy > direct * HYSTERESIS => Candidate::Proxy,
                current => current,
            },
            _ => before,
        };
        let changed = dest.chosen != Some(after);
        dest.chosen = Some(after);
        let worked = match after {
            Candidate::Direct => dest.direct.obs.back().is_some_and(|o| o.ok),
            Candidate::Proxy => dest.proxy.obs.back().is_some_and(|o| o.ok),
        };
        let neither = !dest.direct.obs.is_empty()
            && !dest.proxy.obs.is_empty()
            && dest.direct.failed_recently(now)
            && dest.proxy.failed_recently(now);
        let stale = dest
            .saved_at
            .is_none_or(|at| now.duration_since(at) > RESAVE_AFTER);
        let save = (changed || neither || (worked && stale)) && key.persistent() && network != 0;
        if save {
            dest.saved_at = Some(now);
        }
        drop(state);
        if save {
            let ttl = if neither {
                NEGATIVE_TTL
            } else {
                *self.ttl.read().unwrap_or_else(PoisonError::into_inner)
            };
            self.save(CachedRoute {
                destination: key.text.clone(),
                network: format!("{network:016x}"),
                choice: after,
                ok: !neither,
                expires_at: unix_now()
                    .saturating_add(i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX)),
            });
        }
    }

    fn save(&self, route: CachedRoute) {
        let Some(store) = self
            .store
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(move || store.save(&route));
            }
            Err(_) => store.save(&route),
        }
    }

    /// Whether `key` should be probed in the background now; marks it as probed.
    pub(crate) fn claim_probe(&self, key: &DestKey) -> bool {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let dest = state.dests.entry(key.clone()).or_default();
        if dest.probed || dest.quiet_until.is_some_and(|until| until > now) {
            return false;
        }
        dest.probed = true;
        true
    }

    /// What is measured now.
    pub(crate) fn report(&self) -> Vec<ChoiceReport> {
        let now = Instant::now();
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<ChoiceReport> = state
            .dests
            .iter()
            .map(|(key, dest)| ChoiceReport {
                kind: key.kind,
                choice: dest.chosen.unwrap_or(Candidate::Proxy),
                direct_score: dest.direct.score(),
                proxy_score: dest.proxy.score(),
                direct_failed_recently: dest.direct.failed_recently(now),
                proxy_failed_recently: dest.proxy.failed_recently(now),
            })
            .collect();
        out.sort_by(|a, b| a.kind.cmp(b.kind));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> DestKey {
        DestKey::new(
            Purpose::OpenList,
            &Url::parse("https://dav.example.com/dav").unwrap(),
            "127.0.0.1:7890",
        )
    }

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[derive(Default)]
    struct MemoryStore(Mutex<Vec<CachedRoute>>);

    impl RouteCacheStore for MemoryStore {
        fn load(&self, network: &str) -> Vec<CachedRoute> {
            self.0
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.network == network)
                .cloned()
                .collect()
        }
        fn save(&self, route: &CachedRoute) {
            let mut all = self.0.lock().unwrap();
            all.retain(|r| !(r.destination == route.destination && r.network == route.network));
            all.push(route.clone());
        }
    }

    #[test]
    fn scores_prefer_reliable_then_fast() {
        let mut fast = Track::default();
        let mut slow = Track::default();
        let mut flaky = Track::default();
        let now = Instant::now();
        for _ in 0..4 {
            fast.push(
                Obs {
                    ok: true,
                    latency: MS(40),
                    weight: 1,
                },
                now,
            );
            slow.push(
                Obs {
                    ok: true,
                    latency: MS(400),
                    weight: 1,
                },
                now,
            );
        }
        flaky.push(
            Obs {
                ok: true,
                latency: MS(40),
                weight: 1,
            },
            now,
        );
        flaky.push(
            Obs {
                ok: false,
                latency: FAILED_LATENCY,
                weight: 1,
            },
            now,
        );
        let (f, s, x) = (
            fast.score().unwrap(),
            slow.score().unwrap(),
            flaky.score().unwrap(),
        );
        assert!(f > s && s > x, "{f} {s} {x}");
        assert_eq!(Track::default().score(), None);
        // The window keeps the last observations only.
        for _ in 0..WINDOW {
            slow.push(
                Obs {
                    ok: true,
                    latency: MS(40),
                    weight: 1,
                },
                now,
            );
        }
        assert!((slow.score().unwrap() - f).abs() < 1e-9);
    }

    #[test]
    fn the_proxy_until_direct_is_clearly_better() {
        let sel = Selector::default();
        let k = key();
        assert_eq!(sel.pick(&k, ChoicePolicy::Smart), (Candidate::Proxy, None));
        sel.observe(&k, Candidate::Proxy, true, MS(120), false);
        sel.observe(&k, Candidate::Direct, true, MS(110), false);
        // Only a little faster: no switch.
        assert_eq!(sel.pick(&k, ChoicePolicy::Smart).0, Candidate::Proxy);
        sel.observe(&k, Candidate::Direct, true, MS(20), true);
        sel.observe(&k, Candidate::Direct, true, MS(20), true);
        assert_eq!(
            sel.pick(&k, ChoicePolicy::Smart),
            (Candidate::Direct, Some(RouteReason::Measured))
        );
        // A rule that prefers the proxy is not moved by scores.
        assert_eq!(sel.pick(&k, ChoicePolicy::PreferProxy).0, Candidate::Proxy);
    }

    #[test]
    fn a_failure_falls_back_at_once_but_never_for_proxy_only() {
        let sel = Selector::default();
        let k = key();
        sel.observe(&k, Candidate::Proxy, false, MS(0), true);
        assert_eq!(
            sel.pick(&k, ChoicePolicy::Smart),
            (Candidate::Direct, Some(RouteReason::Fallback))
        );
        assert_eq!(
            sel.pick(&k, ChoicePolicy::PreferProxy),
            (Candidate::Direct, Some(RouteReason::Fallback))
        );
        assert_eq!(
            sel.pick(&k, ChoicePolicy::ProxyOnly),
            (Candidate::Proxy, None)
        );
        // Both down: back to the plan's answer.
        sel.observe(&k, Candidate::Direct, false, MS(0), true);
        assert_eq!(sel.pick(&k, ChoicePolicy::Smart).0, Candidate::Proxy);
        // The proxy recovers.
        sel.observe(&k, Candidate::Proxy, true, MS(50), true);
        assert_eq!(sel.pick(&k, ChoicePolicy::Smart), (Candidate::Proxy, None));
    }

    #[test]
    fn choices_are_kept_per_network() {
        let store = Arc::new(MemoryStore::default());
        let sel = Selector::default();
        sel.set_store(Some(store.clone()));
        let k = key();
        // An unknown network keeps nothing.
        sel.observe(&k, Candidate::Direct, true, MS(10), true);
        assert!(store.0.lock().unwrap().is_empty());

        assert!(sel.enter_network(0xabc, false));
        assert!(!sel.enter_network(0xabc, false));
        for _ in 0..3 {
            sel.observe(&k, Candidate::Proxy, true, MS(300), true);
            sel.observe(&k, Candidate::Direct, true, MS(15), true);
        }
        assert_eq!(sel.pick(&k, ChoicePolicy::Smart).0, Candidate::Direct);
        let kept = store.0.lock().unwrap().clone();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].choice, Candidate::Direct);
        assert_eq!(kept[0].network, "0000000000000abc");
        assert!(kept[0]
            .destination
            .starts_with("openlist:dav.example.com:443|"));

        // Another network starts afresh; coming back restores the kept choice.
        sel.enter_network(0xdef, false);
        assert_eq!(sel.pick(&k, ChoicePolicy::Smart).0, Candidate::Proxy);
        let fresh = Selector::default();
        fresh.set_store(Some(store.clone()));
        fresh.enter_network(0xabc, false);
        assert_eq!(
            fresh.pick(&k, ChoicePolicy::Smart),
            (Candidate::Direct, Some(RouteReason::Measured))
        );
        assert!(!fresh.claim_probe(&k), "a kept choice needs no probe");
    }

    #[test]
    fn link_downloads_are_measured_but_never_kept() {
        let store = Arc::new(MemoryStore::default());
        let sel = Selector::default();
        sel.set_store(Some(store.clone()));
        sel.enter_network(1, false);
        let link = DestKey::new(
            Purpose::CloudDownload,
            &Url::parse("https://someone.example/d/file").unwrap(),
            "127.0.0.1:7890",
        );
        sel.observe(&link, Candidate::Proxy, false, MS(0), true);
        assert_eq!(sel.pick(&link, ChoicePolicy::Smart).0, Candidate::Direct);
        assert!(store.0.lock().unwrap().is_empty());
        let report = sel.report();
        assert_eq!(report[0].kind, "download");
        assert!(report[0].proxy_failed_recently);
    }

    #[test]
    fn neither_working_is_kept_briefly_and_quiets_probes() {
        let store = Arc::new(MemoryStore::default());
        let sel = Selector::default();
        sel.set_store(Some(store.clone()));
        sel.enter_network(7, false);
        let k = key();
        assert!(sel.claim_probe(&k));
        assert!(!sel.claim_probe(&k));
        sel.observe(&k, Candidate::Proxy, false, MS(0), false);
        sel.observe(&k, Candidate::Direct, false, MS(0), false);
        let kept = store.0.lock().unwrap().clone();
        assert_eq!(kept.len(), 1);
        assert!(!kept[0].ok);
        assert!(kept[0].expires_at <= unix_now() + NEGATIVE_TTL.as_secs() as i64);
        let fresh = Selector::default();
        fresh.set_store(Some(store));
        fresh.enter_network(7, false);
        assert!(!fresh.claim_probe(&k));
    }
}
