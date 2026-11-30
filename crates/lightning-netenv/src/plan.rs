//! The proxy plan: Lightning's settings and the snapshots, resolved into a route for every
//! destination.
//!
//! Precedence, highest first (docs/proxy-and-routes.md §3, §5):
//! 0. This machine, the local network and the fake-IP range: always direct.
//! 1. Per-destination rules (`network.proxy.rules`), the first that matches.
//! 2. `network.proxy.no_proxy`: direct.
//! 3. Lightning's own proxy (`network.proxy.mode = "manual"`).
//! 4. The per-purpose override (`openlist.proxy_url`, `updater.proxy_url`).
//! 5. `off`: direct. `auto` with a proxy app in TUN mode: direct (the app routes it; an
//!    explicit proxy on top would go through it twice).
//! 6. The operating system's settings (a PAC script first, where the system names one).
//! 7. The environment variables.
//! 8. Direct.
//!
//! On Linux, and for the CLI, the environment comes before the operating system.
//!
//! The plan itself is pure: in `auto` mode a system proxy is a *choice* between it and
//! direct ([`Resolution::Choice`]), which [`NetEnv`](crate::NetEnv) settles by measurement
//! (crate::select), and PAC answers come from the environment's cache.

use crate::bypass::{is_never_proxied, BypassList};
use crate::endpoint::ProxyEndpoint;
use crate::snapshot::{PacSource, ProxySource, SystemProxySnapshot};
use crate::tun::TunState;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;
use url::Url;

/// What Lightning's network traffic is for. Each HTTP client is built for one purpose, and
/// the per-purpose overrides apply by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// The user's OpenList server: WebDAV and the API, with the account's credentials.
    OpenList,
    /// A download address from a share link (no credentials). Follows the OpenList override.
    CloudDownload,
    /// Update checks and downloads (the desktop shell's updater).
    Updater,
    /// Anonymous usage statistics (off by default).
    Telemetry,
    /// The iroh relay connection, its HTTPS probes and the pkarr lookups.
    Relay,
    /// The connection test in Settings. Routed like the purpose it tests; this one is for
    /// probes of no particular service.
    Probe,
}

impl Purpose {
    /// The purpose whose override this one follows.
    pub(crate) fn override_key(self) -> Purpose {
        match self {
            Self::CloudDownload => Self::OpenList,
            other => other,
        }
    }
}

/// `network.proxy.mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// The system's proxy when there is one (chosen per destination against direct, by
    /// measurement), else the environment's, else direct. Under a proxy app in TUN mode:
    /// direct, through the app.
    #[default]
    Auto,
    /// Always the system's proxy settings (then the environment where that comes first).
    System,
    /// Lightning's own proxy (`manual_url`) for everything that is not local.
    Manual,
    /// Direct, whatever the system says. Per-purpose overrides and rules still apply.
    Off,
}

/// `network.proxy.relay`: how the relay connection goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayPolicy {
    /// Through the proxy the plan gives for https destinations when that is an HTTP(S)
    /// proxy; direct otherwise.
    #[default]
    Auto,
    /// Always direct.
    Direct,
    /// Through the proxy; direct while there is none. Refused in Settings when the only
    /// proxy is SOCKS (the relay connection needs `CONNECT`).
    Proxy,
}

/// What a per-destination rule does (`network.proxy.rules[].mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleMode {
    /// Always direct.
    Direct,
    /// Through the proxy (Lightning's own, else the per-service one, else the system's);
    /// direct when that proxy fails or there is none.
    Proxy,
    /// Through the proxy, never direct: with no proxy, or while it fails, nothing is sent.
    /// For destinations where a direct connection would reveal what the user wants hidden.
    ProxyOnly,
    /// Chosen by measurement between the proxy and direct.
    Auto,
}

/// What a per-destination rule applies to (`network.proxy.rules[].match`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RuleTarget {
    /// `openlist`: the OpenList server, and link downloads.
    OpenList,
    /// `updater`.
    Updater,
    /// `telemetry`.
    Telemetry,
    /// `relay` (every relay) or `relay:<url>` (the relay on that host).
    Relay(Option<String>),
    /// `host:<suffix>`: that host and its subdomains, for any purpose.
    Host(String),
}

/// A per-destination rule could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "a rule matches `openlist`, `updater`, `telemetry`, `relay`, `relay:<url>` or `host:<suffix>`"
)]
pub struct RuleError;

/// One per-destination rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RouteRule {
    pub target: RuleTarget,
    pub mode: RuleMode,
}

impl RouteRule {
    /// A rule from its `match` text and its mode.
    pub fn parse(target: &str, mode: RuleMode) -> Result<Self, RuleError> {
        let target = target.trim();
        let parsed = match target.to_ascii_lowercase().as_str() {
            "openlist" => RuleTarget::OpenList,
            "updater" => RuleTarget::Updater,
            "telemetry" => RuleTarget::Telemetry,
            "relay" => RuleTarget::Relay(None),
            other => {
                if let Some(url) = other.strip_prefix("relay:") {
                    let host = Url::parse(url.trim())
                        .ok()
                        .and_then(|u| u.host_str().map(normalized_host))
                        .filter(|h| !h.is_empty())
                        .ok_or(RuleError)?;
                    RuleTarget::Relay(Some(host))
                } else if let Some(suffix) = other.strip_prefix("host:") {
                    let suffix = normalized_host(suffix.trim().trim_start_matches('.'));
                    if suffix.is_empty() || suffix.contains(['/', ':', ' ']) {
                        return Err(RuleError);
                    }
                    RuleTarget::Host(suffix)
                } else {
                    return Err(RuleError);
                }
            }
        };
        Ok(Self {
            target: parsed,
            mode,
        })
    }

