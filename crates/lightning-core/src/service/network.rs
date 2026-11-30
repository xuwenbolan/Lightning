//! The service's network environment (docs/proxy-and-routes.md P1 to P6): which proxy its
//! traffic takes, what Settings shows about it (TUN included), the connection test, the
//! route for the desktop's updater, whether a transfer went through a proxy, the manual
//! proxy's password in the system keychain, and the measured routes kept per network.
//!
//! The environment itself (system proxy detection, the plan, the HTTP client factory, the
//! relay tunnel) is `lightning-netenv`; this file keeps it in step with the settings and
//! reports it.

use super::LightningService;
use crate::config::AppConfig;
use crate::error::{AppError, ErrorCode};
use crate::events::AppEvent;
use crate::state::CoreState;
use lightning_netenv::{
    NetEnv, NetworkStatus, ProxyPlan, ProxyScheme, Purpose, RouteCacheStore, RouteKind,
    RouteReason, WatcherHandle,
};
use lightning_proto::{ChannelKind, TransferProgressEvent, TransferState};
use lightning_secrets::{SecretBackend, SecretKey, SecretStore, Zeroizing};
use lightning_storage::OpenListConfig;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};
use tracing::warn;
use uuid::Uuid;

/// How long one target of the connection test may take.
const TEST_TIMEOUT: Duration = Duration::from_secs(8);
/// How long measuring a target's routes may take before the test reaches it.
const MEASURE_TIMEOUT: Duration = Duration::from_secs(6);
/// Changes come in bursts (a proxy app rewrites several settings): announce once settled.
const ANNOUNCE_SETTLE: Duration = Duration::from_millis(200);

/// What the service keeps about its network environment.
pub(crate) struct NetState {
    pub(crate) env: NetEnv,
    /// The environment variables come before the system settings (the CLI).
    env_first: bool,
    /// The service follows this machine's network (system proxy, TUN checks).
    pub(crate) attached: bool,
    /// What the endpoint was built with: `p2p_direct` takes effect at the next start.
    p2p_direct_at_start: bool,
    /// The custom relay, for telling whether the relay connection takes the proxy.
    relay_url: RwLock<Option<Url>>,
    watcher: Mutex<Option<WatcherHandle>>,
    /// Transfers whose route is known to the feature running them (OpenList, by the host
    /// it talks to): task id -> through a proxy.
    routes: Mutex<HashMap<Uuid, bool>>,
    /// Where secrets are kept (the system keychain in the app). Lane S keeps the storage
    /// backends' credentials here too.
    pub(crate) secrets: SecretStore,
    /// The manual proxy's password, read from `secrets` once per proxy address.
    proxy_password: Mutex<Option<(SecretKey, Option<Zeroizing<String>>)>>,
}

/// The manual proxy's password: `(key, value)` read now. Blocking (the keychain).
pub(crate) fn read_proxy_password(
    secrets: &SecretStore,
    config: &AppConfig,
) -> Option<(SecretKey, Option<Zeroizing<String>>)> {
    let key = config.network.proxy.password_key()?;
    let value = match secrets.get(&key) {
        Ok(value) => value,
        Err(err) => {
            warn!(%err, "could not read the proxy password from the secret store");
            None
        }
    };
    Some((key, value))
}

impl NetState {
    pub(crate) fn new(
        env: NetEnv,
        config: &AppConfig,
        env_first: bool,
        attached: bool,
        secrets: SecretStore,
        password: Option<(SecretKey, Option<Zeroizing<String>>)>,
    ) -> Self {
        let state = Self {
            p2p_direct_at_start: env.settings().p2p_direct,
            attached,
            env,
            env_first,
            relay_url: RwLock::new(None),
            watcher: Mutex::new(None),
            routes: Mutex::new(HashMap::new()),
            secrets,
            proxy_password: Mutex::new(password),
        };
        state.apply_config(config);
        state
    }

