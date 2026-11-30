//! [`NetEnv`]: the shared, live proxy plan, and the one place HTTP clients are built.

use crate::connector::ObserveLayer;
use crate::endpoint::{ProxyEndpoint, ProxyKind};
use crate::pac::{PacCache, PacEvaluator, EVALUATION_TIMEOUT};
use crate::plan::{
    ChoicePolicy, PacLookup, ProxyMode, ProxyOrigin, ProxyPlan, ProxySettings, Purpose,
    RelayDecision, RelayPolicy, RelayReason, Resolution, RouteDecision, RouteKind, RouteReason,
};
use crate::select::{Candidate, ChoiceReport, DestKey, RouteCacheStore, Selector};
use crate::snapshot::{PacSource, ProxySource, SystemProxySnapshot};
use crate::sys;
use crate::tun::{TunSignals, TunState};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::{debug, info};
use url::Url;

/// What every client says it is.
pub const USER_AGENT: &str = concat!("Lightning/", env!("CARGO_PKG_VERSION"));

/// How often the system settings are read again where the system cannot say when they
/// change, and as a safety net where it can.
const POLL_WITHOUT_NOTIFICATION: Duration = Duration::from_secs(30);
const POLL_WITH_NOTIFICATION: Duration = Duration::from_secs(300);
/// Changes come in bursts (a proxy app rewrites several keys): read once they settle.
const SETTLE: Duration = Duration::from_millis(300);
/// How long one probe of a candidate may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// The direct probe starts this long after the proxy one (happy-eyeballs style).
const PROBE_STAGGER: Duration = Duration::from_millis(250);
/// What a relay's own HTTPS probe asks for (iroh's `RELAY_PROBE_RELATIVE_PATH`).
const RELAY_PROBE_PATH: &str = "ping";

/// A proxy the relay tunnel could not use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyFailure {
    /// `proxy_unreachable` (no connection to the proxy) or `proxy_refused` (it answered the
    /// tunnel request with an error, such as "authentication required").
    pub code: &'static str,
    /// The proxy, as `host:port`.
    pub proxy: String,
}

/// Credentials would cross a proxy on another machine unencrypted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "refusing to send the account's credentials over plain http:// through the proxy {proxy}; \
     use an https:// address for the server"
)]
pub struct CleartextCredentials {
    /// The proxy, as `host:port`.
    pub proxy: String,
}

struct Inner {
    plan: RwLock<Arc<ProxyPlan>>,
    /// Whether [`NetEnv::refresh`] reads the operating system's settings.
    reads_os: bool,
    /// Moves on every change of the plan.
    version: watch::Sender<u64>,
    relay_failure: Mutex<Option<ProxyFailure>>,
    /// Measured choices between a proxy and direct.
    selector: Selector,
    /// PAC answers, and what evaluates the scripts.
    pac: PacCache,
    pac_evaluator: RwLock<PacEvaluator>,
    /// Moves whenever a PAC evaluation ends.
    pac_done: watch::Sender<u64>,
    /// Peers' last LAN addresses, for the LAN check under a TUN.
    lan_peers: Mutex<Vec<IpAddr>>,
    /// The last TUN check's signals (diagnostics).
    tun_signals: Mutex<TunSignals>,
    /// The fingerprint of the interfaces and gateway (0: not read).
    interfaces_fp: AtomicU64,
}

/// A route decided for one connection, with what is needed to report how it went.
pub(crate) struct Decided {
    pub(crate) decision: RouteDecision,
    choice: Option<(DestKey, Candidate)>,
}

/// The network environment of one service: its proxy settings, the system's, and the
/// routes they give. Cheap to clone; all clones share the plan.
///
/// Every HTTP client in Lightning is built by [`NetEnv::http_client`]. Its proxy is decided
/// per request from the plan in effect at that moment, so a client built once follows later
/// changes of the settings and of the system proxy.
#[derive(Clone)]
pub struct NetEnv {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for NetEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetEnv")
            .field("plan", &self.plan())
            .field("reads_os", &self.inner.reads_os)
            .finish()
    }
}

impl Default for NetEnv {
    /// [`NetEnv::standalone`].
    fn default() -> Self {
        Self::standalone()
    }
}

impl NetEnv {
    pub fn from_plan(plan: ProxyPlan, reads_os: bool) -> Self {
        let (version, _) = watch::channel(0);
        let (pac_done, _) = watch::channel(0);
        let selector = Selector::default();
        selector.set_ttl(plan.settings.cache_ttl);
        Self {
            inner: Arc::new(Inner {
                plan: RwLock::new(Arc::new(plan)),
                reads_os,
                version,
                relay_failure: Mutex::new(None),
                selector,
                pac: PacCache::default(),
                pac_evaluator: RwLock::new(Arc::new(sys::evaluate_pac)),
                pac_done,
                lan_peers: Mutex::new(Vec::new()),
                tun_signals: Mutex::new(TunSignals::default()),
                interfaces_fp: AtomicU64::new(0),
            }),
        }
    }

    /// As the app runs: `settings`, the operating system's proxy settings and the
    /// environment variables. Reads the system settings now (blocking, quick).
    pub fn detect(settings: ProxySettings) -> Self {
        let plan = ProxyPlan::new(
            settings,
            Some(sys::read_system_proxies()),
            SystemProxySnapshot::from_process_env(),
        );
        Self::from_plan(plan, true)
    }

