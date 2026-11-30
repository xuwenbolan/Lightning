//! The user's cloud storage backends: the settings in `[storage]` and their passwords in the
//! secret store.
//!
//! A password is written here and read by the backends, never handed back out: a webview
//! learns only *that* one is stored (`has_password`). An empty password in a save or a test
//! means "the stored one", and only while it would still reach the same servers as the same
//! user ([`StorageBackendConfig::same_credential_targets`]); a save that points a backend
//! elsewhere without a new password drops the stored one.
//!
//! The secret store blocks (macOS may ask the user), so every call to it runs on the
//! blocking pool.

use super::cloud::StorageCheck;
use super::LightningService;
use crate::config::{
    secret_error_kind, secret_key, StorageBackendConfig, StorageConfig, StorageKind,
};
use crate::error::{AppError, ErrorCode};
use crate::state::CoreState;
use lightning_netenv::NetEnv;
use lightning_secrets::{SecretError, SecretStore, Zeroizing};
use lightning_storage::{
    OpenListBackend, OpenListConfig, StorageBackend, StorageError, WebDavBackend,
};
use serde::Serialize;
use std::sync::Arc;
use tracing::{debug, warn};
use uuid::Uuid;

pub use lightning_secrets::SecretBackend;

/// A backend as Settings sees it: its settings, and whether a password is stored for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageBackendView {
    #[serde(flatten)]
    pub config: StorageBackendConfig,
    pub has_password: bool,
}

/// Everything Settings shows about cloud storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageSettings {
    pub default: Option<Uuid>,
    pub backends: Vec<StorageBackendView>,
    /// Where the passwords are kept.
    pub secret_backend: SecretBackend,
    /// There is no system keychain here, the passwords are in a file only this user can
    /// read: Settings says so.
    pub fallback_in_use: bool,
}

/// What this feature remembers while the service runs.
#[derive(Default)]
pub(crate) struct StorageState {
    /// Held by every change to the backends, across the secret store and the config file.
    edits: tokio::sync::Mutex<()>,
}

/// Why no client could be built for a backend.
#[derive(Debug)]
pub(crate) enum BackendUnavailable {
    /// The settings: none, or unusable.
    Settings(StorageError),
    /// The password could not be read.
    Secrets(SecretError),
}

impl From<BackendUnavailable> for anyhow::Error {
    fn from(err: BackendUnavailable) -> Self {
        match err {
            BackendUnavailable::Settings(err) => err.into(),
            BackendUnavailable::Secrets(err) => secrets_error(err),
        }
    }
}

/// A secret store failure as the UI is told about it. The message never holds a value.
fn secrets_error(err: SecretError) -> anyhow::Error {
    match err {
        SecretError::TooLong { max, .. } => AppError::new(
            ErrorCode::InvalidInput,
            format!("the password is too long (at most {max} bytes)"),
        )
        .for_field("storage.password")
        .into(),
        err => AppError::new(ErrorCode::SecretStoreUnavailable, err.to_string()).into(),
    }
}

fn no_such_backend() -> anyhow::Error {
    AppError::new(ErrorCode::InvalidInput, "there is no such storage backend").into()
}

/// Run a secret store call on the blocking pool.
async fn blocking<T: Send + 'static>(
    secrets: &SecretStore,
    call: impl FnOnce(&SecretStore) -> Result<T, SecretError> + Send + 'static,
) -> Result<T, SecretError> {
    let secrets = secrets.clone();
    tokio::task::spawn_blocking(move || call(&secrets))
        .await
        .unwrap_or_else(|err| Err(SecretError::Unavailable(format!("the call failed: {err}"))))
}

impl CoreState {
    pub(crate) async fn stored_password(
        &self,
        id: Uuid,
    ) -> Result<Option<Zeroizing<String>>, SecretError> {
        blocking(&self.secrets, move |s| s.get(&secret_key(id))).await
    }

    async fn store_password(
        &self,
        id: Uuid,
        password: Zeroizing<String>,
    ) -> Result<(), SecretError> {
        blocking(&self.secrets, move |s| s.set(&secret_key(id), &password)).await
    }

    async fn forget_password(&self, id: Uuid) -> Result<bool, SecretError> {
        blocking(&self.secrets, move |s| s.delete(&secret_key(id))).await
    }

