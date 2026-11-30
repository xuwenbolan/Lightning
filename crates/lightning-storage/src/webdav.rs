//! Plain WebDAV storage: the [`StorageBackend`] every WebDAV server (OpenList included) can
//! be used as. It stores and fetches objects and nothing else; links for other people come
//! from a [`crate::LinkIssuer`], which plain WebDAV does not have (see [`crate::openlist`]).
//!
//! Three rules shape the HTTP handling here:
//!
//! - Nothing waits forever. Connecting, every small request, a download that stops
//!   delivering and an upload the server stops taking all have a time limit
//!   ([`OpenListTimeouts`]).
//! - Requests that carry the account's credentials or change something on the server are
//!   never redirected. A redirect is reported as an error: following it would replay the
//!   password to wherever it points, and would report "deleted" for whatever answered there.
//!   Only downloads follow redirects, because OpenList answers them with one.
//! - The address is checked once, when the backend is built, and everything after that
//!   works on parsed URLs: a bad address is an `InvalidUrl` error, never a panic.

use crate::endpoint::{
    is_local_network, origin_of, parse_configured_url, percent_decode, same_origin, ConfiguredUrl,
};
use crate::fetch::{client_builder, download_redirects, ranged_get, status_error};
use crate::{
    ByteStream, FetchPolicy, ProgressFn, RangedGet, RemoteEntry, RemoteObject, StorageBackend,
    StorageError, StorageKind,
};
use async_trait::async_trait;
use futures::TryStreamExt;
use lightning_crypto::blake3_hex;
use lightning_netenv::{NetEnv, ProxyEndpoint, Purpose};
use reqwest::{header, redirect, Client, Method, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

/// Part of `config.toml`: every field has a default, so a file that lacks one still loads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenListConfig {
    /// WebDAV endpoint URL, e.g. `https://alist.example.com/dav`
    pub endpoint_url: String,
    pub username: String,
    pub password: String,
    /// Subdirectory under WebDAV root used for Lightning drops, e.g. `lightning-drop`.
    /// A config that leaves it out gets the usual folder, not the WebDAV root.
    #[serde(default = "default_base_dir")]
    pub base_dir: String,
    /// Optional OpenList site URL used for API calls and `/d/` direct links
    /// (e.g. `https://alist.example.com`). Defaults to `endpoint_url` with the trailing
    /// `/dav` removed. A trailing `/d` (old meaning of this field) is tolerated.
    pub public_base_url: Option<String>,
    /// Optional HTTP/HTTPS/SOCKS5 proxy URL.
    pub proxy_url: Option<String>,
    /// Accept an `http://` address for a server that is not on this machine or the local
    /// network. Off by default: the account password would cross the internet unencrypted.
    /// Left out of the file while it is off, so files written before it existed stay as
    /// they are.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_insecure_http: bool,
}

fn default_base_dir() -> String {
    "lightning-drop".into()
}

impl OpenListConfig {
    pub fn is_configured(&self) -> bool {
        !self.endpoint_url.trim().is_empty()
    }

    /// Check the settings the way the backend will use them, without connecting anywhere:
    /// for Settings to refuse a value before it is saved. Settings that leave OpenList
    /// unconfigured are valid. The error never repeats the value (it may hold a password).
    pub fn validate(&self) -> Result<(), StorageError> {
        if !self.is_configured() {
            return Ok(());
        }
        self.addresses()?;
        self.proxy_override()?;
        Ok(())
    }

    /// The per-service proxy (`proxy_url`), checked: `None` when none is set.
    pub fn proxy_override(&self) -> Result<Option<ProxyEndpoint>, StorageError> {
        match self.proxy_url.as_deref().map(str::trim) {
            Some(proxy) if !proxy.is_empty() => ProxyEndpoint::parse(proxy)
                .map(Some)
                .map_err(|_| StorageError::InvalidUrl("the proxy address is not valid".into())),
            _ => Ok(None),
        }
    }