    /// `settings` alone: neither the system nor the environment is read. For services that
    /// are not attached to the machine they run on (tests).
    pub fn with_settings(settings: ProxySettings) -> Self {
        Self::from_plan(
            ProxyPlan::new(settings, None, SystemProxySnapshot::none()),
            false,
        )
    }

    /// For a client built outside a running service: automatic, from the environment
    /// variables only, as HTTP clients have always behaved.
    pub fn standalone() -> Self {
        let settings = ProxySettings {
            env_first: true,
            ..ProxySettings::automatic()
        };
        Self::from_plan(
            ProxyPlan::new(settings, None, SystemProxySnapshot::from_process_env()),
            false,
        )
    }

    /// Never a proxy.
    pub fn direct() -> Self {
        Self::with_settings(ProxySettings::off())
    }

    /// The plan in effect now.
    pub fn plan(&self) -> Arc<ProxyPlan> {
        self.inner
            .plan
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn settings(&self) -> ProxySettings {
        self.plan().settings.clone()
    }

    /// A counter that moves whenever the plan changes.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.inner.version.subscribe()
    }

    fn replace(&self, change: impl FnOnce(&ProxyPlan) -> ProxyPlan) -> bool {
        let mut slot = self
            .inner
            .plan
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let next = change(&slot);
        if next == **slot {
            return false;
        }
        let pac_changed =
            slot.system.as_ref().map(|s| &s.pac) != next.system.as_ref().map(|s| &s.pac);
        *slot = Arc::new(next);
        drop(slot);
        if pac_changed {
            self.inner.pac.clear();
        }
        self.inner.version.send_modify(|v| *v = v.wrapping_add(1));
        true
    }

    /// Take new settings. Returns whether anything changed.
    pub fn set_settings(&self, settings: ProxySettings) -> bool {
        self.inner.selector.set_ttl(settings.cache_ttl);
        self.replace(|plan| ProxyPlan {
            settings,
            ..plan.clone()
        })
    }

    /// Put in a system snapshot read elsewhere (or a test's). Returns whether it changed.
    pub fn set_system_snapshot(&self, system: Option<SystemProxySnapshot>) -> bool {
        let changed = self.replace(|plan| ProxyPlan {
            system,
            ..plan.clone()
        });
        if changed {
            self.update_network();
        }
        changed
    }

    /// Put in an environment snapshot. Returns whether it changed.
    pub fn set_env_snapshot(&self, env: SystemProxySnapshot) -> bool {
        self.replace(|plan| ProxyPlan {
            env,
            ..plan.clone()
        })
    }

    /// Put in what a TUN check found (or a test's). Returns whether it changed.
    pub fn set_tun_state(&self, tun: TunState) -> bool {
        self.replace(|plan| ProxyPlan {
            tun,
            ..plan.clone()
        })
    }

    /// Peers' last addresses on the local network: the TUN check also checks the routes to
    /// them. Only private addresses are used; they never leave this machine.
    pub fn set_lan_peers(&self, peers: Vec<IpAddr>) {
        *self
            .inner
            .lan_peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = peers;
    }

    /// Where measured choices are kept across restarts (the app's state database).
    pub fn set_route_cache(&self, store: Option<Arc<dyn RouteCacheStore>>) {
        self.inner.selector.set_store(store);
    }

    /// Replace what evaluates PAC scripts (the operating system's engine by default).
    pub fn set_pac_evaluator(&self, evaluator: PacEvaluator) {
        *self
            .inner
            .pac_evaluator
            .write()
            .unwrap_or_else(PoisonError::into_inner) = evaluator;
        self.inner.pac.clear();
    }

    /// Read the system settings (where this environment reads them) and the environment
    /// variables again. Blocking. Returns whether anything changed.
    pub fn refresh(&self) -> bool {
        if !self.inner.reads_os {
            return false;
        }
        let system = sys::read_system_proxies();
        let env = SystemProxySnapshot::from_process_env();
        let changed = self.replace(|plan| ProxyPlan {
            system: Some(system),
            env,
            ..plan.clone()
        });
        if changed {
            info!("the system proxy settings changed");
            self.update_network();
        }
        changed
    }

    /// Check for a proxy app in TUN mode now (and, under one, the local network route),
    /// and take the result. Also notes which network the machine is on, for the measured
    /// choices kept per network.
    pub async fn check_tun(&self) -> TunState {
        let peers = self
            .inner
            .lan_peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let (state, signals, interfaces_fp) = crate::tun::detect(&peers).await;
        *self
            .inner
            .tun_signals
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = signals;
        self.inner
            .interfaces_fp
            .store(interfaces_fp, Ordering::Relaxed);
        if self.set_tun_state(state.clone()) {
            info!(detected = state.detected, "the TUN state changed");
        }
        self.update_network();
        state
    }

    /// The network fingerprint: interfaces and gateway, TUN state, system and environment
    /// proxy settings. A new one starts the measured choices afresh.
    fn update_network(&self) {
        let interfaces = self.inner.interfaces_fp.load(Ordering::Relaxed);
        if interfaces == 0 {
            return;
        }
        let plan = self.plan();
        let mut hasher = DefaultHasher::new();
        interfaces.hash(&mut hasher);
        plan.tun.hash(&mut hasher);
        plan.system
            .as_ref()
            .map(SystemProxySnapshot::fingerprint)
            .hash(&mut hasher);
        plan.env.fingerprint().hash(&mut hasher);
        let fingerprint = hasher.finish().max(1);
        if self.inner.selector.enter_network(fingerprint, false) {
            debug!("on a different network: measured routes start afresh");
            self.inner.pac.clear();
        }
    }