    /// The client settings for backend `id` (`None`: the default one), password included.
    /// A config whose `[openlist]` section could not be moved yet (the secret store refused
    /// at startup) still works through that section.
    pub(crate) async fn storage_client_config(
        &self,
        id: Option<Uuid>,
    ) -> Result<(StorageKind, OpenListConfig), BackendUnavailable> {
        let cfg = self.config();
        let backend = match id {
            Some(id) => cfg.storage.get(id),
            None => cfg.storage.default_backend(),
        };
        let Some(backend) = backend.filter(|b| b.is_configured()) else {
            return match &cfg.legacy_openlist {
                Some(legacy) if id.is_none() && cfg.storage.backends.is_empty() => {
                    Ok((StorageKind::Openlist, legacy.clone()))
                }
                _ => Err(BackendUnavailable::Settings(StorageError::NotConfigured)),
            };
        };
        let password = self
            .stored_password(backend.id)
            .await
            .map_err(BackendUnavailable::Secrets)?;
        Ok((
            backend.kind,
            backend.client_config(password.as_deref().map_or("", String::as_str)),
        ))
    }

    /// A client for backend `id` (`None`: the default one).
    pub(crate) async fn storage_backend(
        &self,
        id: Option<Uuid>,
    ) -> Result<Arc<dyn StorageBackend>, BackendUnavailable> {
        let (kind, settings) = self.storage_client_config(id).await?;
        build_backend(kind, &settings, &self.net.env).map_err(BackendUnavailable::Settings)
    }

    /// The default backend, if one is set up (not the `[openlist]` section of 0.1.0).
    pub(crate) fn default_storage_id(&self) -> Option<Uuid> {
        self.config()
            .storage
            .default_backend()
            .filter(|b| b.is_configured())
            .map(|b| b.id)
    }

    /// A client for the configured backend whose fingerprint (`origin_id`: address, folder
    /// and user) is `fp`, as named by a link for the sender's own devices. `None` when no
    /// backend here is that account.
    pub(crate) async fn storage_backend_with_fingerprint(
        &self,
        fp: &str,
    ) -> Option<Result<Arc<dyn StorageBackend>, BackendUnavailable>> {
        let cfg = self.config();
        // The fingerprint needs no password: compare first, read the secret for the match only.
        let id = cfg.storage.backends.iter().find_map(|backend| {
            let probe =
                build_backend(backend.kind, &backend.client_config(""), &NetEnv::direct()).ok()?;
            (probe.origin_id() == fp).then_some(backend.id)
        })?;
        Some(self.storage_backend(Some(id)).await)
    }
}

impl LightningService {
    /// The backends, which one is the default, and where their passwords are kept.
    pub async fn storage_settings(&self) -> anyhow::Result<StorageSettings> {
        let storage = self.config().storage;
        let mut backends = Vec::with_capacity(storage.backends.len());
        for config in storage.backends {
            let has_password = match self.state.stored_password(config.id).await {
                Ok(found) => found.is_some(),
                Err(err) => {
                    warn!(
                        err = secret_error_kind(&err),
                        "could not look up a storage password"
                    );
                    false
                }
            };
            backends.push(StorageBackendView {
                config,
                has_password,
            });
        }
        Ok(StorageSettings {
            default: storage.default,
            backends,
            secret_backend: self.state.secrets.backend(),
            fallback_in_use: self.state.secrets.fallback_in_use(),
        })
    }

    /// Add a backend (nil id) or change one, and store `password` for it if one is given.
    /// Without one, the stored password is kept if the backend still reaches the same servers
    /// as the same user, and forgotten otherwise. The first backend, or any with
    /// `make_default`, becomes the default. Refused with `invalid_config` (and the field) for
    /// settings that cannot work.
    pub async fn save_storage_backend(
        &self,
        backend: StorageBackendConfig,
        password: Option<String>,
        make_default: bool,
    ) -> anyhow::Result<StorageSettings> {
        let _edit = self.state.storage.edits.lock().await;
        let mut backend = backend.normalized();
        if let Some(issue) = backend.issue() {
            return Err(issue.into_error().into());
        }
        let password = password.filter(|p| !p.is_empty()).map(Zeroizing::new);
        let stored = if backend.id.is_nil() {
            backend.id = Uuid::new_v4();
            None
        } else {
            Some(
                self.config()
                    .storage
                    .get(backend.id)
                    .cloned()
                    .ok_or_else(no_such_backend)?,
            )
        };
        let id = backend.id;
        // The old password must not follow the settings to another server: it goes before
        // the settings change, so a failure in between leaves it nowhere it should not be.
        if stored
            .as_ref()
            .is_some_and(|stored| !backend.same_credential_targets(stored))
        {
            self.state
                .forget_password(id)
                .await
                .map_err(secrets_error)?;
        }
        self.change_storage(|storage| {
            storage.upsert(backend);
            if make_default || storage.default_backend().is_none() {
                storage.default = Some(id);
            }
        })?;
        if let Some(password) = password {
            self.state
                .store_password(id, password)
                .await
                .map_err(secrets_error)?;
        }
        self.storage_settings().await
    }

