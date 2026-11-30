//! Lightning's network environment (docs/proxy-and-routes.md, work packages P1 to P3).
//!
//! - [`NetEnv`]: the live proxy plan of a service, and [`NetEnv::http_client`], the one
//!   factory every HTTP client in Lightning is built with. The local network, this machine
//!   and the fake-IP range never go through a proxy ([`is_never_proxied`]); credentials
//!   never cross a remote proxy in clear text ([`NetEnv::check_credentials`]).
//! - [`sys`]: the operating system's proxy settings (macOS SCDynamicStore, Windows WinINET /
//!   WinHTTP, GNOME / KDE) and their change notification, as [`SystemProxySnapshot`]s.
//! - [`ProxyPlan`]: Lightning's settings and the snapshots, resolved per destination.
//! - [`RelayTunnel`]: the local proxy iroh's relay connection is given, which forwards it
//!   directly or through the proxy the plan names, and follows changes without a restart.
//!
//! - [`tun`]: proxy apps in TUN mode, and whether they let the local network through (P4).
//! - Measured choices between a system proxy and direct, per destination, kept per network
//!   ([`RouteCacheStore`]), with fallback when the chosen route fails (P5).
//! - [`pac`]: PAC / WPAD, run by the operating system (P6).

mod bypass;
mod connector;
mod endpoint;
mod handle;
mod http1;
pub mod pac;
mod plan;
mod select;
mod snapshot;
pub mod sys;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod tun;
mod tunnel;

pub use bypass::{
    is_fake_ip, is_local_ip, is_never_proxied, is_never_proxied_host, BypassList, BypassRule,
};
pub use endpoint::{ProxyEndpoint, ProxyKind, ProxyScheme, ProxyUrlError};
pub use handle::{
    CleartextCredentials, EffectiveProxy, NetDiagnostics, NetEnv, NetworkStatus, ProxyFailure,
    ProxyStatus, RelayStatus, WatcherHandle, USER_AGENT,
};
pub use pac::{PacEntry, PacError, PacEvaluator};
pub use plan::{
    Choice, ChoicePolicy, PacAnswer, PacLookup, ProxyMode, ProxyOrigin, ProxyPlan, ProxySettings,
    Purpose, RelayDecision, RelayPolicy, RelayReason, Resolution, RouteDecision, RouteKind,
    RouteReason, RouteRule, RuleError, RuleMode, RuleTarget, DEFAULT_CACHE_TTL,
};
pub use select::{CachedRoute, Candidate, ChoiceReport, RouteCacheStore};
pub use snapshot::{PacSource, ProxySource, SystemProxySnapshot};
pub use tun::{TunSignals, TunState};
pub use tunnel::{RelayTunnel, TunnelCounters};

#[cfg(test)]
mod tests;