    /// The network environment for a backend outside a running service: the proxy is
    /// `proxy_url` if set, otherwise what the environment variables say.
    pub(crate) fn standalone_net(&self) -> Result<NetEnv, StorageError> {
        let net = NetEnv::standalone();
        if let Some(proxy) = self.proxy_override()? {
            let mut settings = net.settings();
            settings.overrides.insert(Purpose::OpenList, proxy);
            net.set_settings(settings);
        }
        Ok(net)
    }

    /// What clients for this account are built for: [`Purpose::OpenList`] when they carry
    /// credentials (never sent in clear text through a remote proxy), otherwise
    /// [`Purpose::CloudDownload`] (nothing to expose, so a plain-http server stays reachable
    /// through any proxy). Both take the same route.
    pub(crate) fn purpose(&self, endpoint: &ConfiguredUrl) -> Purpose {
        let (username, password) = self.credentials(endpoint);
        if username.is_empty() && password.is_empty() {
            Purpose::CloudDownload
        } else {
            Purpose::OpenList
        }
    }

    /// The WebDAV address, checked.
    pub(crate) fn endpoint(&self) -> Result<ConfiguredUrl, StorageError> {
        let endpoint = parse_configured_url(&self.endpoint_url, "OpenList address")?;
        self.refuse_cleartext_to_the_internet(&endpoint.url)?;
        Ok(endpoint)
    }

    /// The OpenList site address (API and `/d/` links) that goes with `endpoint`, checked.
    pub(crate) fn site(&self, endpoint: &Url) -> Result<Url, StorageError> {
        let site = match self
            .public_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            // A trailing `/d` is what this field meant in early versions.
            Some(raw) => {
                without_last_segment(parse_configured_url(raw, "OpenList site address")?.url, "d")
            }
            None => without_last_segment(endpoint.clone(), "dav"),
        };
        self.refuse_cleartext_to_the_internet(&site)?;
        Ok(site)
    }

    /// The WebDAV address and the site address, checked.
    fn addresses(&self) -> Result<(ConfiguredUrl, Url), StorageError> {
        let endpoint = self.endpoint()?;
        let site = self.site(&endpoint.url)?;
        Ok((endpoint, site))
    }

    fn refuse_cleartext_to_the_internet(&self, url: &Url) -> Result<(), StorageError> {
        if url.scheme() == "http" && !self.allow_insecure_http && !is_local_network(url) {
            return Err(StorageError::InvalidUrl(
                "the OpenList address uses http:// for a server on the internet, which would \
                 send the password unencrypted; use https://, or allow insecure HTTP for \
                 OpenList in the settings"
                    .into(),
            ));
        }
        Ok(())
    }

    /// The account: what is typed into the account fields wins. Credentials written into the
    /// address (`https://user:pass@host/dav`) are used when the fields are empty, and are
    /// never left in the address itself.
    pub(crate) fn credentials(&self, endpoint: &ConfiguredUrl) -> (String, String) {
        if self.username.is_empty() && self.password.is_empty() {
            (
                endpoint.username.clone().unwrap_or_default(),
                endpoint.password.clone().unwrap_or_default(),
            )
        } else {
            (self.username.clone(), self.password.clone())
        }
    }
}

/// How long the backend waits for a server. The defaults suit real servers; tests shorten
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenListTimeouts {
    /// Establishing a connection.
    pub connect: Duration,
    /// A whole small request: folder operations, deletes, the API.
    pub control: Duration,
    /// A download that delivers nothing for this long has stalled.
    pub read_idle: Duration,
    /// An upload the server takes nothing of for this long has stalled.
    pub upload_idle: Duration,
    /// The least time to wait for the server's answer once a whole upload has been sent.
    /// More is allowed for larger uploads: see [`OpenListTimeouts::upload_answer_for`].
    pub upload_answer: Duration,
}

impl Default for OpenListTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            control: Duration::from_secs(20),
            read_idle: Duration::from_secs(60),
            upload_idle: Duration::from_secs(120),
            upload_answer: Duration::from_secs(120),
        }
    }
}