    /// The cached PAC answer for `url`, starting an evaluation when there is none.
    fn pac_lookup(&self, source: &PacSource, url: &Url) -> PacLookup {
        let lookup = self.inner.pac.lookup(source, url);
        if lookup == PacLookup::Pending && self.inner.pac.begin(source, url) {
            let evaluator = self
                .inner
                .pac_evaluator
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let env = self.clone();
            let (job_source, job_url) = (source.clone(), crate::pac::evaluation_target(url));
            // Its own thread: a script download (or WPAD) can hang well past the timeout,
            // and must hold up neither the runtime nor its blocking pool.
            let spawned = std::thread::Builder::new()
                .name("lightning-pac".into())
                .spawn(move || {
                    let result = evaluator(&job_source, &job_url);
                    if let Err(err) = &result {
                        debug!(%err, "PAC evaluation failed");
                    }
                    env.inner.pac.finish(&job_source, &job_url, result);
                    env.inner.pac_done.send_modify(|v| *v = v.wrapping_add(1));
                });
            if spawned.is_err() {
                self.inner.pac.finish(
                    source,
                    url,
                    Err(crate::pac::PacError("no thread to run it on".into())),
                );
            }
        }
        lookup
    }

    /// The plan's answer for `url`, with the PAC answers known now.
    fn resolution(&self, purpose: Purpose, url: &Url) -> Resolution {
        self.plan()
            .resolve(purpose, url, &|source, u| self.pac_lookup(source, u))
    }

    /// Wait (at most a few seconds) until the PAC answer for `url` is known, when a PAC
    /// script decides for it. Returns at once otherwise.
    pub(crate) async fn prepare_pac(&self, purpose: Purpose, url: &Url) {
        let deadline = tokio::time::Instant::now() + EVALUATION_TIMEOUT;
        let mut done = self.inner.pac_done.subscribe();
        loop {
            done.mark_unchanged();
            let pending =
                self.resolution(purpose, url).default_decision().reason == RouteReason::PacPending;
            if !pending {
                return;
            }
            if tokio::time::timeout_at(deadline, done.changed())
                .await
                .is_err()
            {
                return;
            }
        }
    }

    /// Get ready to reach `url` for `purpose`: wait for its PAC answer and, for a measured
    /// choice not yet measured on this network, for the probes. At most a few seconds.
    /// Optional: the client factory works without it, deciding with what is known.
    pub async fn prepare(&self, purpose: Purpose, url: &Url) {
        self.prepare_pac(purpose, url).await;
        if let Resolution::Choice(choice) = self.resolution(purpose, url) {
            let key = DestKey::new(purpose, url, &choice.proxy.display());
            if choice.policy == ChoicePolicy::Smart
                && measured_purpose(purpose)
                && self.plan().settings.probe
                && self.inner.selector.claim_probe(&key)
            {
                let probe = self.probe_choice(purpose, url, &choice.proxy, &key);
                let _ = tokio::time::timeout(PROBE_TIMEOUT, probe).await;
            }
        }
    }

    /// Probe both routes of `url` now (when it has a choice) and give the route that
    /// follows: what the connection test reports.
    pub async fn measure(&self, purpose: Purpose, url: &Url) -> RouteDecision {
        self.prepare_pac(purpose, url).await;
        if let Resolution::Choice(choice) = self.resolution(purpose, url) {
            let usable = choice.policy != ChoicePolicy::ProxyOnly
                && measured_purpose(purpose)
                && !self.keeps_credentials_off(purpose, url, &choice.proxy)
                && (purpose != Purpose::Relay || choice.proxy.speaks_connect());
            if usable {
                let key = DestKey::new(purpose, url, &choice.proxy.display());
                self.probe_choice(purpose, url, &choice.proxy, &key).await;
            }
        }
        self.route(purpose, url)
    }

    /// An `http://` OpenList request through a proxy on another machine would carry the
    /// account's credentials in clear text: such a request is refused, never measured or
    /// moved.
    fn keeps_credentials_off(&self, purpose: Purpose, url: &Url, proxy: &ProxyEndpoint) -> bool {
        purpose == Purpose::OpenList && url.scheme() == "http" && !proxy.is_loopback()
    }

    /// Decide the route of one connection to `url` for `purpose`.
    pub(crate) fn decide(&self, purpose: Purpose, url: &Url) -> Decided {
        if purpose == Purpose::Relay {
            let (relay, choice) = self.relay_decide(Some(url));
            return Decided {
                decision: relay_as_route(&relay),
                choice,
            };
        }
        let fixed = |decision| Decided {
            decision,
            choice: None,
        };
        let mut choice = match self.resolution(purpose, url) {
            Resolution::Fixed(decision) => return fixed(decision),
            Resolution::Choice(choice) => choice,
        };
        if choice.policy == ChoicePolicy::Smart && !measured_purpose(purpose) {
            // A host from a share link is not one of Lightning's services: nothing is sent
            // to it to measure, and the proxy the user set is left only when it fails.
            choice.policy = ChoicePolicy::PreferProxy;
        }
        if self.keeps_credentials_off(purpose, url, &choice.proxy) {
            return fixed(RouteDecision::via(
                &choice.proxy,
                choice.origin,
                choice.reason,
            ));
        }
        let key = DestKey::new(purpose, url, &choice.proxy.display());
        self.maybe_probe(purpose, url, &choice.proxy, &key, choice.policy);
        let (candidate, reason) = self.inner.selector.pick(&key, choice.policy);
        let decision = match candidate {
            Candidate::Proxy => RouteDecision::via(
                &choice.proxy,
                choice.origin,
                reason.unwrap_or(choice.reason),
            ),
            Candidate::Direct => RouteDecision::direct(reason.unwrap_or(RouteReason::Measured)),
        };
        Decided {
            decision,
            choice: Some((key, candidate)),
        }
    }