    fn matches(&self, purpose: Purpose, url: &Url) -> bool {
        let host = url.host_str().map(normalized_host).unwrap_or_default();
        match &self.target {
            RuleTarget::OpenList => matches!(purpose, Purpose::OpenList | Purpose::CloudDownload),
            RuleTarget::Updater => purpose == Purpose::Updater,
            RuleTarget::Telemetry => purpose == Purpose::Telemetry,
            RuleTarget::Relay(None) => purpose == Purpose::Relay,
            RuleTarget::Relay(Some(relay)) => purpose == Purpose::Relay && host == *relay,
            RuleTarget::Host(suffix) => {
                host == *suffix
                    || host
                        .strip_suffix(suffix.as_str())
                        .is_some_and(|rest| rest.ends_with('.'))
            }
        }
    }
}

fn normalized_host(host: &str) -> String {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Lightning's proxy settings, as the plan takes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    /// Used when `mode` is `Manual`, and by rules that ask for a proxy.
    pub manual: Option<ProxyEndpoint>,
    /// Per-purpose proxies (`openlist.proxy_url`, `updater.proxy_url`).
    pub overrides: BTreeMap<Purpose, ProxyEndpoint>,
    pub relay: RelayPolicy,
    /// Extra destinations that go direct.
    pub no_proxy: BypassList,
    /// The environment variables come before the system settings (always on Linux).
    pub env_first: bool,
    /// Try direct UDP paths (hole punching). Off: relay only.
    pub p2p_direct: bool,
    /// Per-destination rules, the first that matches wins.
    pub rules: Vec<RouteRule>,
    /// Background probes may measure the choices (`network.proxy.probe`). Off: a choice is
    /// only revised when real traffic fails.
    pub probe: bool,
    /// How long a measured choice is kept for a network (`network.proxy.cache_ttl_secs`).
    pub cache_ttl: Duration,
}

/// How long a measured choice is kept by default: six hours.
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(6 * 60 * 60);

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            mode: ProxyMode::Auto,
            manual: None,
            overrides: BTreeMap::new(),
            relay: RelayPolicy::Auto,
            no_proxy: BypassList::default(),
            env_first: false,
            p2p_direct: false,
            rules: Vec::new(),
            probe: true,
            cache_ttl: DEFAULT_CACHE_TTL,
        }
    }
}

impl ProxySettings {
    /// The defaults: automatic, direct UDP allowed.
    pub fn automatic() -> Self {
        Self {
            p2p_direct: true,
            env_first: cfg!(not(any(target_os = "macos", windows))),
            ..Self::default()
        }
    }

    /// Never a proxy, for anything.
    pub fn off() -> Self {
        Self {
            mode: ProxyMode::Off,
            p2p_direct: true,
            ..Self::default()
        }
    }
}

/// How a destination is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    /// This machine or the local network: always direct, never a proxy.
    Lan,
    /// Directly (which, under a proxy app in TUN mode, means through its interface).
    Direct,
    /// Through a proxy.
    Proxy,
    /// Not at all: a `proxy_only` rule applies and no proxy is available. Nothing is sent.
    Blocked,
}

/// Why a destination is reached the way it is. Stable snake_case codes for the UI to
/// translate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteReason {
    /// This machine, the local network or a fake IP: never a proxy.
    Local,
    /// `network.proxy.no_proxy` names it.
    NoProxyList,
    /// A `direct` rule.
    RuleDirect,
    /// A `proxy` rule.
    RuleProxy,
    /// A `proxy_only` rule (with no proxy: blocked).
    RuleProxyOnly,
    /// Lightning's own proxy (`manual`).
    Manual,
    /// The service's own proxy (`openlist.proxy_url`, `updater.proxy_url`).
    ServiceOverride,
    /// `mode = "off"`.
    Off,
    /// The system's proxy settings.
    System,
    /// The proxy environment variables.
    Env,
    /// The system's automatic configuration (PAC / WPAD) said so.
    Pac,
    /// The automatic configuration is still being read: direct (or the fixed system proxy)
    /// for now.
    PacPending,
    /// The automatic configuration could not be read or run.
    PacFailed,
    /// The exceptions of the system's settings (or of `NO_PROXY`) name it.
    SourceException,
    /// A proxy app in TUN mode routes Lightning's traffic: no explicit proxy on top.
    Tun,
    /// No proxy is set anywhere.
    NoProxy,
    /// Measured: this route was faster or more reliable than the other.
    Measured,
    /// The other route failed moments ago.
    Fallback,
    /// The relay connection: `network.proxy.relay = "direct"`.
    RelayDirect,
    /// The relay connection: the proxy is SOCKS, which cannot carry it, so it goes direct.
    SocksOnly,
}

/// Which setting a proxy came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyOrigin {
    Manual,
    Override,
    System(ProxySource),
    Env,
}