    /// Read the manual proxy's password for `config` from the secret store, unless the one
    /// for its address is already at hand. Blocking, and the macOS keychain may ask the user
    /// first: settings changes call this before they take the settings lock, so that a
    /// keychain prompt holds up nothing else. Nothing is locked during the read.
    pub(crate) fn prefetch_password(&self, config: &AppConfig) {
        let Some(key) = config.network.proxy.password_key() else {
            return;
        };
        let cached_key = |cached: &Option<(SecretKey, Option<Zeroizing<String>>)>| {
            cached.as_ref().is_some_and(|(k, _)| *k == key)
        };
        if cached_key(
            &self
                .proxy_password
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        ) {
            return;
        }
        let read = read_proxy_password(&self.secrets, config);
        let mut cached = self
            .proxy_password
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A password saved meanwhile (`set_proxy_password`) is newer than what was read.
        if !cached_key(&cached) {
            *cached = read;
        }
    }

    /// The manual proxy's password for `config`, read again from the secret store when the
    /// proxy address changed (normally already done by [`prefetch_password`]).
    fn password_for(&self, config: &AppConfig) -> Option<Zeroizing<String>> {
        let key = config.network.proxy.password_key()?;
        self.prefetch_password(config);
        let cached = self
            .proxy_password
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cached
            .as_ref()
            .filter(|(k, _)| *k == key)
            .and_then(|(_, value)| value.clone())
    }

    fn remember_relay(&self, config: &AppConfig) {
        let relay = config
            .network
            .relay_url()
            .ok()
            .flatten()
            .and_then(|raw| Url::parse(&raw).ok());
        *self
            .relay_url
            .write()
            .unwrap_or_else(PoisonError::into_inner) = relay;
    }

    /// Take the proxy settings of `config`. Whether anything changed.
    pub(crate) fn apply_config(&self, config: &AppConfig) -> bool {
        self.remember_relay(config);
        let password = self.password_for(config);
        self.env.set_settings(
            config.proxy_settings_with_password(
                self.env_first,
                password.as_deref().map(|p| p.as_str()),
            ),
        )
    }

    pub(crate) fn status(&self) -> NetworkStatus {
        let relay = self
            .relay_url
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut status = self.env.status_for_relay(relay.as_ref());
        status.restart_required = status.p2p_direct != self.p2p_direct_at_start;
        status
    }

    /// Note that transfer `task_id` goes (or does not go) through a proxy.
    pub(crate) fn note_route(&self, task_id: Uuid, via_proxy: bool) {
        self.routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(task_id, via_proxy);
    }

    /// Note the route of a receive from the download address in a share link.
    pub(crate) fn note_link_route(&self, task_id: Uuid, link: &str) {
        if let Ok(url) = Url::parse(link) {
            let via_proxy = self.env.route(Purpose::CloudDownload, &url).is_proxy();
            self.note_route(task_id, via_proxy);
        }
    }

    /// The environment with `cfg`'s OpenList proxy in place of the saved one: for checking
    /// OpenList settings before they are saved.
    pub(crate) fn env_for_openlist(&self, cfg: &OpenListConfig) -> NetEnv {
        let plan = self.env.plan();
        let mut settings = plan.settings.clone();
        settings.overrides.remove(&Purpose::OpenList);
        if let Ok(Some(proxy)) = cfg.proxy_override() {
            settings.overrides.insert(Purpose::OpenList, proxy);
        }
        if settings == plan.settings {
            return self.env.clone();
        }
        NetEnv::from_plan(
            ProxyPlan {
                settings,
                ..(*plan).clone()
            },
            false,
        )
    }

    /// Whether the relay connection takes a proxy now.
    fn relay_via_proxy(&self) -> bool {
        let relay = self
            .relay_url
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        self.env.relay_route(relay.as_ref()).proxy.is_some()
    }