    /// Start background probes of a measured choice not yet measured on this network.
    fn maybe_probe(
        &self,
        purpose: Purpose,
        url: &Url,
        proxy: &ProxyEndpoint,
        key: &DestKey,
        policy: ChoicePolicy,
    ) {
        if policy != ChoicePolicy::Smart || !self.plan().settings.probe {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if !self.inner.selector.claim_probe(key) {
            return;
        }
        let env = self.clone();
        let (url, proxy, key) = (url.clone(), proxy.clone(), key.clone());
        runtime.spawn(async move { env.probe_choice(purpose, &url, &proxy, &key).await });
    }

    /// Probe `url` through `proxy` and directly (the direct one a moment later), without
    /// credentials, and note what each found. Any HTTP answer counts as reached.
    async fn probe_choice(
        &self,
        purpose: Purpose,
        url: &Url,
        proxy: &ProxyEndpoint,
        key: &DestKey,
    ) {
        let target = probe_url(purpose, url);
        let via_proxy = self.probe_once(&target, Some(proxy), key, Candidate::Proxy);
        let direct = async {
            tokio::time::sleep(PROBE_STAGGER).await;
            self.probe_once(&target, None, key, Candidate::Direct).await;
        };
        tokio::join!(via_proxy, direct);
    }

    async fn probe_once(
        &self,
        target: &Url,
        proxy: Option<&ProxyEndpoint>,
        key: &DestKey,
        candidate: Candidate,
    ) {
        // As in `http_client`: reqwest has no crypto provider of its own, and a probe can be
        // the first client this process builds.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let builder = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(PROBE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        let builder = match proxy.map(|p| reqwest::Proxy::all(p.to_url())) {
            Some(Ok(proxy)) => builder.proxy(proxy),
            Some(Err(_)) => return,
            None => builder.no_proxy(),
        };
        let Ok(client) = builder.build() else { return };
        let started = Instant::now();
        let ok = client.get(target.clone()).send().await.is_ok();
        self.inner
            .selector
            .observe(key, candidate, ok, started.elapsed(), false);
    }

    /// Note how a connection that [`decide`](Self::decide) routed went.
    pub(crate) fn observe_connection(&self, decided: &Decided, ok: bool, took: Duration) {
        if let Some((key, candidate)) = &decided.choice {
            self.inner.selector.observe(key, *candidate, ok, took, true);
        }
    }

    /// The route of a request to `url` for `purpose`: the plan's answer, settled by
    /// measurement where it is a choice.
    pub fn route(&self, purpose: Purpose, url: &Url) -> RouteDecision {
        self.decide(purpose, url).decision
    }

    /// The route of the relay connection, and what to report its outcome against.
    pub(crate) fn relay_decide(
        &self,
        relay_url: Option<&Url>,
    ) -> (RelayDecision, Option<(DestKey, Candidate)>) {
        let plan = self.plan();
        let relay = |proxy: Option<&ProxyEndpoint>, origin, reason| RelayDecision {
            proxy: proxy.cloned(),
            origin,
            reason,
        };
        if plan.settings.relay == RelayPolicy::Direct {
            return (relay(None, None, RelayReason::ConfiguredDirect), None);
        }
        let Some(url) = relay_url else {
            // "The relay" in general (status): the plan's answer, nothing to measure or ask
            // a PAC script about.
            return (plan.relay_route(None), None);
        };
        let mut choice = match self.resolution(Purpose::Relay, url) {
            Resolution::Fixed(decision) if decision.kind == RouteKind::Blocked => {
                return (relay(None, None, RelayReason::Blocked), None)
            }
            Resolution::Fixed(decision) => return (plan.relay_decision(&decision), None),
            Resolution::Choice(choice) => choice,
        };
        if !choice.proxy.speaks_connect() {
            let reason = if choice.policy == ChoicePolicy::ProxyOnly {
                RelayReason::Blocked
            } else {
                RelayReason::SocksOnly
            };
            return (relay(None, Some(choice.origin), reason), None);
        }
        if plan.settings.relay == RelayPolicy::Proxy && choice.policy == ChoicePolicy::Smart {
            choice.policy = ChoicePolicy::PreferProxy;
        }
        if relay_url.is_none() {
            // "The relay" in general (status): the plan's answer, nothing to measure.
            return (
                relay(Some(&choice.proxy), Some(choice.origin), RelayReason::Proxy),
                None,
            );
        }
        let key = DestKey::new(Purpose::Relay, url, &choice.proxy.display());
        self.maybe_probe(Purpose::Relay, url, &choice.proxy, &key, choice.policy);
        let (candidate, _) = self.inner.selector.pick(&key, choice.policy);
        let decision = match candidate {
            Candidate::Proxy => relay(Some(&choice.proxy), Some(choice.origin), RelayReason::Proxy),
            Candidate::Direct => relay(None, Some(choice.origin), RelayReason::Measured),
        };
        (decision, Some((key, candidate)))
    }