impl OpenListTimeouts {
    /// How long to wait for the answer to an upload of `len` bytes after its last byte was
    /// sent. OpenList answers only once it has pushed the file on to the storage behind it,
    /// which for a cloud drive can take as long as the upload itself.
    pub(crate) fn upload_answer_for(&self, len: u64) -> Duration {
        /// The slowest onward transfer that is still considered progress.
        const SLOWEST_BYTES_PER_SEC: u64 = 256 * 1024;
        self.upload_answer + Duration::from_secs(len / SLOWEST_BYTES_PER_SEC)
    }
}

/// A WebDAV account: the folder `base_dir` on the server at `endpoint`.
#[derive(Clone)]
pub struct WebDavBackend {
    /// Where the proxy for each request comes from.
    net: NetEnv,
    /// What the clients were built for (see [`OpenListConfig::purpose`]).
    purpose: Purpose,
    /// For everything that authenticates or changes something: never follows redirects.
    control: Client,
    /// For downloads: follows redirects, and gives up on a stream that stops.
    download: Client,
    /// The WebDAV root, without credentials and without a trailing slash.
    endpoint: Url,
    username: String,
    password: String,
    base_dir: String,
    timeouts: OpenListTimeouts,
}

impl WebDavBackend {
    pub fn new(cfg: &OpenListConfig) -> Result<Self, StorageError> {
        Self::with_timeouts(cfg, OpenListTimeouts::default())
    }

    /// A backend outside a running service: the proxy is `cfg.proxy_url` if set, otherwise
    /// what the environment variables say.
    pub fn with_timeouts(
        cfg: &OpenListConfig,
        timeouts: OpenListTimeouts,
    ) -> Result<Self, StorageError> {
        Self::with_net(cfg, timeouts, &cfg.standalone_net()?)
    }

    /// A backend whose requests take the routes of `net` (a service's network environment,
    /// which already holds the storage override).
    pub fn with_net(
        cfg: &OpenListConfig,
        timeouts: OpenListTimeouts,
        net: &NetEnv,
    ) -> Result<Self, StorageError> {
        if !cfg.is_configured() {
            return Err(StorageError::NotConfigured);
        }
        let endpoint = cfg.endpoint()?;
        Self::build(cfg, endpoint, timeouts, net)
    }

    /// The backend for an address that was already checked.
    pub(crate) fn build(
        cfg: &OpenListConfig,
        endpoint: ConfiguredUrl,
        timeouts: OpenListTimeouts,
        net: &NetEnv,
    ) -> Result<Self, StorageError> {
        let (username, password) = cfg.credentials(&endpoint);
        let purpose = cfg.purpose(&endpoint);
        let control = Self::control_client(net, purpose, &timeouts)?;
        // The user's own server may send a download on to storage on the local network.
        let own_server = FetchPolicy {
            allow_local_hosts: true,
        };
        let download = client_builder(net, purpose, &timeouts)
            .redirect(download_redirects(own_server))
            .read_timeout(timeouts.read_idle)
            .build()?;

        Ok(Self {
            net: net.clone(),
            purpose,
            control,
            download,
            endpoint: endpoint.url,
            username,
            password,
            base_dir: cfg.base_dir.trim().trim_matches('/').to_string(),
            timeouts,
        })
    }

    /// A client for requests that authenticate or change something: never redirected.
    pub(crate) fn control_client(
        net: &NetEnv,
        purpose: Purpose,
        timeouts: &OpenListTimeouts,
    ) -> Result<Client, StorageError> {
        Ok(client_builder(net, purpose, timeouts)
            .redirect(redirect::Policy::none())
            .build()?)
    }

    fn has_credentials(&self) -> bool {
        !self.username.is_empty() || !self.password.is_empty()
    }

    /// Refuse, before anything is sent, a request that would carry the account's
    /// credentials unencrypted through a proxy on another machine.
    pub(crate) fn check_credentials(&self) -> Result<(), StorageError> {
        if self.has_credentials() {
            self.net
                .check_credentials(Purpose::OpenList, &self.endpoint)?;
        }
        Ok(())
    }

    /// Whether requests to the server go through a proxy now.
    pub fn via_proxy(&self) -> bool {
        self.net.route(self.purpose, &self.endpoint).is_proxy()
    }

    #[cfg(test)]
    pub(crate) fn purpose_used(&self) -> Purpose {
        self.purpose
    }