    /// Remove a backend and its password. If it was the default, the next one is.
    pub async fn delete_storage_backend(&self, id: Uuid) -> anyhow::Result<StorageSettings> {
        let _edit = self.state.storage.edits.lock().await;
        if self.config().storage.get(id).is_none() {
            return Err(no_such_backend());
        }
        self.change_storage(|storage| {
            storage.remove(id);
        })?;
        if let Err(err) = self.state.forget_password(id).await {
            // The settings are gone, so nothing will use it again.
            warn!(
                err = secret_error_kind(&err),
                "could not remove the password of a deleted storage backend"
            );
        }
        self.storage_settings().await
    }

    /// Store a new password for a backend; an empty one forgets the stored one.
    pub async fn set_storage_password(
        &self,
        id: Uuid,
        password: String,
    ) -> anyhow::Result<StorageSettings> {
        let _edit = self.state.storage.edits.lock().await;
        if self.config().storage.get(id).is_none() {
            return Err(no_such_backend());
        }
        if password.is_empty() {
            self.state
                .forget_password(id)
                .await
                .map_err(secrets_error)?;
        } else {
            self.state
                .store_password(id, Zeroizing::new(password))
                .await
                .map_err(secrets_error)?;
        }
        self.storage_settings().await
    }

    /// Check backend settings as typed, saved or not: the folder is usable (it is created if
    /// missing), and whether public links can be signed. Without a `password`, the stored one
    /// is used under the rule of [`save_storage_backend`](Self::save_storage_backend).
    pub async fn test_storage(
        &self,
        backend: StorageBackendConfig,
        password: Option<String>,
    ) -> anyhow::Result<StorageCheck> {
        let backend = backend.normalized();
        if !backend.is_configured() {
            return Err(StorageError::NotConfigured.into());
        }
        if let Some(issue) = backend.issue() {
            return Err(issue.into_error().into());
        }
        let password = match password.filter(|p| !p.is_empty()) {
            Some(typed) => Some(Zeroizing::new(typed)),
            None => match self.config().storage.get(backend.id) {
                Some(stored) if backend.same_credential_targets(stored) => self
                    .state
                    .stored_password(stored.id)
                    .await
                    .map_err(secrets_error)?,
                _ => None,
            },
        };
        let settings = backend.client_config(password.as_deref().map_or("", String::as_str));
        // The settings being checked may name another proxy than the saved ones.
        let net = self.state.net.env_for_openlist(&settings);
        let client = build_backend(backend.kind, &settings, &net)?;
        client.test_connection().await?;
        let public_links = match client.link_issuer() {
            Some(issuer) => match issuer.check().await {
                Ok(()) => true,
                Err(err) => {
                    debug!(
                        kind = err.kind(),
                        "the storage will not issue download links"
                    );
                    false
                }
            },
            None => false,
        };
        Ok(StorageCheck {
            public_links,
            cleartext_http: client.uses_cleartext_http(),
        })
    }

    /// Apply `change` to `[storage]` and save the config.
    fn change_storage(&self, change: impl FnOnce(&mut StorageConfig)) -> anyhow::Result<()> {
        let mut current = self.state.config.write().expect("cfg lock");
        let mut next = current.clone();
        change(&mut next.storage);
        next.save(&self.state.data_dir)?;
        *current = next;
        Ok(())
    }
}

/// The client for a backend of this kind: plain WebDAV stores only, OpenList also has the
/// server sign download links.
/// Its requests take the routes of `net` (the service's network environment; only the
/// fingerprint of a backend built with [`NetEnv::direct`] is used, nothing is sent).
pub(crate) fn build_backend(
    kind: StorageKind,
    settings: &OpenListConfig,
    net: &NetEnv,
) -> Result<Arc<dyn StorageBackend>, StorageError> {
    let timeouts = Default::default();
    Ok(match kind {
        StorageKind::Webdav => Arc::new(WebDavBackend::with_net(settings, timeouts, net)?),
        StorageKind::Openlist => Arc::new(OpenListBackend::with_net(settings, timeouts, net)?),
    })
}