    /// The route of the relay connection.
    pub fn relay_route(&self, relay_url: Option<&Url>) -> RelayDecision {
        self.relay_decide(relay_url).0
    }

    /// Note how a relay connection that [`relay_decide`](Self::relay_decide) routed went.
    pub(crate) fn observe_relay(
        &self,
        choice: &Option<(DestKey, Candidate)>,
        ok: bool,
        took: Duration,
    ) {
        if let Some((key, candidate)) = choice {
            self.inner.selector.observe(key, *candidate, ok, took, true);
        }
    }

    /// Whether a relay connection to `relay_url` through `upstream` (`None`: direct) is
    /// still one of the routes the plan allows. A measured switch does not close a working
    /// connection; a change of settings that rules its route out does.
    pub(crate) fn relay_route_allowed(
        &self,
        relay_url: &Url,
        upstream: Option<&ProxyEndpoint>,
    ) -> bool {
        let plan = self.plan();
        if plan.settings.relay == RelayPolicy::Direct {
            return upstream.is_none();
        }
        match self.resolution(Purpose::Relay, relay_url) {
            Resolution::Fixed(decision) if decision.kind == RouteKind::Blocked => false,
            Resolution::Fixed(decision) => {
                plan.relay_decision(&decision).proxy.as_ref() == upstream
            }
            Resolution::Choice(choice) if !choice.proxy.speaks_connect() => {
                choice.policy != ChoicePolicy::ProxyOnly && upstream.is_none()
            }
            Resolution::Choice(choice) => match upstream {
                Some(proxy) => *proxy == choice.proxy,
                None => choice.policy != ChoicePolicy::ProxyOnly,
            },
        }
    }

    /// Refuse to send credentials to `url` when that would put them unencrypted through a
    /// proxy on another machine: an `http://` server reached through a proxy that is not on
    /// this computer. Over https the tunnel is end-to-end TLS, and direct traffic keeps its
    /// existing rules (Settings warns about plain http).
    pub fn check_credentials(
        &self,
        purpose: Purpose,
        url: &Url,
    ) -> Result<(), CleartextCredentials> {
        match self.route(purpose, url).proxy {
            Some(proxy) if url.scheme() == "http" && !proxy.is_loopback() => {
                Err(CleartextCredentials {
                    proxy: proxy.display(),
                })
            }
            _ => Ok(()),
        }
    }

    /// The HTTP client builder for `purpose`: Lightning's user agent and a proxy decided per
    /// request from the live plan. The local network, this machine and the fake-IP range are
    /// never sent to a proxy. For [`Purpose::OpenList`] (requests with the account's
    /// credentials), an `http://` request that would go through a proxy on another machine
    /// is sent to an address that cannot be connected to, so it fails instead of exposing
    /// them; [`check_credentials`](Self::check_credentials) gives the clear error before.
    /// So is a request a `proxy_only` rule blocks.
    ///
    /// Every new connection first waits briefly for its PAC answer (where a PAC script
    /// decides) and afterwards reports how it went, which settles measured choices and makes
    /// the next connection fall back when the chosen route failed.
    ///
    /// Callers add timeouts, redirect rules and TLS settings; they must not set a proxy of
    /// their own.
    pub fn http_client(&self, purpose: Purpose) -> reqwest::ClientBuilder {
        let env = self.clone();
        let proxy = reqwest::Proxy::custom(move |url| env.client_proxy(purpose, url));
        // reqwest is built without a crypto provider of its own (`rustls-no-provider`): make
        // rustls' *ring* provider the process default first (one that is already installed
        // stays).
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .proxy(proxy)
            .connector_layer(ObserveLayer {
                env: self.clone(),
                purpose,
            })
    }

    /// The proxy a client built by [`http_client`](Self::http_client) for `purpose` uses for
    /// a request to `url` (`None`: direct).
    fn client_proxy(&self, purpose: Purpose, url: &Url) -> Option<Url> {
        // The relay's own traffic goes the way the relay connection does (only through a
        // proxy that can tunnel), so a probe measures the real route.
        let proxy = if purpose == Purpose::Relay {
            let relay = self.relay_route(Some(url));
            if relay.reason == RelayReason::Blocked {
                return Some(refused_proxy());
            }
            relay.proxy?
        } else {
            let decision = self.route(purpose, url);
            if decision.kind == RouteKind::Blocked {
                debug!("a proxy-only rule applies and there is no proxy: not sent");
                return Some(refused_proxy());
            }
            decision.proxy?
        };
        if purpose == Purpose::OpenList && url.scheme() == "http" && !proxy.is_loopback() {
            debug!("refused to send OpenList credentials in clear text through a proxy");
            return Some(refused_proxy());
        }
        Some(proxy.to_url())
    }

    /// Note what the relay tunnel found when it last used a proxy: `None` after a success.
    pub fn record_relay_failure(&self, failure: Option<ProxyFailure>) {
        let mut slot = self
            .inner
            .relay_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *slot != failure {
            *slot = failure;
            drop(slot);
            self.inner.version.send_modify(|v| *v = v.wrapping_add(1));
        }
    }

    /// What Settings shows, for a node on the default relays.
    pub fn status(&self) -> NetworkStatus {
        self.status_for_relay(None)
    }