    pub(crate) fn endpoint_url(&self) -> &Url {
        &self.endpoint
    }

    /// Path segments of `remote_path` relative to the WebDAV root (base_dir included).
    pub(crate) fn dav_segments<'a>(
        &'a self,
        remote_path: &'a str,
    ) -> impl Iterator<Item = &'a str> {
        dav_segments(&self.base_dir, remote_path)
    }

    fn remote_url(&self, remote_path: &str) -> Url {
        join_url(&self.endpoint, self.dav_segments(remote_path))
    }

    pub fn build_remote_url(&self, remote_path: &str) -> String {
        self.remote_url(remote_path).to_string()
    }

    fn apply_auth(&self, req: RequestBuilder) -> RequestBuilder {
        if self.username.is_empty() && self.password.is_empty() {
            req
        } else {
            req.basic_auth(&self.username, Some(&self.password))
        }
    }

    /// Send a small authenticated WebDAV request. It has a time limit and is not redirected.
    async fn send_control(&self, req: RequestBuilder) -> Result<Response, StorageError> {
        self.check_credentials()?;
        let resp = self
            .apply_auth(req)
            .timeout(self.timeouts.control)
            .send()
            .await?;
        refuse_redirect(resp)
    }

    async fn propfind(&self, url: Url, depth: &'static str) -> Result<Response, StorageError> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("a valid method name");
        self.send_control(self.control.request(propfind, url).header("Depth", depth))
            .await
    }
}

/// Path segments of `remote_path` below the WebDAV root, inside `base_dir`.
pub(crate) fn dav_segments<'a>(
    base_dir: &'a str,
    remote_path: &'a str,
) -> impl Iterator<Item = &'a str> {
    base_dir
        .split('/')
        .chain(remote_path.split('/'))
        .filter(|s| !s.is_empty())
}

/// Counts what an upload has handed to the connection, and when it last did.
struct UploadMeter {
    sent: AtomicU64,
    started: Instant,
    /// Milliseconds after `started` at which bytes were last taken.
    last_ms: AtomicU64,
}

impl Default for UploadMeter {
    fn default() -> Self {
        Self {
            sent: AtomicU64::new(0),
            started: Instant::now(),
            last_ms: AtomicU64::new(0),
        }
    }
}

impl UploadMeter {
    fn add(&self, bytes: u64) -> u64 {
        let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_ms.store(elapsed, Ordering::Relaxed);
        self.sent.fetch_add(bytes, Ordering::Relaxed) + bytes
    }

    fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    fn idle(&self) -> Duration {
        let last = Duration::from_millis(self.last_ms.load(Ordering::Relaxed));
        self.started.elapsed().saturating_sub(last)
    }
}

/// `base` with `segments` appended as percent-encoded path segments, so file names
/// containing `#`, `?`, `%` or spaces stay intact.
pub(crate) fn join_url<'a>(base: &Url, segments: impl IntoIterator<Item = &'a str>) -> Url {
    let mut url = base.clone();
    // Cannot fail: every base here went through `parse_configured_url`, which only lets
    // http(s) URLs through, and those always have path segments.
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty().extend(segments);
    }
    url
}

fn without_last_segment(mut url: Url, segment: &str) -> Url {
    let is_last = url.path_segments().and_then(|mut s| s.next_back()) == Some(segment);
    if is_last {
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop();
        }
    }
    url
}

/// A redirect is an answer to report, not an instruction to follow: see the module docs.
pub(crate) fn refuse_redirect(resp: Response) -> Result<Response, StorageError> {
    if !resp.status().is_redirection() {
        return Ok(resp);
    }
    let target = resp
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| resp.url().join(location).ok())
        // Only where it leads, not the whole address.
        .map(|url| origin_of(&url));
    Err(StorageError::HttpStatus {
        status: resp.status().as_u16(),
        message: match target {
            Some(target) => format!(
                "the server redirects to {target}; set the OpenList address to where the \
                 server really is"
            ),
            None => "the server answered with a redirect".into(),
        },
    })
}

