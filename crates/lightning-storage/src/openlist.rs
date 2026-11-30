//! OpenList: plain WebDAV storage ([`WebDavBackend`]) plus links for other people
//! ([`OpenListLinkIssuer`]), signed by the server through OpenList's JSON API.
//!
//! The `/d/` signature is an HMAC keyed with the OpenList *admin* token, so it is never
//! computed here: the scoped account logs in and asks `/api/fs/get` for the sign the server
//! computed.

use crate::endpoint::same_origin;
use crate::fetch::status_error;
use crate::webdav::{dav_segments, join_url, refuse_redirect};
use crate::{
    ByteStream, IssuedLink, LinkIssuer, OpenListConfig, OpenListTimeouts, ProgressFn, RangedGet,
    RemoteEntry, RemoteObject, StorageBackend, StorageError, StorageKind, WebDavBackend,
};
use async_trait::async_trait;
use lightning_netenv::{NetEnv, Purpose};
use reqwest::{header, Client, RequestBuilder};
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

/// The storage behind the current settings. Today these are always OpenList settings; with
/// several kinds of backend this is where the kind is chosen.
pub fn build_backend(cfg: &OpenListConfig) -> Result<Arc<dyn StorageBackend>, StorageError> {
    Ok(Arc::new(OpenListBackend::new(cfg)?))
}

/// Asks the OpenList API for server-signed `/d/` links.
#[derive(Clone)]
pub struct OpenListLinkIssuer {
    /// Where the proxy for each request comes from.
    net: NetEnv,
    /// Never follows redirects: the login carries the password.
    control: Client,
    /// The OpenList site root: the API and the `/d/` links live under it.
    site: Url,
    username: String,
    password: String,
    base_dir: String,
    timeouts: OpenListTimeouts,
}

#[derive(Deserialize)]
struct ApiResp<T> {
    code: u16,
    #[serde(default)]
    message: String,
    data: Option<T>,
}

#[derive(Deserialize)]
struct LoginData {
    token: String,
}

#[derive(Deserialize)]
struct MeData {
    #[serde(default)]
    base_path: String,
}

#[derive(Deserialize)]
struct FsGetData {
    #[serde(default)]
    sign: String,
}

impl OpenListLinkIssuer {
    #[cfg(test)]
    pub(crate) fn site_url(&self) -> &Url {
        &self.site
    }

    /// Refuse, before anything is sent, a login that would carry the account's credentials
    /// unencrypted through a proxy on another machine.
    fn check_credentials(&self) -> Result<(), StorageError> {
        if !self.username.is_empty() || !self.password.is_empty() {
            self.net.check_credentials(Purpose::OpenList, &self.site)?;
        }
        Ok(())
    }

    pub(crate) fn api_url(&self, call: &str) -> Url {
        join_url(&self.site, std::iter::once("api").chain(call.split('/')))
    }

    async fn api_call<T: serde::de::DeserializeOwned>(
        &self,
        req: RequestBuilder,
        what: &str,
    ) -> Result<T, StorageError> {
        self.check_credentials()?;
        let resp = refuse_redirect(req.timeout(self.timeouts.control).send().await?)?;
        if !resp.status().is_success() {
            return Err(match status_error(resp).await {
                StorageError::HttpStatus { status, message } => StorageError::HttpStatus {
                    status,
                    message: format!("OpenList {what}: {message}"),
                },
                other => other,
            });
        }
        // OpenList reports API errors in the JSON body (`code`), usually with HTTP 200.
        let body: ApiResp<T> = resp.json().await?;
        match (body.code, body.data) {
            (200, Some(data)) => Ok(data),
            (401 | 403, _) => Err(StorageError::Unauthorized),
            (code, _) => Err(StorageError::HttpStatus {
                status: code,
                message: format!("OpenList {what}: {}", body.message),
            }),
        }
    }

    /// Log in to the OpenList API. `None` for an account without a user name (guest access).
    async fn api_token(&self) -> Result<Option<String>, StorageError> {
        if self.username.is_empty() {
            return Ok(None);
        }
        let login: LoginData = self
            .api_call(
                self.control
                    .post(self.api_url("auth/login"))
                    .json(&serde_json::json!({
                        "username": self.username,
                        "password": self.password,
                    })),
                "login",
            )
            .await?;
        Ok(Some(login.token))
    }

    /// Where the account's files sit in the server's global tree. `/d/` paths are global.
    async fn api_base_path(&self, token: Option<&str>) -> Result<String, StorageError> {
        let Some(token) = token else {
            return Ok(String::new());
        };
        let me: MeData = self
            .api_call(
                self.control
                    .get(self.api_url("me"))
                    .header(header::AUTHORIZATION, token),
                "me",
            )
            .await?;
        Ok(me.base_path)
    }