    /// `event` with `via_proxy` filled in where a proxy can apply: the relay, and OpenList
    /// transfers that noted their route. Forgets the note once the transfer has ended.
    pub(crate) fn stamped(&self, event: &TransferProgressEvent) -> TransferProgressEvent {
        let mut event = event.clone();
        let ended = matches!(
            event.state,
            TransferState::Completed | TransferState::Failed | TransferState::Cancelled
        );
        let noted = {
            let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
            if ended {
                routes.remove(&event.task_id)
            } else {
                routes.get(&event.task_id).copied()
            }
        };
        if event.via_proxy.is_none() {
            event.via_proxy = match (noted, event.channel) {
                (Some(noted), _) => Some(noted),
                (None, ChannelKind::Relay) => Some(self.relay_via_proxy()),
                _ => None,
            };
        }
        event
    }

    /// Keep the system snapshot current and announce every change. Ends with the service.
    pub(crate) fn watch(svc: &Arc<LightningService>, read_system: bool) {
        let net = &svc.state.net;
        let cache: Arc<dyn RouteCacheStore> = Arc::new(svc.state.db.clone());
        net.env.set_route_cache(Some(cache));
        net.env.set_lan_peers(lan_peer_addresses(&svc.state.db));
        if read_system {
            *net.watcher.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(net.env.spawn_watcher());
        }
        let mut changes = net.env.subscribe();
        let weak: Weak<CoreState> = Arc::downgrade(&svc.state);
        tokio::spawn(async move {
            while changes.changed().await.is_ok() {
                tokio::time::sleep(ANNOUNCE_SETTLE).await;
                changes.mark_unchanged();
                let Some(state) = weak.upgrade() else { break };
                let status = state.net.status();
                let _ = state.events.send(AppEvent::NetworkStatus { status });
            }
        });
    }
}

/// What the connection test checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkTestTarget {
    #[serde(rename = "relay")]
    Relay,
    #[serde(rename = "openlist")]
    OpenList,
    #[serde(rename = "updater")]
    Updater,
}

/// One line of the connection test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkTestRow {
    pub target: NetworkTestTarget,
    /// The server answered (any HTTP answer counts: it was reached).
    pub ok: bool,
    /// `direct`, `proxy`, `lan` (a server on the local network, never proxied) or
    /// `blocked` (a `proxy_only` rule and no proxy: nothing was sent).
    pub route: RouteKind,
    /// Why that route (`RouteReason`, snake_case): `system`, `manual`, `pac`, `tun`,
    /// `measured`, `fallback`, ...
    pub reason: RouteReason,
    /// Until the server's answer arrived, when it did.
    pub latency_ms: Option<u32>,
    /// Why it was not reached: `proxy_unreachable`, `proxy_cleartext_refused`,
    /// `proxy_blocked`, `timeout`, `network_unreachable`.
    pub error_code: Option<ErrorCode>,
}

/// What "Test Connection" in Settings finds: the network status after a fresh check (a
/// proxy app in TUN mode and the local network included) and one row per service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionTest {
    pub status: NetworkStatus,
    pub rows: Vec<NetworkTestRow>,
}

/// The manual proxy's credentials as Settings shows them. Never the password itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyCredentials {
    /// The user name in use (`network.proxy.username`, else the one in `manual_url`).
    pub username: Option<String>,
    /// A password is saved for the manual proxy's address.
    pub password_saved: bool,
    /// The password would travel unencrypted: an `http://` proxy on another machine.
    pub password_in_clear: bool,
    /// Where it is kept: `keychain` (macOS), `credential_manager` (Windows), `file` (a
    /// private file in the app's data folder, where the system has no keychain) or
    /// `memory`.
    pub store: SecretBackend,
    /// The store is the private file, not the system's keychain: Settings says so.
    pub fallback_in_use: bool,
}

/// The proxy for the desktop updater (whose HTTP client is not Lightning's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdaterRoute {
    /// Use this proxy (`UpdaterBuilder::proxy`), credentials included; `None`: connect
    /// directly (`UpdaterBuilder::no_proxy`), so that no proxy from the environment is
    /// picked up behind Lightning's back.
    pub proxy: Option<Url>,
    /// The proxy that applies is SOCKS, which the updater's HTTP client cannot use: it
    /// connects directly instead.
    pub socks_unsupported: bool,
}