async fn check_write_status(resp: Response) -> Result<(), StorageError> {
    match resp.status() {
        s if s.is_success() => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
        _ => Err(status_error(resp).await),
    }
}

/// One piece of a `PROPFIND` answer: a tag (opening or closing, by its name without any
/// namespace prefix) or the text between tags.
enum XmlPiece<'a> {
    Open { name: &'a str, empty: bool },
    Close(&'a str),
    Text(&'a str),
}

/// The pieces of an XML text, as far as a `PROPFIND` answer needs them: declarations,
/// comments and attributes are skipped.
fn xml_pieces(body: &str) -> impl Iterator<Item = XmlPiece<'_>> {
    let mut rest = body;
    std::iter::from_fn(move || loop {
        if rest.is_empty() {
            return None;
        }
        let Some(open) = rest.find('<') else {
            let text = rest;
            rest = "";
            return Some(XmlPiece::Text(text));
        };
        if open > 0 {
            let text = &rest[..open];
            rest = &rest[open..];
            return Some(XmlPiece::Text(text));
        }
        let Some(close) = rest.find('>') else {
            rest = "";
            return None;
        };
        let tag = &rest[1..close];
        rest = &rest[close + 1..];
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        let (closing, tag) = match tag.strip_prefix('/') {
            Some(tag) => (true, tag),
            None => (false, tag),
        };
        let empty = tag.ends_with('/');
        let name = tag
            .trim_end_matches('/')
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or_default();
        let local = name.rsplit(':').next().unwrap_or(name);
        return Some(if closing {
            XmlPiece::Close(local)
        } else {
            XmlPiece::Open { name: local, empty }
        });
    })
}

/// One `<response>` of a `PROPFIND` answer.
#[derive(Debug, Default, PartialEq, Eq)]
struct DavResponse {
    href: String,
    size: Option<u64>,
    is_dir: bool,
}

/// The `<response>` elements of a `PROPFIND` answer, whatever namespace prefix the server
/// uses. A property without a value (`<D:getcontentlength/>`) counts as absent.
fn dav_responses(body: &str) -> Vec<DavResponse> {
    let mut responses = Vec::new();
    let mut current: Option<DavResponse> = None;
    // The innermost open element, for attributing text.
    let mut open: Option<String> = None;
    let mut in_resourcetype = false;
    for piece in xml_pieces(body) {
        match piece {
            XmlPiece::Open { name, empty } => {
                let name = name.to_ascii_lowercase();
                match name.as_str() {
                    "response" if !empty => current = Some(DavResponse::default()),
                    "resourcetype" if !empty => in_resourcetype = true,
                    "collection" if in_resourcetype => {
                        if let Some(current) = current.as_mut() {
                            current.is_dir = true;
                        }
                    }
                    _ => {}
                }
                open = (!empty).then_some(name);
            }
            XmlPiece::Close(name) => {
                let name = name.to_ascii_lowercase();
                match name.as_str() {
                    "response" => responses.extend(current.take()),
                    "resourcetype" => in_resourcetype = false,
                    _ => {}
                }
                open = None;
            }
            XmlPiece::Text(text) => {
                let (Some(current), Some(open)) = (current.as_mut(), open.as_deref()) else {
                    continue;
                };
                match open {
                    "href" => current.href.push_str(text.trim()),
                    "getcontentlength" => current.size = text.trim().parse().ok(),
                    _ => {}
                }
            }
        }
    }
    responses
}

/// What a `Depth: 0` `PROPFIND` answer says about the object it was asked for.
fn object_from_propfind(body: &str) -> RemoteObject {
    match dav_responses(body).first() {
        Some(first) => RemoteObject {
            size: if first.is_dir { None } else { first.size },
            is_dir: first.is_dir,
        },
        // Not the usual shape: take what can be found.
        None => RemoteObject {
            size: content_length_from_propfind(body),
            is_dir: false,
        },
    }
}

/// The value of the first `getcontentlength` property in a `PROPFIND` answer, whatever
/// namespace prefix the server uses for it.
pub(crate) fn content_length_from_propfind(body: &str) -> Option<u64> {
    const PROPERTY: &str = "getcontentlength";
    let lower = body.to_ascii_lowercase();
    let after_name = &lower[lower.find(PROPERTY)? + PROPERTY.len()..];
    let tag_end = after_name.find('>')?;
    if after_name[..tag_end].trim_end().ends_with('/') {
        // `<D:getcontentlength/>`: the property exists but has no value.
        return None;
    }
    let value = &after_name[tag_end + 1..];
    value[..value.find('<')?].trim().parse().ok()
}

/// The decoded path segments of an `href`, which may be a path or a whole URL.
fn href_segments(href: &str) -> Option<Vec<String>> {
    let path = match Url::parse(href) {
        Ok(url) => url.path().to_owned(),
        Err(_) => href.split(['?', '#']).next().unwrap_or_default().to_owned(),
    };
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect()
}

#[async_trait]
impl StorageBackend for WebDavBackend {
    fn kind(&self) -> StorageKind {
        StorageKind::Webdav
    }

    /// The same for every kind of server at this address, so a share recorded before
    /// backends had kinds still finds its account.
    fn via_proxy(&self) -> bool {
        WebDavBackend::via_proxy(self)
    }

    fn origin_id(&self) -> String {
        let identity = format!("{}\n{}\n{}", self.endpoint, self.base_dir, self.username);
        blake3_hex(identity.as_bytes())[..32].to_owned()
    }

    fn uses_cleartext_http(&self) -> bool {
        self.endpoint.scheme() == "http"
    }

    fn serves(&self, url: &Url) -> bool {
        same_origin(url, &self.endpoint)
    }

    /// Check that the address is a WebDAV folder this account can use, creating the
    /// configured folder if it is not there yet.
    async fn test_connection(&self) -> Result<(), StorageError> {
        let url = self.remote_url("");
        let mut created = false;
        loop {
            let resp = self.propfind(url.clone(), "0").await?;
            return match resp.status() {
                // Only this answer proves a WebDAV server: a web page at the same
                // address answers 200 to anything.
                StatusCode::MULTI_STATUS => Ok(()),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
                StatusCode::NOT_FOUND if !created => {
                    // The folder may simply not exist yet.
                    self.ensure_dir("").await?;
                    created = true;
                    continue;
                }
                status if status.is_success() => Err(StorageError::Remote(
                    "the address answers, but not as a WebDAV folder; the OpenList address \
                     usually ends in /dav"
                        .into(),
                )),
                _ => Err(status_error(resp).await),
            };
        }
    }

    async fn ensure_dir(&self, remote_dir: &str) -> Result<(), StorageError> {
        let mkcol = Method::from_bytes(b"MKCOL").expect("a valid method name");
        let segments: Vec<&str> = self.dav_segments(remote_dir).collect();

        self.check_credentials()?;
        for depth in 1..=segments.len() {
            let url = join_url(&self.endpoint, segments[..depth].iter().copied());
            let resp = self
                .apply_auth(self.control.request(mkcol.clone(), url.clone()))
                .timeout(self.timeouts.control)
                .send()
                .await?;
            match resp.status() {
                // Created, or there already (405; some servers say 409 or plain success).
                StatusCode::CREATED
                | StatusCode::OK
                | StatusCode::NO_CONTENT
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::CONFLICT => {}
                // "It exists, and its address ends in a slash" is how some servers say
                // the folder is there. Any other redirect is refused like everywhere else.
                status if status.is_redirection() && redirects_to_itself(&resp, &url) => {}
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    return Err(StorageError::Unauthorized);
                }
                _ => return Err(status_error(refuse_redirect(resp)?).await),
            }
        }
        Ok(())
    }

    async fn stat(&self, remote_path: &str) -> Result<Option<RemoteObject>, StorageError> {
        let resp = self.propfind(self.remote_url(remote_path), "0").await?;
        match resp.status() {
            StatusCode::MULTI_STATUS => {
                let body = resp.text().await?;
                Ok(Some(object_from_propfind(&body)))
            }
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(StorageError::Unauthorized),
            _ => Err(status_error(resp).await),
        }
    }

    async fn list(&self, remote_dir: &str) -> Result<Vec<RemoteEntry>, StorageError> {
        let url = self.remote_url(remote_dir);
        let resp = self.propfind(url.clone(), "1").await?;
        let body = match resp.status() {
            StatusCode::MULTI_STATUS => resp.text().await?,
            StatusCode::NOT_FOUND => return Err(StorageError::NotFound("the folder".into())),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(StorageError::Unauthorized)
            }
            _ => return Err(status_error(resp).await),
        };
        let folder: Vec<String> = href_segments(url.path()).unwrap_or_default();
        let mut entries = Vec::new();
        for response in dav_responses(&body) {
            let Some(segments) = href_segments(&response.href) else {
                continue;
            };
            // Only what is directly inside the folder; the folder itself is listed too.
            let Some((name, parent)) = segments.split_last() else {
                continue;
            };
            if parent != folder.as_slice() {
                continue;
            }
            entries.push(RemoteEntry {
                name: name.clone(),
                object: RemoteObject {
                    size: if response.is_dir { None } else { response.size },
                    is_dir: response.is_dir,
                },
            });
        }
        Ok(entries)
    }

    /// A streamed upload cannot have one time limit: a large file legitimately takes hours.
    /// Instead it is watched. If the server takes no bytes for `upload_idle`, or does not
    /// answer within [`OpenListTimeouts::upload_answer_for`] after the last one, it has
    /// stalled and the upload ends with a timeout.
    async fn put(
        &self,
        remote_path: &str,
        body: ByteStream,
        len: u64,
        progress: Option<ProgressFn>,
    ) -> Result<(), StorageError> {
        self.check_credentials()?;
        let meter = Arc::new(UploadMeter::default());
        let counted = {
            let meter = meter.clone();
            body.inspect_ok(move |chunk| {
                let sent = meter.add(chunk.len() as u64);
                if let Some(progress) = &progress {
                    progress(sent.min(len), len);
                }
            })
        };
        let request = self
            .apply_auth(
                self.control
                    .put(self.remote_url(remote_path))
                    .header(header::CONTENT_LENGTH, len)
                    .body(reqwest::Body::wrap_stream(counted)),
            )
            .send();
        tokio::pin!(request);

        let tick = (self.timeouts.upload_idle / 4)
            .clamp(Duration::from_millis(20), Duration::from_secs(2));
        let resp = loop {
            tokio::select! {
                resp = &mut request => break resp?,
                () = tokio::time::sleep(tick) => {
                    let all_sent = meter.sent() >= len;
                    let (limit, what) = if all_sent {
                        (
                            self.timeouts.upload_answer_for(len),
                            "the server did not confirm the upload in time",
                        )
                    } else {
                        (self.timeouts.upload_idle, "the upload stalled")
                    };
                    if meter.idle() > limit {
                        return Err(StorageError::Io(io::Error::new(
                            io::ErrorKind::TimedOut,
                            what,
                        )));
                    }
                }
            }
        };
        check_write_status(refuse_redirect(resp)?).await
    }

    async fn get_range(&self, remote_path: &str, from: u64) -> Result<RangedGet, StorageError> {
        self.check_credentials()?;
        let url = self.remote_url(remote_path);
        ranged_get(
            |range| {
                let request = self.apply_auth(self.download.get(url.clone()));
                match range {
                    Some(start) => request.header(header::RANGE, format!("bytes={start}-")),
                    None => request,
                }
            },
            from,
            || StorageError::Unauthorized,
        )
        .await
    }

    /// Delete an object, or a folder with everything in it. Succeeds only when it is gone:
    /// already missing counts, and a server that says "deleted" is asked again whether the
    /// object is really no longer there.
    async fn delete(&self, remote_path: &str) -> Result<(), StorageError> {
        if remote_path.split('/').all(str::is_empty) {
            // That would be the whole drop folder, with everyone's shares in it.
            return Err(StorageError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to delete the storage folder itself",
            )));
        }
        let resp = self
            .send_control(self.control.delete(self.remote_url(remote_path)))
            .await?;
        match resp.status() {
            StatusCode::NOT_FOUND => return Ok(()),
            s if s.is_success() => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(StorageError::Unauthorized)
            }
            _ => return Err(status_error(resp).await),
        }
        match self.stat(remote_path).await? {
            None => Ok(()),
            Some(_) => Err(StorageError::Remote(
                "the server accepted the delete, but the object is still there".into(),
            )),
        }
    }

    /// One request with a whole-request time limit: small objects only.
    async fn put_bytes(&self, remote_path: &str, data: Vec<u8>) -> Result<(), StorageError> {
        let resp = self
            .send_control(self.control.put(self.remote_url(remote_path)).body(data))
            .await?;
        check_write_status(resp).await
    }
}