impl ProxyOrigin {
    fn reason(self) -> RouteReason {
        match self {
            Self::Manual => RouteReason::Manual,
            Self::Override => RouteReason::ServiceOverride,
            Self::System(_) => RouteReason::System,
            Self::Env => RouteReason::Env,
        }
    }
}

/// The route for one destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteDecision {
    pub kind: RouteKind,
    pub proxy: Option<ProxyEndpoint>,
    pub origin: Option<ProxyOrigin>,
    pub reason: RouteReason,
}

impl RouteDecision {
    pub(crate) fn lan() -> Self {
        Self {
            kind: RouteKind::Lan,
            proxy: None,
            origin: None,
            reason: RouteReason::Local,
        }
    }

    pub(crate) fn direct(reason: RouteReason) -> Self {
        Self {
            kind: RouteKind::Direct,
            proxy: None,
            origin: None,
            reason,
        }
    }

    pub(crate) fn blocked() -> Self {
        Self {
            kind: RouteKind::Blocked,
            proxy: None,
            origin: None,
            reason: RouteReason::RuleProxyOnly,
        }
    }

    pub(crate) fn via(proxy: &ProxyEndpoint, origin: ProxyOrigin, reason: RouteReason) -> Self {
        Self {
            kind: RouteKind::Proxy,
            proxy: Some(proxy.clone()),
            origin: Some(origin),
            reason,
        }
    }

    pub fn is_proxy(&self) -> bool {
        self.kind == RouteKind::Proxy
    }
}

/// How a choice between a proxy and direct may be settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChoicePolicy {
    /// By measurement (`auto`), the proxy first until measured.
    Smart,
    /// The proxy; direct only while the proxy fails (a `proxy` rule).
    PreferProxy,
    /// The proxy, or nothing (a `proxy_only` rule).
    ProxyOnly,
}

/// A destination that may go through `proxy` or direct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub proxy: ProxyEndpoint,
    pub origin: ProxyOrigin,
    pub policy: ChoicePolicy,
    /// Why the proxy is a candidate.
    pub reason: RouteReason,
}

/// The plan's answer for a destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// Settled.
    Fixed(RouteDecision),
    /// The proxy or direct, settled by [`NetEnv`](crate::NetEnv).
    Choice(Choice),
}

impl Resolution {
    /// The answer before anything is measured: the proxy of a choice.
    pub fn default_decision(&self) -> RouteDecision {
        match self {
            Self::Fixed(decision) => decision.clone(),
            Self::Choice(choice) => RouteDecision::via(&choice.proxy, choice.origin, choice.reason),
        }
    }
}

/// What an automatic configuration (PAC script) says for a destination.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PacAnswer {
    Direct,
    Proxy(ProxyEndpoint),
}

/// The environment's cached PAC answer for a destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PacLookup {
    Answer(PacAnswer),
    /// Not evaluated yet.
    Pending,
    /// The script could not be fetched or run.
    Failed,
}

/// Why the relay connection goes the way it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayReason {
    /// Through the proxy the plan gives for https.
    Proxy,
    /// `network.proxy.relay = "direct"`.
    ConfiguredDirect,
    /// No proxy applies.
    NoProxy,
    /// The proxy that applies is SOCKS, which cannot carry the relay connection.
    SocksOnly,
    /// The relay is on the local network.
    LocalRelay,
    /// A proxy app in TUN mode carries the relay connection.
    Tun,
    /// Measured: direct was faster or more reliable than the proxy (or the proxy failed).
    Measured,
    /// A `proxy_only` rule applies and no proxy can carry the relay connection: none is
    /// made.
    Blocked,
}

/// The route of the relay connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayDecision {
    pub proxy: Option<ProxyEndpoint>,
    pub origin: Option<ProxyOrigin>,
    pub reason: RelayReason,
}

/// Settings and snapshots, resolved. Immutable: a change makes a new plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyPlan {
    pub settings: ProxySettings,
    /// The operating system's settings (`None`: not read, as for tests and standalone use).
    pub system: Option<SystemProxySnapshot>,
    /// The environment variables.
    pub env: SystemProxySnapshot,
    /// What the TUN checks found.
    pub tun: TunState,
}

/// A relay address stands for every relay when the plan is asked about "the relay".
const ANY_RELAY: &str = "https://relay.invalid/";

impl ProxyPlan {
    pub fn new(
        settings: ProxySettings,
        system: Option<SystemProxySnapshot>,
        env: SystemProxySnapshot,
    ) -> Self {
        Self {
            settings,
            system,
            env,
            tun: TunState::default(),
        }
    }

    /// The snapshots in the order they are asked, the higher first: those that set a proxy
    /// or name an automatic configuration.
    fn sources(&self) -> Vec<(&SystemProxySnapshot, ProxyOrigin)> {
        let system = self.system.as_ref().and_then(|s| {
            let source = s.source?;
            Some((s, ProxyOrigin::System(source)))
        });
        let env = (self.env.is_active() || !self.env.bypass.is_empty())
            .then_some((&self.env, ProxyOrigin::Env));
        let mut order: Vec<_> = if self.settings.env_first {
            env.into_iter().chain(system).collect()
        } else {
            system.into_iter().chain(env).collect()
        };
        order.retain(|(s, _)| s.is_active() || s.pac.is_some());
        order
    }