    /// What Settings shows, for a node whose relay is `relay_url` (a custom relay can be on
    /// the local network or in `no_proxy`, and then goes direct). `None`: any relay.
    pub fn status_for_relay(&self, relay_url: Option<&Url>) -> NetworkStatus {
        let plan = self.plan();
        let effective = plan.effective();
        let relay = self.relay_route(relay_url);
        let relay_failure = self
            .inner
            .relay_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|f| relay.proxy.as_ref().is_some_and(|p| p.display() == f.proxy));
        let pac = plan.deciding_pac();
        let pac_in_use = pac.is_some()
            && sys::PAC_SUPPORTED
            && matches!(
                effective.reason,
                RouteReason::PacPending | RouteReason::PacFailed | RouteReason::Pac
            );
        let effective_kind = if pac_in_use {
            EffectiveProxy::Pac
        } else {
            match effective.origin {
                Some(ProxyOrigin::Manual) | Some(ProxyOrigin::Override) => EffectiveProxy::Manual,
                Some(ProxyOrigin::System(_)) | Some(ProxyOrigin::Env) => EffectiveProxy::System,
                None => EffectiveProxy::Direct,
            }
        };
        let source = match effective.origin {
            Some(ProxyOrigin::System(source)) => Some(source.ui_name().to_owned()),
            Some(ProxyOrigin::Env) => Some("env".to_owned()),
            None if pac_in_use => plan
                .system
                .as_ref()
                .and_then(|s| s.source)
                .map(|s| s.ui_name().to_owned()),
            _ => None,
        };
        NetworkStatus {
            proxy: ProxyStatus {
                mode: plan.settings.mode,
                effective: effective_kind,
                display: (!pac_in_use)
                    .then(|| effective.proxy.as_ref().map(ProxyEndpoint::display))
                    .flatten(),
                source,
                kind: (!pac_in_use)
                    .then(|| effective.proxy.as_ref().map(|p| p.scheme.kind()))
                    .flatten(),
                pac_detected: pac.is_some(),
                reason: effective.reason,
                error_code: relay_failure.map(|f| f.code.to_owned()),
            },
            relay: RelayStatus {
                route: match (relay.reason, relay.proxy.is_some()) {
                    (RelayReason::Blocked, _) => RouteKind::Blocked,
                    (_, true) => RouteKind::Proxy,
                    (_, false) => RouteKind::Direct,
                },
                reason: relay.reason,
                display: relay.proxy.as_ref().map(ProxyEndpoint::display),
            },
            p2p_direct: plan.settings.p2p_direct,
            restart_required: false,
            tun: plan.tun.clone(),
        }
    }

    /// What diagnostics may show about the network environment: no credentials, no host
    /// names other than proxies on this machine, no addresses.
    pub fn diagnostics(&self) -> NetDiagnostics {
        let plan = self.plan();
        let mut status = self.status();
        status.proxy.display = status.proxy.display.map(|d| redact_proxy(&d));
        status.relay.display = status.relay.display.map(|d| redact_proxy(&d));
        status.tun.interface = status.tun.interface.map(|name| {
            if crate::tun::is_generic_interface_name(&name) {
                name
            } else {
                "<interface>".to_owned()
            }
        });
        NetDiagnostics {
            status,
            system_source: plan.system.as_ref().and_then(|s| s.source),
            env_proxy_set: plan.env.is_active(),
            pac_supported: sys::PAC_SUPPORTED,
            rules: plan.settings.rules.len(),
            probe: plan.settings.probe,
            tun_signals: *self
                .inner
                .tun_signals
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            choices: self.inner.selector.report(),
        }
    }

    /// Keep the system snapshot and the TUN state current: read them again when the system
    /// reports a change (macOS, Windows), when the network changes, and on a timer. Stops
    /// when the returned handle is dropped. Does nothing for an environment that does not
    /// read the system.
    pub fn spawn_watcher(&self) -> WatcherHandle {
        if !self.inner.reads_os {
            return WatcherHandle(None);
        }
        let env = self.clone();
        let task = tokio::spawn(async move {
            env.check_tun().await;
            let mut native = sys::native_change_notifier();
            let monitor = netwatch::netmon::Monitor::new().await.ok();
            let mut interfaces = monitor.as_ref().map(|m| m.interface_state());
            let poll = if native.is_some() {
                POLL_WITH_NOTIFICATION
            } else {
                POLL_WITHOUT_NOTIFICATION
            };
            let mut ticker = tokio::time::interval(poll);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                let mut network_changed = false;
                tokio::select! {
                    changed = next_native(&mut native), if native.is_some() => {
                        if !changed {
                            native = None;
                        }
                    }
                    changed = next_interfaces(&mut interfaces), if interfaces.is_some() => {
                        if !changed {
                            interfaces = None;
                        }
                        network_changed = true;
                    }
                    _ = ticker.tick() => { network_changed = true; }
                }
                tokio::time::sleep(SETTLE).await;
                let refreshing = env.clone();
                let _ = tokio::task::spawn_blocking(move || refreshing.refresh()).await;
                if network_changed {
                    env.check_tun().await;
                }
            }
        });
        WatcherHandle(Some(task))
    }
}

/// Lightning's own services, whose routes are measured with probes: not link downloads
/// (someone else's server) nor probes of no particular service.
fn measured_purpose(purpose: Purpose) -> bool {
    matches!(
        purpose,
        Purpose::OpenList | Purpose::Relay | Purpose::Updater | Purpose::Telemetry
    )
}