/// Whether a redirect only adds a trailing slash to the address that was asked for.
fn redirects_to_itself(resp: &Response, asked: &Url) -> bool {
    resp.headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| asked.join(location).ok())
        .is_some_and(|target| {
            same_origin(&target, asked)
                && target.path().trim_end_matches('/') == asked.path().trim_end_matches('/')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn propfind_sizes_are_read_whatever_the_prefix() {
        let size = content_length_from_propfind;
        assert_eq!(
            size("<D:prop><D:getcontentlength>1234</D:getcontentlength></D:prop>"),
            Some(1234)
        );
        assert_eq!(
            size("<d:getcontentlength> 7 </d:getcontentlength>"),
            Some(7)
        );
        assert_eq!(
            size("<getcontentlength xmlns=\"DAV:\">0</getcontentlength>"),
            Some(0)
        );
        assert_eq!(
            size("<lp1:GetContentLength>9</lp1:GetContentLength>"),
            Some(9)
        );
        assert_eq!(size("<D:getcontentlength/>"), None);
        assert_eq!(
            size("<D:resourcetype><D:collection/></D:resourcetype>"),
            None
        );
        assert_eq!(size("<D:getcontentlength>abc</D:getcontentlength>"), None);
        assert_eq!(size(""), None);
    }

    #[test]
    fn a_folder_listing_is_read_whatever_the_server_writes() {
        // Apache mod_dav style: absolute paths, `lp1` prefixes, the folder itself first.
        let apache = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:lp1="DAV:">
<D:response><D:href>/dav/drop/x.lenc/</D:href><D:propstat><D:prop>
<lp1:resourcetype><D:collection/></lp1:resourcetype></D:prop></D:propstat></D:response>
<D:response><D:href>/dav/drop/x.lenc/000</D:href><D:propstat><D:prop>
<lp1:resourcetype/><lp1:getcontentlength>100</lp1:getcontentlength></D:prop></D:propstat></D:response>
<D:response><D:href>http://host/dav/drop/x.lenc/a%20b</D:href><D:propstat><D:prop>
<lp1:resourcetype/><lp1:getcontentlength>7</lp1:getcontentlength></D:prop></D:propstat></D:response>
<D:response><D:href>/dav/drop/x.lenc/sub/</D:href><D:propstat><D:prop>
<lp1:resourcetype><D:collection/></lp1:resourcetype><lp1:getcontentlength/></D:prop></D:propstat></D:response>
</D:multistatus>"#;
        let responses = dav_responses(apache);
        assert_eq!(responses.len(), 4);
        assert!(responses[0].is_dir);
        assert_eq!(responses[1].size, Some(100));
        assert!(!responses[1].is_dir);
        assert_eq!(responses[2].href, "http://host/dav/drop/x.lenc/a%20b");
        assert!(responses[3].is_dir);
        assert_eq!(
            href_segments(&responses[2].href).unwrap(),
            ["dav", "drop", "x.lenc", "a b"]
        );

        // Lower-case prefixes and a default namespace.
        let other = "<multistatus xmlns=\"DAV:\"><response><href>/a/b</href><propstat><prop>\
                     <getcontentlength>3</getcontentlength><resourcetype></resourcetype>\
                     </prop></propstat></response></multistatus>";
        assert_eq!(
            dav_responses(other),
            [DavResponse {
                href: "/a/b".into(),
                size: Some(3),
                is_dir: false
            }]
        );
        assert_eq!(
            object_from_propfind(other),
            RemoteObject {
                size: Some(3),
                is_dir: false
            }
        );
    }
}