    /// The automatic configuration that decides for general traffic, if any.
    pub fn deciding_pac(&self) -> Option<&PacSource> {
        self.sources()
            .into_iter()
            .next()
            .and_then(|(s, _)| s.pac.as_ref())
    }

    /// The proxy a rule that asks for one takes: Lightning's own, else the service's, else
    /// the first source's (PAC answers included).
    fn rule_proxy(
        &self,
        purpose: Purpose,
        url: &Url,
        pac: &dyn Fn(&PacSource, &Url) -> PacLookup,
    ) -> Option<(ProxyEndpoint, ProxyOrigin)> {
        if let Some(manual) = &self.settings.manual {
            return Some((manual.clone(), ProxyOrigin::Manual));
        }
        if let Some(over) = self.settings.overrides.get(&purpose.override_key()) {
            return Some((over.clone(), ProxyOrigin::Override));
        }
        let (source, origin) = self.sources().into_iter().next()?;
        if let Some(src) = &source.pac {
            if let PacLookup::Answer(PacAnswer::Proxy(proxy)) = pac(src, url) {
                return Some((proxy, origin));
            }
        }
        source
            .endpoint_for(url.scheme())
            .map(|proxy| (proxy.clone(), origin))
    }

    /// The proxy a rule asks for may still come from a PAC answer not read yet.
    fn rule_pac_pending(&self, url: &Url, pac: &dyn Fn(&PacSource, &Url) -> PacLookup) -> bool {
        self.sources()
            .into_iter()
            .next()
            .and_then(|(source, _)| source.pac.as_ref())
            .is_some_and(|src| pac(src, url) == PacLookup::Pending)
    }

    /// The plan's answer for a request to `url` made for `purpose`; `pac` gives the cached
    /// PAC answers.
    pub fn resolve(
        &self,
        purpose: Purpose,
        url: &Url,
        pac: &dyn Fn(&PacSource, &Url) -> PacLookup,
    ) -> Resolution {
        use Resolution::Fixed;
        if is_never_proxied(url) {
            return Fixed(RouteDecision::lan());
        }
        if let Some(rule) = self.settings.rules.iter().find(|r| r.matches(purpose, url)) {
            let (policy, reason) = match rule.mode {
                RuleMode::Direct => return Fixed(RouteDecision::direct(RouteReason::RuleDirect)),
                RuleMode::Proxy => (ChoicePolicy::PreferProxy, RouteReason::RuleProxy),
                RuleMode::ProxyOnly => (ChoicePolicy::ProxyOnly, RouteReason::RuleProxyOnly),
                RuleMode::Auto => (ChoicePolicy::Smart, RouteReason::Measured),
            };
            return match self.rule_proxy(purpose, url, pac) {
                Some((proxy, origin)) => Resolution::Choice(Choice {
                    proxy,
                    origin,
                    policy,
                    reason: if rule.mode == RuleMode::Auto {
                        origin.reason()
                    } else {
                        reason
                    },
                }),
                // No proxy yet because the PAC answer is still being read: say so, so that
                // the client factory and the relay tunnel wait for it rather than block (or
                // go direct) the first connection.
                None => match (rule.mode, self.rule_pac_pending(url, pac)) {
                    (RuleMode::ProxyOnly, true) => Fixed(RouteDecision {
                        reason: RouteReason::PacPending,
                        ..RouteDecision::blocked()
                    }),
                    (RuleMode::ProxyOnly, false) => Fixed(RouteDecision::blocked()),
                    (_, true) => Fixed(RouteDecision::direct(RouteReason::PacPending)),
                    (_, false) => Fixed(RouteDecision::direct(RouteReason::NoProxy)),
                },
            };
        }
        if self.settings.no_proxy.matches(url) {
            return Fixed(RouteDecision::direct(RouteReason::NoProxyList));
        }
        if self.settings.mode == ProxyMode::Manual {
            if let Some(manual) = &self.settings.manual {
                return Fixed(RouteDecision::via(
                    manual,
                    ProxyOrigin::Manual,
                    RouteReason::Manual,
                ));
            }
        }
        if let Some(over) = self.settings.overrides.get(&purpose.override_key()) {
            return Fixed(RouteDecision::via(
                over,
                ProxyOrigin::Override,
                RouteReason::ServiceOverride,
            ));
        }
        if matches!(self.settings.mode, ProxyMode::Off | ProxyMode::Manual) {
            // Manual without an address (Settings refuses that) behaves like off.
            return Fixed(RouteDecision::direct(RouteReason::Off));
        }
        if self.settings.mode == ProxyMode::Auto && self.tun.detected {
            return Fixed(RouteDecision::direct(RouteReason::Tun));
        }
        let candidate = |proxy: &ProxyEndpoint, origin: ProxyOrigin, reason| {
            if self.settings.mode == ProxyMode::Auto {
                Resolution::Choice(Choice {
                    proxy: proxy.clone(),
                    origin,
                    policy: ChoicePolicy::Smart,
                    reason,
                })
            } else {
                Fixed(RouteDecision::via(proxy, origin, reason))
            }
        };
        // The first source that sets a proxy decides alone, its exceptions included.
        if let Some((source, origin)) = self.sources().into_iter().next() {
            if source.bypass.matches(url) {
                return Fixed(RouteDecision::direct(RouteReason::SourceException));
            }
            let fixed = source.endpoint_for(url.scheme());
            if let Some(src) = &source.pac {
                // The automatic configuration comes first; the fixed proxy of the same
                // source stands in while it is read or when it fails (as on Windows).
                let fallback = |reason| match fixed {
                    Some(proxy) => candidate(proxy, origin, reason),
                    None => Fixed(RouteDecision::direct(reason)),
                };
                return match pac(src, url) {
                    PacLookup::Answer(PacAnswer::Direct) => {
                        Fixed(RouteDecision::direct(RouteReason::Pac))
                    }
                    PacLookup::Answer(PacAnswer::Proxy(proxy)) => {
                        candidate(&proxy, origin, RouteReason::Pac)
                    }
                    PacLookup::Pending => fallback(RouteReason::PacPending),
                    PacLookup::Failed => fallback(RouteReason::PacFailed),
                };
            }
            if let Some(proxy) = fixed {
                return candidate(proxy, origin, origin.reason());
            }
        }
        Fixed(RouteDecision::direct(RouteReason::NoProxy))
    }