/// Whether the password for `proxy` travels unencrypted: to a proxy on another machine over
/// anything but TLS. HTTP proxies take it as Basic authentication and SOCKS5 proxies as the
/// username/password method (RFC 1929), both in clear text.
fn password_in_clear(proxy: &lightning_netenv::ProxyEndpoint) -> bool {
    proxy.scheme != ProxyScheme::Https && !proxy.is_loopback()
}

/// Peers' last addresses on the local network (the private ones), for the LAN check under a
/// proxy app in TUN mode.
fn lan_peer_addresses(db: &lightning_storage::StateDb) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = db
        .list_peer_addresses()
        .unwrap_or_default()
        .into_iter()
        .flat_map(|(_, address)| address.direct)
        .filter_map(|addr| addr.parse::<SocketAddr>().ok())
        .map(|addr| addr.ip())
        .filter(|ip| lightning_netenv::is_local_ip(*ip) && !ip.is_loopback())
        .collect();
    out.sort();
    out.dedup();
    out
}

impl LightningService {
    /// Where Lightning keeps secrets: the system keychain (macOS), Credential Manager
    /// (Windows), else a private file in the data folder. Blocking calls: use
    /// `spawn_blocking`.
    pub fn secret_store(&self) -> &SecretStore {
        &self.state.net.secrets
    }

    /// The manual proxy's credentials, as Settings shows them.
    pub async fn proxy_credentials(&self) -> ProxyCredentials {
        let config = self.config();
        let manual = config.network.proxy.manual().ok().flatten();
        let secrets = self.state.net.secrets.clone();
        let key = config.network.proxy.password_key();
        let password_saved = match key {
            Some(key) => tokio::task::spawn_blocking(move || secrets.get(&key))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .is_some_and(|p| !p.is_empty()),
            None => false,
        };
        ProxyCredentials {
            username: manual.as_ref().and_then(|m| m.username.clone()),
            password_saved,
            password_in_clear: password_saved && manual.as_ref().is_some_and(password_in_clear),
            store: self.state.net.secrets.backend(),
            fallback_in_use: self.state.net.secrets.fallback_in_use(),
        }
    }

    /// Save (`Some`, non-empty) or remove (`None` or empty) the manual proxy's password, in
    /// the system keychain under `lightning/proxy/<host>:<port>` of `network.proxy.manual_url`.
    /// Takes effect at once. Needs a manual proxy address and a user name
    /// (`network.proxy.username` or one in the address): `invalid_config` otherwise;
    /// `secret_store_unavailable` when the keychain refuses.
    pub async fn set_proxy_password(
        &self,
        password: Option<String>,
    ) -> Result<ProxyCredentials, AppError> {
        let config = self.config();
        let proxy = &config.network.proxy;
        let manual = proxy.manual().ok().flatten().ok_or_else(|| {
            AppError::new(ErrorCode::InvalidConfig, "set a proxy address first")
                .for_field("network.proxy.manual_url")
        })?;
        let key = proxy.password_key().ok_or_else(|| {
            AppError::new(ErrorCode::InvalidConfig, "the proxy address cannot be used")
                .for_field("network.proxy.manual_url")
        })?;
        let password = password.filter(|p| !p.is_empty()).map(Zeroizing::new);
        if password.is_some() && manual.username.is_none() {
            return Err(AppError::new(
                ErrorCode::InvalidConfig,
                "a proxy password needs a user name",
            )
            .for_field("network.proxy.username"));
        }
        if password
            .as_ref()
            .is_some_and(|p| p.len() > lightning_secrets::MAX_SECRET_LEN)
        {
            return Err(
                AppError::new(ErrorCode::InvalidInput, "the password is too long")
                    .for_field("network.proxy.password"),
            );
        }
        let secrets = self.state.net.secrets.clone();
        let (job_key, job_password) = (key.clone(), password.clone());
        tokio::task::spawn_blocking(move || match job_password {
            Some(password) => secrets.set(&job_key, &password),
            None => secrets.delete(&job_key).map(|_| ()),
        })
        .await
        .map_err(|_| AppError::new(ErrorCode::Internal, "the secret store task failed"))?
        .map_err(|err| {
            AppError::new(ErrorCode::SecretStoreUnavailable, err.to_string())
                .for_field("network.proxy.password")
        })?;
        *self
            .state
            .net
            .proxy_password
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((key, password));
        self.state.net.apply_config(&config);
        Ok(self.proxy_credentials().await)
    }