/// A relay route as a route.
fn relay_as_route(relay: &RelayDecision) -> RouteDecision {
    let reason = match relay.reason {
        RelayReason::LocalRelay => return RouteDecision::lan(),
        RelayReason::Blocked => return RouteDecision::blocked(),
        RelayReason::Proxy => match relay.origin {
            Some(ProxyOrigin::Manual) => RouteReason::Manual,
            Some(ProxyOrigin::Override) => RouteReason::ServiceOverride,
            Some(ProxyOrigin::Env) => RouteReason::Env,
            Some(ProxyOrigin::System(_)) | None => RouteReason::System,
        },
        RelayReason::ConfiguredDirect => RouteReason::RelayDirect,
        RelayReason::NoProxy => RouteReason::NoProxy,
        RelayReason::SocksOnly => RouteReason::SocksOnly,
        RelayReason::Tun => RouteReason::Tun,
        RelayReason::Measured => RouteReason::Measured,
    };
    match (&relay.proxy, relay.origin) {
        (Some(proxy), Some(origin)) => RouteDecision::via(proxy, origin, reason),
        _ => RouteDecision::direct(reason),
    }
}

/// What a probe of `url` asks for: the relay's `/ping`, else the root of the server.
fn probe_url(purpose: Purpose, url: &Url) -> Url {
    let mut target = url.clone();
    target.set_query(None);
    target.set_fragment(None);
    let _ = target.set_username("");
    let _ = target.set_password(None);
    if purpose == Purpose::Relay {
        target.set_path("/");
        target.join(RELAY_PROBE_PATH).unwrap_or(target)
    } else {
        target.set_path("/");
        target
    }
}

/// A proxy as diagnostics show it: `host:port` on this machine, else only the port.
fn redact_proxy(display: &str) -> String {
    let (host, port) = display.rsplit_once(':').unwrap_or((display, ""));
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let local = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if local {
        display.to_owned()
    } else {
        format!("<remote>:{port}")
    }
}

async fn next_native(native: &mut Option<watch::Receiver<u64>>) -> bool {
    match native {
        Some(rx) => rx.changed().await.is_ok(),
        None => std::future::pending().await,
    }
}

async fn next_interfaces(
    interfaces: &mut Option<n0_watcher::Direct<netwatch::netmon::State>>,
) -> bool {
    use n0_watcher::Watcher as _;
    match interfaces {
        Some(watcher) => watcher.updated().await.is_ok(),
        None => std::future::pending().await,
    }
}

/// An address no connection can be made to: where a request goes that must not be sent.
fn refused_proxy() -> Url {
    Url::parse("http://0.0.0.0:0").expect("a valid URL")
}

/// Stops the watcher when dropped.
#[derive(Debug)]
pub struct WatcherHandle(Option<tokio::task::JoinHandle<()>>);

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

/// What Settings shows about the network. Serialized for the desktop app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkStatus {
    pub proxy: ProxyStatus,
    /// How the P2P relay connection goes.
    pub relay: RelayStatus,
    /// Direct UDP paths are tried (`network.proxy.p2p_direct`, as set).
    pub p2p_direct: bool,
    /// A setting that only takes effect when the app starts again (`p2p_direct`) was
    /// changed. Set by the service, which knows what its endpoint was built with.
    pub restart_required: bool,
    /// A proxy app in TUN mode, and whether it lets the local network through.
    pub tun: TunState,
}

/// The proxy that applies to Lightning's internet traffic in general (a per-service
/// override is not shown here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyStatus {
    pub mode: ProxyMode,
    pub effective: EffectiveProxy,
    /// The proxy as `host:port`; never credentials. `None` for PAC (it decides per host).
    pub display: Option<String>,
    /// Where a system proxy comes from: `macos`, `windows`, `env` or `desktop`.
    pub source: Option<String>,
    pub kind: Option<ProxyKind>,
    /// The system names an automatic configuration (PAC / WPAD). On macOS and Windows it
    /// is used (`effective = "pac"`); where the system cannot run it (Linux) traffic goes
    /// direct or through the fixed proxy of the same settings.
    pub pac_detected: bool,
    /// Why general traffic goes the way it does (`RouteReason`, snake_case).
    pub reason: RouteReason,
    /// The relay tunnel could not use the proxy: `proxy_unreachable` or `proxy_refused`.
    pub error_code: Option<String>,
}

/// Which proxy, if any, is in effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveProxy {
    Direct,
    /// From the system settings or the environment (see `source`).
    System,
    /// The system's automatic configuration (PAC / WPAD), per destination.
    Pac,
    /// Lightning's own proxy.
    Manual,
}

/// How the relay connection goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayStatus {
    /// `direct`, `proxy` or `blocked`.
    pub route: RouteKind,
    pub reason: RelayReason,
    /// The proxy as `host:port`, when it goes through one.
    pub display: Option<String>,
}

/// The network environment in a diagnostics export.
#[derive(Debug, Clone, Serialize)]
pub struct NetDiagnostics {
    /// The status, with proxies on other machines shown by port only.
    pub status: NetworkStatus,
    pub system_source: Option<ProxySource>,
    pub env_proxy_set: bool,
    pub pac_supported: bool,
    /// How many per-destination rules are set.
    pub rules: usize,
    pub probe: bool,
    pub tun_signals: TunSignals,
    /// The measured choices, by kind of service (no host names).
    pub choices: Vec<ChoiceReport>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::ProxySource;