    /// The route for a request to `url` made for `purpose`, before any measurement and
    /// without PAC answers.
    pub fn route(&self, purpose: Purpose, url: &Url) -> RouteDecision {
        self.resolve(purpose, url, &|_, _| PacLookup::Pending)
            .default_decision()
    }

    /// The relay route `decision` (the plan's route for a relay) gives.
    pub(crate) fn relay_decision(&self, decision: &RouteDecision) -> RelayDecision {
        let relay = |proxy: Option<&ProxyEndpoint>, origin, reason| RelayDecision {
            proxy: proxy.cloned(),
            origin,
            reason,
        };
        if self.settings.relay == RelayPolicy::Direct {
            return relay(None, None, RelayReason::ConfiguredDirect);
        }
        match (decision.kind, decision.proxy.as_ref()) {
            (RouteKind::Lan, _) => relay(None, None, RelayReason::LocalRelay),
            (RouteKind::Blocked, _) => relay(None, None, RelayReason::Blocked),
            (RouteKind::Proxy, Some(proxy)) if proxy.speaks_connect() => {
                relay(Some(proxy), decision.origin, RelayReason::Proxy)
            }
            (RouteKind::Proxy, Some(_)) => relay(None, decision.origin, RelayReason::SocksOnly),
            _ if decision.reason == RouteReason::Tun => relay(None, None, RelayReason::Tun),
            _ => relay(None, None, RelayReason::NoProxy),
        }
    }

    /// The route of the relay connection to `relay_url` (`None`: any relay), before any
    /// measurement.
    pub fn relay_route(&self, relay_url: Option<&Url>) -> RelayDecision {
        let any = Url::parse(ANY_RELAY).expect("a valid URL");
        let url = relay_url.unwrap_or(&any);
        self.relay_decision(&self.route(Purpose::Relay, url))
    }