    /// Which proxy Lightning's traffic takes, and why; announced as
    /// [`AppEvent::NetworkStatus`] whenever it changes.
    pub fn network_status(&self) -> NetworkStatus {
        self.state.net.status()
    }

    /// The network environment, for a frontend that builds an HTTP client of its own.
    pub fn net_env(&self) -> &NetEnv {
        &self.state.net.env
    }

    /// How the desktop's updater should reach `manifest_url`.
    pub fn updater_route(&self, manifest_url: &str) -> UpdaterRoute {
        updater_route_in(&self.state.net.env, manifest_url)
    }

    /// Reach the relay, the OpenList server (when one is set up) and, with
    /// `updater_url`, the update manifest, each the way real traffic would go, and say how
    /// long it took. Sends no credentials. At most about ten seconds.
    pub async fn test_network(&self, updater_url: Option<String>) -> Vec<NetworkTestRow> {
        let env = self.state.net.env.clone();
        let config = self.config();
        let relay = config
            .network
            .relay_url()
            .ok()
            .flatten()
            .or_else(|| self.p2p.home_relay_url())
            .unwrap_or_else(|| DEFAULT_RELAY.to_owned());
        let relay = Url::parse(&relay)
            .ok()
            .and_then(|url| url.join(RELAY_PROBE_PATH).ok());
        let openlist = config
            .storage
            .default_backend()
            .filter(|backend| backend.is_configured());
        // Routed like the backend's own requests: those of an account without credentials
        // may take a remote proxy over plain http (see `WebDavBackend::with_net`).
        let openlist_purpose = match openlist {
            Some(backend) if storage_has_credentials(backend) => Purpose::OpenList,
            _ => Purpose::CloudDownload,
        };
        let openlist = openlist.and_then(|backend| openlist_probe_url(&backend.endpoint_url));
        let updater = updater_url.as_deref().and_then(|u| Url::parse(u).ok());

        let run = |target, purpose, url: Option<Url>| {
            let env = env.clone();
            async move {
                match url {
                    Some(url) => Some(probe(&env, target, purpose, url).await),
                    None => None,
                }
            }
        };
        let (relay, openlist, updater) = tokio::join!(
            run(NetworkTestTarget::Relay, Purpose::Relay, relay),
            run(NetworkTestTarget::OpenList, openlist_purpose, openlist),
            run(NetworkTestTarget::Updater, Purpose::Updater, updater),
        );
        [relay, openlist, updater].into_iter().flatten().collect()
    }

    /// What "Test Connection" in Settings runs: check again for a proxy app in TUN mode
    /// (and, under one, the local network route) where the service follows this machine's
    /// network, measure the routes of the relay, the OpenList server and (with
    /// `updater_url`) the update manifest, and reach each. Sends no credentials. At most
    /// about fifteen seconds.
    pub async fn test_connection(&self, updater_url: Option<String>) -> ConnectionTest {
        if self.state.net.attached {
            self.state
                .net
                .env
                .set_lan_peers(lan_peer_addresses(&self.state.db));
            self.state.net.env.check_tun().await;
        }
        let rows = self.test_network(updater_url).await;
        ConnectionTest {
            status: self.network_status(),
            rows,
        }
    }
}

fn updater_route_in(env: &NetEnv, manifest_url: &str) -> UpdaterRoute {
    let direct = UpdaterRoute {
        proxy: None,
        socks_unsupported: false,
    };
    let Ok(url) = Url::parse(manifest_url) else {
        return direct;
    };
    match env.route(Purpose::Updater, &url).proxy {
        Some(proxy) if matches!(proxy.scheme, ProxyScheme::Http | ProxyScheme::Https) => {
            UpdaterRoute {
                proxy: Some(proxy.to_url()),
                socks_unsupported: false,
            }
        }
        Some(_) => UpdaterRoute {
            proxy: None,
            socks_unsupported: true,
        },
        None => direct,
    }
}