    /// A browser-usable direct link (`/d/...?sign=...`) for an uploaded object: `/d/` paths
    /// are global, so the account's `base_path` (from `/api/me`) is prepended, and the sign
    /// is the one `/api/fs/get` returns. Built from the site address, which never holds
    /// credentials.
    async fn direct_link(&self, remote_path: &str) -> Result<String, StorageError> {
        let token = self.api_token().await?;
        let base_path = self.api_base_path(token.as_deref()).await?;

        let user_path = format!(
            "/{}",
            dav_segments(&self.base_dir, remote_path)
                .collect::<Vec<_>>()
                .join("/")
        );
        let mut request = self
            .control
            .post(self.api_url("fs/get"))
            .json(&serde_json::json!({ "path": user_path }));
        if let Some(token) = &token {
            request = request.header(header::AUTHORIZATION, token);
        }
        let obj: FsGetData = self.api_call(request, "fs/get").await?;

        let segments = std::iter::once("d")
            .chain(base_path.split('/'))
            .chain(dav_segments(&self.base_dir, remote_path))
            .filter(|s| !s.is_empty());
        let mut url = join_url(&self.site, segments);
        if !obj.sign.is_empty() {
            url.query_pairs_mut().append_pair("sign", &obj.sign);
        }
        Ok(url.to_string())
    }
}

#[async_trait]
impl LinkIssuer for OpenListLinkIssuer {
    /// The API answers and accepts the credentials. Without that, encrypted archives still
    /// upload, but their links only work on devices that use the same account.
    async fn check(&self) -> Result<(), StorageError> {
        let token = self.api_token().await?;
        self.api_base_path(token.as_deref()).await.map(drop)
    }

    /// The sign's lifetime follows the server's `link_expiration` setting, which a client
    /// cannot choose per link: `ttl` is not passed on, and the link has no expiry of its own
    /// (Lightning's TTL cleanup deletes the object instead).
    async fn issue_get_link(
        &self,
        remote_path: &str,
        _ttl: Option<Duration>,
    ) -> Result<IssuedLink, StorageError> {
        Ok(IssuedLink {
            url: self.direct_link(remote_path).await?,
            expires_at: None,
        })
    }

    fn max_ttl(&self) -> Option<Duration> {
        None
    }
}

/// An OpenList account: its WebDAV storage and its signed links.
#[derive(Clone)]
pub struct OpenListBackend {
    dav: WebDavBackend,
    links: OpenListLinkIssuer,
}

impl OpenListBackend {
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
        let site = cfg.site(&endpoint.url)?;
        let (username, password) = cfg.credentials(&endpoint);
        let purpose = cfg.purpose(&endpoint);
        let links = OpenListLinkIssuer {
            net: net.clone(),
            control: WebDavBackend::control_client(net, purpose, &timeouts)?,
            site,
            username,
            password,
            base_dir: cfg.base_dir.trim().trim_matches('/').to_string(),
            timeouts,
        };
        let dav = WebDavBackend::build(cfg, endpoint, timeouts, net)?;
        Ok(Self { dav, links })
    }

    /// The storage part alone.
    pub fn webdav(&self) -> &WebDavBackend {
        &self.dav
    }

    pub fn links(&self) -> &OpenListLinkIssuer {
        &self.links
    }

    pub fn build_remote_url(&self, remote_path: &str) -> String {
        self.dav.build_remote_url(remote_path)
    }
}

#[async_trait]
impl StorageBackend for OpenListBackend {
    fn kind(&self) -> StorageKind {
        StorageKind::Openlist
    }

    fn origin_id(&self) -> String {
        self.dav.origin_id()
    }

    fn via_proxy(&self) -> bool {
        self.dav.via_proxy()
    }

    /// The password is also posted to the site address for every link.
    fn uses_cleartext_http(&self) -> bool {
        self.dav.uses_cleartext_http() || self.links.site.scheme() == "http"
    }

    fn serves(&self, url: &Url) -> bool {
        same_origin(url, &self.links.site) || same_origin(url, self.dav.endpoint_url())
    }

    async fn test_connection(&self) -> Result<(), StorageError> {
        self.dav.test_connection().await
    }

    async fn ensure_dir(&self, remote_dir: &str) -> Result<(), StorageError> {
        self.dav.ensure_dir(remote_dir).await
    }

    async fn stat(&self, remote_path: &str) -> Result<Option<RemoteObject>, StorageError> {
        self.dav.stat(remote_path).await
    }

    async fn list(&self, remote_dir: &str) -> Result<Vec<RemoteEntry>, StorageError> {
        self.dav.list(remote_dir).await
    }

    async fn put(
        &self,
        remote_path: &str,
        body: ByteStream,
        len: u64,
        progress: Option<ProgressFn>,
    ) -> Result<(), StorageError> {
        self.dav.put(remote_path, body, len, progress).await
    }

    async fn get_range(&self, remote_path: &str, from: u64) -> Result<RangedGet, StorageError> {
        self.dav.get_range(remote_path, from).await
    }

    async fn delete(&self, remote_path: &str) -> Result<(), StorageError> {
        self.dav.delete(remote_path).await
    }

    async fn put_bytes(&self, remote_path: &str, data: Vec<u8>) -> Result<(), StorageError> {
        self.dav.put_bytes(remote_path, data).await
    }

    fn link_issuer(&self) -> Option<&dyn LinkIssuer> {
        Some(&self.links)
    }
}