    /// The proxy that applies to https destinations in general: what Settings shows.
    pub fn effective(&self) -> RouteDecision {
        let any = Url::parse("https://example.invalid/").expect("a valid URL");
        self.route(Purpose::Probe, &any)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoint::ProxyScheme;

    fn ep(raw: &str) -> ProxyEndpoint {
        ProxyEndpoint::parse(raw).unwrap()
    }

    fn url(raw: &str) -> Url {
        Url::parse(raw).unwrap()
    }

    fn system(proxy: &str) -> SystemProxySnapshot {
        SystemProxySnapshot {
            source: Some(ProxySource::MacScDynamicStore),
            http: Some(ep(proxy)),
            https: Some(ep(proxy)),
            ..SystemProxySnapshot::none()
        }
    }

    fn env(proxy: &str) -> SystemProxySnapshot {
        SystemProxySnapshot::from_env_with(|name| (name == "HTTPS_PROXY").then(|| proxy.to_owned()))
    }

    fn plan(
        settings: ProxySettings,
        sys: Option<SystemProxySnapshot>,
        env: SystemProxySnapshot,
    ) -> ProxyPlan {
        ProxyPlan::new(settings, sys, env)
    }

    fn settings(mode: ProxyMode) -> ProxySettings {
        ProxySettings {
            mode,
            p2p_direct: true,
            ..ProxySettings::default()
        }
    }

    #[test]
    fn precedence_manual_override_system_env_direct() {
        let openlist = url("https://openlist.example.com/dav");
        let mut s = settings(ProxyMode::Manual);
        s.manual = Some(ep("http://manual:1"));
        s.overrides
            .insert(Purpose::OpenList, ep("http://override:2"));
        let full = plan(s.clone(), Some(system("http://sys:3")), env("http://env:4"));
        assert_eq!(
            full.route(Purpose::OpenList, &openlist).proxy.unwrap().host,
            "manual"
        );

        s.mode = ProxyMode::Auto;
        let p = plan(s.clone(), Some(system("http://sys:3")), env("http://env:4"));
        let r = p.route(Purpose::OpenList, &openlist);
        assert_eq!(
            (r.proxy.unwrap().host.as_str(), r.origin),
            ("override", Some(ProxyOrigin::Override))
        );
        // Link downloads follow the OpenList override; other purposes do not.
        assert_eq!(
            p.route(Purpose::CloudDownload, &openlist)
                .proxy
                .unwrap()
                .host,
            "override"
        );
        let r = p.route(Purpose::Telemetry, &openlist);
        assert_eq!(
            r.origin,
            Some(ProxyOrigin::System(ProxySource::MacScDynamicStore))
        );

        let p = plan(
            settings(ProxyMode::Auto),
            Some(SystemProxySnapshot::none()),
            env("http://env:4"),
        );
        let r = p.route(Purpose::Telemetry, &openlist);
        assert_eq!(
            (r.proxy.unwrap().host.as_str(), r.origin),
            ("env", Some(ProxyOrigin::Env))
        );

        let p = plan(settings(ProxyMode::Auto), None, SystemProxySnapshot::none());
        assert_eq!(
            p.route(Purpose::Telemetry, &openlist).kind,
            RouteKind::Direct
        );
    }

    #[test]
    fn env_first_on_linux_and_for_the_cli() {
        let mut s = settings(ProxyMode::Auto);
        s.env_first = true;
        let p = plan(s, Some(system("http://sys:3")), env("http://env:4"));
        assert_eq!(
            p.route(Purpose::Updater, &url("https://x.example/"))
                .proxy
                .unwrap()
                .host,
            "env"
        );
        let p = plan(
            settings(ProxyMode::System),
            Some(system("http://sys:3")),
            env("http://env:4"),
        );
        assert_eq!(
            p.route(Purpose::Updater, &url("https://x.example/"))
                .proxy
                .unwrap()
                .host,
            "sys"
        );
    }

    #[test]
    fn off_ignores_system_and_env_but_keeps_overrides() {
        let mut s = settings(ProxyMode::Off);
        let p = plan(s.clone(), Some(system("http://sys:3")), env("http://env:4"));
        assert_eq!(
            p.route(Purpose::OpenList, &url("https://o.example/")).kind,
            RouteKind::Direct
        );
        s.overrides
            .insert(Purpose::Updater, ep("socks5h://127.0.0.1:1080"));
        let p = plan(s, Some(system("http://sys:3")), env("http://env:4"));
        let r = p.route(Purpose::Updater, &url("https://u.example/"));
        assert_eq!(
            r.proxy.unwrap().scheme,
            ProxyScheme::Socks5 { remote_dns: true }
        );
    }

    #[test]
    fn local_destinations_never_take_a_proxy() {
        let mut s = settings(ProxyMode::Manual);
        s.manual = Some(ep("http://manual:1"));
        let p = plan(s, Some(system("http://sys:3")), env("http://env:4"));
        for local in [
            "http://192.168.1.5:5244/dav",
            "https://127.0.0.1:53318/",
            "http://nas.local/",
            "http://198.18.0.9/",
        ] {
            assert_eq!(
                p.route(Purpose::OpenList, &url(local)).kind,
                RouteKind::Lan,
                "{local}"
            );
        }
    }

    #[test]
    fn exceptions_of_the_deciding_source_and_of_the_settings() {
        let mut sys = system("http://sys:3");
        sys.bypass = BypassList::parse_wininet("*.corp");
        let mut s = settings(ProxyMode::Auto);
        s.no_proxy = BypassList::from_entries(&["direct.example"]);
        let p = plan(s, Some(sys), env("http://env:4"));
        assert_eq!(
            p.route(Purpose::OpenList, &url("https://dav.corp/")).kind,
            RouteKind::Direct
        );
        assert_eq!(
            p.route(Purpose::OpenList, &url("https://a.direct.example/"))
                .kind,
            RouteKind::Direct
        );
        assert_eq!(
            p.route(Purpose::OpenList, &url("https://other.example/"))
                .kind,
            RouteKind::Proxy
        );
    }

    #[test]
    fn an_active_source_without_an_entry_for_the_scheme_means_direct() {
        // macOS with only a "Web Proxy (HTTP)": https goes direct, as in Safari, and the
        // environment is not asked.
        let sys = SystemProxySnapshot {
            source: Some(ProxySource::MacScDynamicStore),
            http: Some(ep("http://sys:3")),
            ..SystemProxySnapshot::none()
        };
        let p = plan(settings(ProxyMode::Auto), Some(sys), env("http://env:4"));
        assert_eq!(
            p.route(Purpose::OpenList, &url("https://o.example/")).kind,
            RouteKind::Direct
        );
        assert_eq!(
            p.route(Purpose::OpenList, &url("http://o.example/"))
                .proxy
                .unwrap()
                .host,
            "sys"
        );
    }

    #[test]
    fn the_relay_needs_a_connect_proxy() {
        let p = plan(
            settings(ProxyMode::Auto),
            Some(system("http://127.0.0.1:7890")),
            SystemProxySnapshot::none(),
        );
        let r = p.relay_route(None);
        assert_eq!(
            (r.reason, r.proxy.unwrap().port),
            (RelayReason::Proxy, 7890)
        );

        let socks = SystemProxySnapshot {
            source: Some(ProxySource::WinInet),
            socks: Some(ep("socks4a://127.0.0.1:1080")),
            ..SystemProxySnapshot::none()
        };
        let p = plan(
            settings(ProxyMode::Auto),
            Some(socks),
            SystemProxySnapshot::none(),
        );
        let r = p.relay_route(None);
        assert_eq!((r.reason, r.proxy), (RelayReason::SocksOnly, None));

        let mut s = settings(ProxyMode::Auto);
        s.relay = RelayPolicy::Direct;
        let p = plan(
            s,
            Some(system("http://127.0.0.1:7890")),
            SystemProxySnapshot::none(),
        );
        assert_eq!(p.relay_route(None).reason, RelayReason::ConfiguredDirect);

        let p = plan(settings(ProxyMode::Auto), None, SystemProxySnapshot::none());
        assert_eq!(p.relay_route(None).reason, RelayReason::NoProxy);
        let p = plan(
            settings(ProxyMode::Auto),
            Some(system("http://127.0.0.1:7890")),
            SystemProxySnapshot::none(),
        );
        let local = url("https://192.168.1.2:3340/");
        assert_eq!(p.relay_route(Some(&local)).reason, RelayReason::LocalRelay);
    }

    fn pac_source() -> SystemProxySnapshot {
        SystemProxySnapshot {
            source: Some(ProxySource::WinInet),
            pac: Some(PacSource::Url("http://127.0.0.1:7890/proxy.pac".into())),
            ..SystemProxySnapshot::none()
        }
    }

    #[test]
    fn rules_come_first_and_proxy_only_never_goes_direct() {
        let mut s = settings(ProxyMode::Auto);
        s.no_proxy = BypassList::from_entries(&["dav.example.com"]);
        s.rules = vec![
            RouteRule::parse("host:dav.example.com", RuleMode::ProxyOnly).unwrap(),
            RouteRule::parse("updater", RuleMode::Direct).unwrap(),
            RouteRule::parse("relay:https://relay.corp.example/", RuleMode::Proxy).unwrap(),
        ];
        let none = plan(s.clone(), None, SystemProxySnapshot::none());
        // No proxy anywhere: a proxy-only destination is blocked, not sent direct.
        let r = none.route(Purpose::OpenList, &url("https://dav.example.com/dav"));
        assert_eq!(
            (r.kind, r.reason),
            (RouteKind::Blocked, RouteReason::RuleProxyOnly)
        );
        let r = none.route(Purpose::Relay, &url("https://relay.corp.example/"));
        assert_eq!(
            (r.kind, r.reason),
            (RouteKind::Direct, RouteReason::NoProxy)
        );

        let p = plan(
            s.clone(),
            Some(system("http://sys:3")),
            SystemProxySnapshot::none(),
        );
        let dav = url("https://files.dav.example.com/");
        match p.resolve(Purpose::OpenList, &dav, &|_, _| PacLookup::Pending) {
            Resolution::Choice(c) => {
                assert_eq!(c.policy, ChoicePolicy::ProxyOnly);
                assert_eq!(c.proxy.host, "sys");
            }
            other => panic!("{other:?}"),
        }
        let r = p.route(Purpose::Updater, &url("https://github.com/x"));
        assert_eq!(
            (r.kind, r.reason),
            (RouteKind::Direct, RouteReason::RuleDirect)
        );
        // Rules never move the local network.
        assert_eq!(
            p.route(Purpose::OpenList, &url("http://192.168.1.9/")).kind,
            RouteKind::Lan
        );
        // A manual proxy is what a rule asks for, even when the mode is not manual.
        s.manual = Some(ep("http://manual:1"));
        let p = plan(s, Some(system("http://sys:3")), SystemProxySnapshot::none());
        let r = p.route(Purpose::Relay, &url("https://relay.corp.example/"));
        assert_eq!(
            (r.proxy.unwrap().host.as_str(), r.reason),
            ("manual", RouteReason::RuleProxy)
        );
    }

    #[test]
    fn a_rule_waits_for_a_pac_answer_before_it_blocks() {
        let mut s = settings(ProxyMode::Auto);
        s.rules = vec![
            RouteRule::parse("host:private.example", RuleMode::ProxyOnly).unwrap(),
            RouteRule::parse("updater", RuleMode::Proxy).unwrap(),
        ];
        let p = plan(s, Some(pac_source()), SystemProxySnapshot::none());
        let private = url("https://dav.private.example/");
        let updates = url("https://github.com/latest.json");
        let pending = |_: &PacSource, _: &Url| PacLookup::Pending;
        let failed = |_: &PacSource, _: &Url| PacLookup::Failed;
        let proxied = |_: &PacSource, _: &Url| {
            PacLookup::Answer(PacAnswer::Proxy(ep("http://127.0.0.1:7890")))
        };
        // Still being read: blocked (nothing sent) but marked as waiting for the answer.
        let r = p
            .resolve(Purpose::OpenList, &private, &pending)
            .default_decision();
        assert_eq!(
            (r.kind, r.reason),
            (RouteKind::Blocked, RouteReason::PacPending)
        );
        let r = p
            .resolve(Purpose::Updater, &updates, &pending)
            .default_decision();
        assert_eq!(
            (r.kind, r.reason),
            (RouteKind::Direct, RouteReason::PacPending)
        );
        // The script failed: blocked for good, direct for a `proxy` rule.
        let r = p
            .resolve(Purpose::OpenList, &private, &failed)
            .default_decision();
        assert_eq!(
            (r.kind, r.reason),
            (RouteKind::Blocked, RouteReason::RuleProxyOnly)
        );
        let r = p
            .resolve(Purpose::Updater, &updates, &failed)
            .default_decision();
        assert_eq!(
            (r.kind, r.reason),
            (RouteKind::Direct, RouteReason::NoProxy)
        );
        // Answered with a proxy: the rule takes it.
        match p.resolve(Purpose::OpenList, &private, &proxied) {
            Resolution::Choice(c) => assert_eq!(c.policy, ChoicePolicy::ProxyOnly),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rules_are_parsed_strictly() {
        assert_eq!(
            RouteRule::parse("relay:https://Relay.Example.com./", RuleMode::Auto)
                .unwrap()
                .target,
            RuleTarget::Relay(Some("relay.example.com".into()))
        );
        assert_eq!(
            RouteRule::parse("host:.Corp.Example", RuleMode::Direct)
                .unwrap()
                .target,
            RuleTarget::Host("corp.example".into())
        );
        for bad in [
            "",
            "openlist2",
            "host:",
            "host:a/b",
            "relay:not a url",
            "peer:x",
        ] {
            assert!(RouteRule::parse(bad, RuleMode::Direct).is_err(), "{bad}");
        }
        let rule = RouteRule::parse("host:example.com", RuleMode::Direct).unwrap();
        assert!(rule.matches(Purpose::Probe, &url("https://a.example.com/")));
        assert!(!rule.matches(Purpose::Probe, &url("https://badexample.com/")));
    }

    #[test]
    fn auto_with_a_system_proxy_is_a_measured_choice_system_mode_is_not() {
        let sys = Some(system("http://127.0.0.1:7890"));
        let p = plan(
            settings(ProxyMode::Auto),
            sys.clone(),
            SystemProxySnapshot::none(),
        );
        let o = url("https://o.example/");
        assert!(matches!(
            p.resolve(Purpose::OpenList, &o, &|_, _| PacLookup::Pending),
            Resolution::Choice(Choice {
                policy: ChoicePolicy::Smart,
                ..
            })
        ));
        let p = plan(
            settings(ProxyMode::System),
            sys,
            SystemProxySnapshot::none(),
        );
        assert!(matches!(
            p.resolve(Purpose::OpenList, &o, &|_, _| PacLookup::Pending),
            Resolution::Fixed(RouteDecision {
                kind: RouteKind::Proxy,
                ..
            })
        ));
    }

    #[test]
    fn under_a_tun_auto_adds_no_proxy_on_top() {
        let mut p = plan(
            settings(ProxyMode::Auto),
            Some(system("http://127.0.0.1:7890")),
            env("http://env:4"),
        );
        p.tun = TunState {
            detected: true,
            interface: Some("utun4".into()),
            fake_ip: true,
            lan_bypassed: Some(true),
        };
        let r = p.route(Purpose::OpenList, &url("https://o.example/"));
        assert_eq!((r.kind, r.reason), (RouteKind::Direct, RouteReason::Tun));
        assert_eq!(p.relay_route(None).reason, RelayReason::Tun);
        // An explicit choice of the user still holds.
        p.settings.mode = ProxyMode::System;
        assert!(p
            .route(Purpose::OpenList, &url("https://o.example/"))
            .is_proxy());
        p.settings.mode = ProxyMode::Manual;
        p.settings.manual = Some(ep("http://manual:1"));
        assert_eq!(p.relay_route(None).reason, RelayReason::Proxy);
    }

    #[test]
    fn pac_answers_come_first_and_the_fixed_proxy_stands_in() {
        let o = url("https://o.example/");
        let p = plan(
            settings(ProxyMode::System),
            Some(pac_source()),
            SystemProxySnapshot::none(),
        );
        assert_eq!(p.deciding_pac(), pac_source().pac.as_ref());
        let r = p.route(Purpose::OpenList, &o);
        assert_eq!(
            (r.kind, r.reason),
            (RouteKind::Direct, RouteReason::PacPending)
        );
        let answer = |a: PacAnswer| move |_: &PacSource, _: &Url| PacLookup::Answer(a.clone());
        let r = p
            .resolve(
                Purpose::OpenList,
                &o,
                &answer(PacAnswer::Proxy(ep("http://pac:8080"))),
            )
            .default_decision();
        assert_eq!(
            (r.proxy.unwrap().host.as_str(), r.reason),
            ("pac", RouteReason::Pac)
        );
        let r = p
            .resolve(Purpose::OpenList, &o, &answer(PacAnswer::Direct))
            .default_decision();
        assert_eq!((r.kind, r.reason), (RouteKind::Direct, RouteReason::Pac));

        let mut both = pac_source();
        both.https = Some(ep("http://static:3128"));
        let p = plan(
            settings(ProxyMode::System),
            Some(both),
            SystemProxySnapshot::none(),
        );
        let r = p
            .resolve(Purpose::OpenList, &o, &|_, _| PacLookup::Failed)
            .default_decision();
        assert_eq!(
            (r.proxy.unwrap().host.as_str(), r.reason),
            ("static", RouteReason::PacFailed)
        );
    }
}