/// The relay probed when the node has none yet: n0's EU relay.
const DEFAULT_RELAY: &str = "https://euc1-1.relay.n0.iroh.link./";
/// What iroh's own HTTPS probe of a relay asks for (`RELAY_PROBE_RELATIVE_PATH`).
const RELAY_PROBE_PATH: &str = "ping";

/// Whether the default storage account sends credentials: a user name, or credentials in the address. (A password without a user name is not
/// looked up in the secret store for this: the probe sends no credentials either way.)
fn storage_has_credentials(cfg: &crate::config::StorageBackendConfig) -> bool {
    !cfg.username.is_empty()
        || Url::parse(cfg.endpoint_url.trim())
            .is_ok_and(|url| !url.username().is_empty() || url.password().is_some())
}

/// The OpenList address without credentials.
fn openlist_probe_url(raw: &str) -> Option<Url> {
    let mut url = Url::parse(raw.trim()).ok()?;
    let _ = url.set_username("");
    let _ = url.set_password(None);
    Some(url)
}

async fn probe(
    env: &NetEnv,
    target: NetworkTestTarget,
    purpose: Purpose,
    url: Url,
) -> NetworkTestRow {
    // Measured first (where the route is a choice), so the row shows the route traffic
    // takes now. For the relay this is the relay connection's route.
    let decision = tokio::time::timeout(MEASURE_TIMEOUT, env.measure(purpose, &url))
        .await
        .unwrap_or_else(|_| env.route(purpose, &url));
    let (route, reason, proxy) = (decision.kind, decision.reason, decision.proxy);
    let row = |ok, latency_ms, error_code| NetworkTestRow {
        target,
        ok,
        route,
        reason,
        latency_ms,
        error_code,
    };
    if route == RouteKind::Blocked {
        return row(false, None, Some(ErrorCode::ProxyBlocked));
    }
    if purpose == Purpose::OpenList && env.check_credentials(purpose, &url).is_err() {
        return row(false, None, Some(ErrorCode::ProxyCleartextRefused));
    }
    let client = match env
        .http_client(purpose)
        .timeout(TEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client,
        Err(_) => return row(false, None, Some(ErrorCode::Internal)),
    };
    let started = Instant::now();
    match client.get(url).send().await {
        Ok(_) => {
            let millis = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
            row(true, Some(millis), None)
        }
        Err(err) => {
            let code = match &proxy {
                Some(proxy) if !reachable(&proxy.host, proxy.port).await => {
                    ErrorCode::ProxyUnreachable
                }
                _ if err.is_timeout() => ErrorCode::Timeout,
                _ => ErrorCode::NetworkUnreachable,
            };
            row(false, None, Some(code))
        }
    }
}