    fn system(proxy: &str) -> SystemProxySnapshot {
        let ep = ProxyEndpoint::parse(proxy).unwrap();
        SystemProxySnapshot {
            source: Some(ProxySource::WinInet),
            http: Some(ep.clone()),
            https: Some(ep),
            ..SystemProxySnapshot::none()
        }
    }

    #[test]
    fn changes_are_announced_once() {
        let env = NetEnv::with_settings(ProxySettings::automatic());
        let mut rx = env.subscribe();
        assert!(env.set_system_snapshot(Some(system("http://127.0.0.1:7890"))));
        assert!(rx.has_changed().unwrap());
        rx.mark_unchanged();
        assert!(!env.set_system_snapshot(Some(system("http://127.0.0.1:7890"))));
        assert!(!rx.has_changed().unwrap());
        assert!(
            !env.refresh(),
            "a detached environment never reads the system"
        );
    }

    #[test]
    fn status_names_the_proxy_without_credentials() {
        let env = NetEnv::with_settings(ProxySettings::automatic());
        let status = env.status();
        assert_eq!(status.proxy.effective, EffectiveProxy::Direct);
        assert_eq!(status.relay.reason, RelayReason::NoProxy);

        env.set_system_snapshot(Some(system("http://user:secret@127.0.0.1:7890")));
        let status = env.status();
        assert_eq!(status.proxy.effective, EffectiveProxy::System);
        assert_eq!(status.proxy.source.as_deref(), Some("windows"));
        assert_eq!(status.proxy.display.as_deref(), Some("127.0.0.1:7890"));
        assert_eq!(status.relay.route, RouteKind::Proxy);
        let json = serde_json::to_string(&status).unwrap();
        assert!(!json.contains("secret"), "{json}");

        env.record_relay_failure(Some(ProxyFailure {
            code: "proxy_unreachable",
            proxy: "127.0.0.1:7890".into(),
        }));
        assert_eq!(
            env.status().proxy.error_code.as_deref(),
            Some("proxy_unreachable")
        );
        env.record_relay_failure(None);
        assert_eq!(env.status().proxy.error_code, None);
    }

    #[test]
    fn credentials_are_refused_in_clear_text_through_a_remote_proxy() {
        let mut settings = ProxySettings::automatic();
        settings.mode = ProxyMode::Manual;
        settings.manual = Some(ProxyEndpoint::parse("http://proxy.example:3128").unwrap());
        let env = NetEnv::with_settings(settings.clone());
        let plain = Url::parse("http://openlist.example.com/dav").unwrap();
        let tls = Url::parse("https://openlist.example.com/dav").unwrap();
        let lan = Url::parse("http://192.168.1.9:5244/dav").unwrap();
        let err = env
            .check_credentials(Purpose::OpenList, &plain)
            .unwrap_err();
        assert_eq!(err.proxy, "proxy.example:3128");
        assert!(env.check_credentials(Purpose::OpenList, &tls).is_ok());
        assert!(env.check_credentials(Purpose::OpenList, &lan).is_ok());
        // A proxy on this machine never carries anything off it unencrypted.
        settings.manual = Some(ProxyEndpoint::parse("http://127.0.0.1:7890").unwrap());
        env.set_settings(settings);
        assert!(env.check_credentials(Purpose::OpenList, &plain).is_ok());
    }

    #[test]
    fn only_requests_with_credentials_are_kept_off_a_remote_proxy() {
        let mut settings = ProxySettings::automatic();
        settings.mode = ProxyMode::Manual;
        settings.manual = Some(ProxyEndpoint::parse("http://proxy.example:3128").unwrap());
        let env = NetEnv::with_settings(settings.clone());
        let plain = Url::parse("http://openlist.example.com/dav").unwrap();
        let tls = Url::parse("https://openlist.example.com/dav").unwrap();
        let proxy = Url::parse("http://proxy.example:3128").unwrap();
        assert_eq!(
            env.client_proxy(Purpose::OpenList, &plain),
            Some(refused_proxy())
        );
        assert_eq!(
            env.client_proxy(Purpose::OpenList, &tls),
            Some(proxy.clone())
        );
        // Requests without credentials (an OpenList account without any, link downloads)
        // take the proxy over plain http.
        assert_eq!(
            env.client_proxy(Purpose::CloudDownload, &plain),
            Some(proxy)
        );
        settings.manual = Some(ProxyEndpoint::parse("http://127.0.0.1:7890").unwrap());
        env.set_settings(settings);
        assert_eq!(
            env.client_proxy(Purpose::OpenList, &plain),
            Some(Url::parse("http://127.0.0.1:7890").unwrap())
        );
    }

    #[test]
    fn the_status_follows_a_custom_relay() {
        let mut settings = ProxySettings::automatic();
        settings.mode = ProxyMode::Manual;
        settings.manual = Some(ProxyEndpoint::parse("http://127.0.0.1:7890").unwrap());
        settings.no_proxy = crate::BypassList::from_entries(&["relay.corp.example"]);
        let env = NetEnv::with_settings(settings);
        assert_eq!(env.status().relay.route, RouteKind::Proxy);
        let own = Url::parse("https://relay.corp.example/").unwrap();
        let status = env.status_for_relay(Some(&own));
        assert_eq!(status.relay.route, RouteKind::Direct);
        assert_eq!(status.relay.display, None);
        let lan = Url::parse("https://192.168.1.2:3340/").unwrap();
        assert_eq!(
            env.status_for_relay(Some(&lan)).relay.reason,
            RelayReason::LocalRelay
        );
    }
}