/// Move a 0.1.0 `[openlist]` section into `[storage]` and the secret store, and save the
/// config if that changed it. Runs once at startup, before anything uses the config.
pub(super) async fn migrate_legacy_storage(
    config: &mut crate::config::AppConfig,
    secrets: &SecretStore,
    data_dir: &std::path::Path,
) -> Option<Uuid> {
    config.legacy_openlist.as_ref()?;
    let mut working = config.clone();
    let secrets = secrets.clone();
    let dir = data_dir.to_path_buf();
    let migrated = tokio::task::spawn_blocking(move || {
        // The file as 0.1.0 wrote it is kept before anything leaves it, so going back to
        // 0.1.0 can restore it. Without that copy nothing is moved; this run uses the section
        // as it is, and the next start tries again.
        if let Err(err) = crate::config::back_up_before_migration(&dir) {
            warn!(%err, "could not keep a copy of config.toml; moving the OpenList settings next start");
            return (working, crate::config::LegacyMigration::Postponed);
        }
        let outcome = crate::config::migrate_legacy_openlist(&mut working, &secrets);
        (working, outcome)
    })
    .await;
    let Ok((migrated, outcome)) = migrated else {
        warn!("moving the OpenList settings failed; trying again next start");
        return None;
    };
    if !outcome.changed() {
        return None;
    }
    if let Err(err) = migrated.save(data_dir) {
        // The password is in the secret store already; the next start finds the same backend
        // again and does not add a second one.
        warn!(%err, "could not save the config after moving the OpenList settings");
    }
    *config = migrated;
    match outcome {
        crate::config::LegacyMigration::Migrated(id) => Some(id),
        _ => None,
    }
}

impl CoreState {
    /// Give the cloud archives that do not name their backend yet the one they are on: the
    /// configured backend with the account they remember, or, for archives of 0.1.0 (which
    /// remember none), the backend just made from its `[openlist]` section, which was the
    /// only account it had. Archives that match nothing keep using the default backend.
    pub(super) fn backfill_share_storage_ids(&self, migrated: Option<Uuid>) {
        let cfg = self.config();
        if cfg.storage.backends.is_empty() {
            return;
        }
        let shares = match self.db.list_shares() {
            Ok(shares) => shares,
            Err(err) => {
                warn!(%err, "could not list shares to name their storage backends");
                return;
            }
        };
        let fingerprints: Vec<(String, Uuid)> = cfg
            .storage
            .backends
            .iter()
            .filter_map(|b| {
                let probe = build_backend(b.kind, &b.client_config(""), &NetEnv::direct()).ok()?;
                Some((probe.origin_id(), b.id))
            })
            .collect();
        for share in shares {
            if share.mode != lightning_proto::ShareMode::CloudArchive || share.storage_id.is_some()
            {
                continue;
            }
            let id = match share.cloud.as_ref().and_then(|c| c.origin.as_deref()) {
                Some(origin) => fingerprints
                    .iter()
                    .find(|(fp, _)| fp == origin)
                    .map(|(_, id)| *id),
                None => migrated,
            };
            let Some(id) = id else { continue };
            if let Err(err) = self.db.update_share(share.id, |row| {
                if row.storage_id.is_none() {
                    row.storage_id = Some(id);
                }
            }) {
                warn!(%err, share_id = %share.id, "could not name a share's storage backend");
            }
        }
    }
}

#[cfg(test)]
impl CoreState {
    /// Point the default backend at `settings` (or remove every backend when they are not
    /// configured), as a user would in Settings. Each call makes a new backend.
    pub(crate) fn use_storage_for_test(&self, settings: &OpenListConfig) {
        let mut cfg = self.config.write().unwrap();
        cfg.legacy_openlist = None;
        if !settings.is_configured() {
            cfg.storage = StorageConfig::default();
            return;
        }
        let backend = StorageBackendConfig {
            id: Uuid::new_v4(),
            kind: StorageKind::Openlist,
            label: String::new(),
            endpoint_url: settings.endpoint_url.clone(),
            username: settings.username.clone(),
            base_dir: settings.base_dir.clone(),
            site_url: settings.public_base_url.clone(),
            proxy_url: settings.proxy_url.clone(),
            allow_insecure_http: settings.allow_insecure_http,
        };
        if !settings.password.is_empty() {
            self.secrets
                .set(&backend.secret_key(), &settings.password)
                .unwrap();
        }
        cfg.storage = StorageConfig {
            default: Some(backend.id),
            backends: vec![backend],
        };
    }
}