/// Whether a TCP connection to `host:port` can be made within a few seconds.
async fn reachable(host: &str, port: u16) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::TcpStream::connect((host, port))
        )
        .await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_netenv::{ProxyEndpoint, ProxyMode, ProxySettings};

    fn event(channel: ChannelKind, state: TransferState) -> TransferProgressEvent {
        let mut event =
            TransferProgressEvent::started(lightning_proto::TransferDirection::Receive, "x")
                .on_channel(channel, None);
        event.state = state;
        event
    }

    fn manual_proxy() -> ProxySettings {
        ProxySettings {
            mode: ProxyMode::Manual,
            manual: Some(ProxyEndpoint::parse("http://127.0.0.1:7890").unwrap()),
            ..ProxySettings::automatic()
        }
    }

    #[test]
    fn a_proxy_password_is_in_clear_text_unless_tls_or_this_machine() {
        let ep = |raw: &str| lightning_netenv::ProxyEndpoint::parse(raw).unwrap();
        assert!(password_in_clear(&ep("http://proxy.corp.example:3128")));
        assert!(password_in_clear(&ep("socks5://10.0.0.2:1080")));
        assert!(password_in_clear(&ep("socks5h://proxy.corp.example:1080")));
        assert!(!password_in_clear(&ep("https://proxy.corp.example:443")));
        assert!(!password_in_clear(&ep("http://127.0.0.1:7890")));
        assert!(!password_in_clear(&ep("socks5://localhost:7891")));
    }

    #[test]
    fn transfers_say_whether_they_went_through_a_proxy() {
        // The state takes the config's settings (the environment was built from them).
        let mut config = AppConfig::default();
        config.network.proxy.mode = ProxyMode::Manual;
        config.network.proxy.manual_url = "http://127.0.0.1:7890".into();
        let net = NetState::new(
            NetEnv::with_settings(manual_proxy()),
            &config,
            false,
            false,
            SecretStore::memory(),
            None,
        );
        // The relay takes the proxy; direct paths and the LAN never do.
        let relay = event(ChannelKind::Relay, TransferState::Transferring);
        assert_eq!(net.stamped(&relay).via_proxy, Some(true));
        for channel in [
            ChannelKind::LanDirect,
            ChannelKind::P2pDirect,
            ChannelKind::LanBridge,
        ] {
            let e = event(channel, TransferState::Transferring);
            assert_eq!(net.stamped(&e).via_proxy, None, "{channel:?}");
        }
        // OpenList transfers say what they noted, until they end.
        let mut upload = event(ChannelKind::Cloud, TransferState::Transferring);
        net.note_route(upload.task_id, false);
        assert_eq!(net.stamped(&upload).via_proxy, Some(false));
        upload.state = TransferState::Completed;
        assert_eq!(net.stamped(&upload).via_proxy, Some(false));
        upload.state = TransferState::Transferring;
        assert_eq!(net.stamped(&upload).via_proxy, None);

        net.env.set_settings(ProxySettings::off());
        assert_eq!(net.stamped(&relay).via_proxy, Some(false));
    }

    #[test]
    fn a_changed_p2p_switch_waits_for_a_restart() {
        let mut config = AppConfig::default();
        let net = NetState::new(
            NetEnv::with_settings(config.proxy_settings(false)),
            &config,
            false,
            false,
            SecretStore::memory(),
            None,
        );
        assert!(!net.status().restart_required);
        config.network.proxy.p2p_direct = false;
        assert!(net.apply_config(&config));
        let status = net.status();
        assert!(!status.p2p_direct);
        assert!(status.restart_required);
    }

    #[test]
    fn the_test_rows_serialize_as_the_ui_expects() {
        let row = NetworkTestRow {
            target: NetworkTestTarget::OpenList,
            ok: false,
            route: RouteKind::Proxy,
            reason: RouteReason::Fallback,
            latency_ms: None,
            error_code: Some(ErrorCode::ProxyUnreachable),
        };
        assert_eq!(
            serde_json::to_value(&row).unwrap(),
            serde_json::json!({
                "target": "openlist",
                "ok": false,
                "route": "proxy",
                "reason": "fallback",
                "latency_ms": null,
                "error_code": "proxy_unreachable"
            })
        );
    }

    #[test]
    fn the_updater_never_gets_a_socks_proxy() {
        let route = |proxy: &str| {
            let settings = ProxySettings {
                mode: ProxyMode::Manual,
                manual: Some(ProxyEndpoint::parse(proxy).unwrap()),
                ..ProxySettings::automatic()
            };
            updater_route_in(
                &NetEnv::with_settings(settings),
                "https://github.com/x/latest.json",
            )
        };
        let socks = route("socks5h://127.0.0.1:1080");
        assert_eq!((socks.proxy, socks.socks_unsupported), (None, true));
        let http = route("http://127.0.0.1:7890");
        assert_eq!(http.proxy.unwrap().as_str(), "http://127.0.0.1:7890/");
        let lan = updater_route_in(
            &NetEnv::with_settings(manual_proxy()),
            "http://192.168.1.2/latest.json",
        );
        assert_eq!((lan.proxy, lan.socks_unsupported), (None, false));
        assert!(openlist_probe_url("https://u:p@h.example/dav")
            .unwrap()
            .password()
            .is_none());
    }
}
