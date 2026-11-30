//! `[storage]`: the user's own cloud storage backends (WebDAV, OpenList).
//!
//! The data model holds any number of backends, each with a fixed random id that shares
//! will point at; the UI edits the default one only. No credential is ever written here: the
//! password of backend `<id>` lives in the secret store under `lightning/storage/<id>`
//! ([`StorageBackendConfig::secret_key`]).
//!
//! Versions up to 0.1.0 kept a single `[openlist]` section with the password in it. It is
//! still read ([`AppConfig::legacy_openlist`]) and turned into a backend once, by
//! [`migrate_legacy_openlist`], when the service starts.

use super::validate::ConfigIssue;
use super::AppConfig;
use lightning_secrets::{SecretError, SecretKey, SecretStore};
use lightning_storage::{OpenListConfig, StorageError};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use uuid::Uuid;

/// Which protocol a backend speaks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    /// Plain WebDAV (Nextcloud, a NAS, ...): stores objects, cannot issue public links.
    Webdav,
    /// OpenList (formerly AList): WebDAV plus download links signed by the server.
    #[default]
    Openlist,
}

/// One backend, as written in `[[storage.backends]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageBackendConfig {
    /// Random, fixed once created. Shares and the secret store refer to it. The nil id
    /// stands for "new" in a save request only.
    pub id: Uuid,
    pub kind: StorageKind,
    /// Shown on this device only.
    pub label: String,
    /// The WebDAV address, e.g. `https://pan.example.com/dav`.
    pub endpoint_url: String,
    pub username: String,
    /// The folder under the WebDAV root that Lightning uses.
    pub base_dir: String,
    /// OpenList only: the site address for its API and `/d/` links. Unset: the endpoint
    /// without its trailing `/dav`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_url: Option<String>,
    /// An HTTP(S)/SOCKS5 proxy for this backend only (taken over from `openlist.proxy_url`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    /// Accept `http://` for a server that is neither this machine nor on the local network:
    /// the password would cross the internet unencrypted. Off unless the user says so.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_insecure_http: bool,
}

impl Default for StorageBackendConfig {
    fn default() -> Self {
        Self {
            id: Uuid::nil(),
            kind: StorageKind::default(),
            label: String::new(),
            endpoint_url: String::new(),
            username: String::new(),
            base_dir: DEFAULT_BASE_DIR.into(),
            site_url: None,
            proxy_url: None,
            allow_insecure_http: false,
        }
    }
}

/// The folder a backend uses when none is given.
pub const DEFAULT_BASE_DIR: &str = "lightning-drop";

/// `[storage]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// The backend cloud delivery uses. Unset: cloud delivery is not set up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Uuid>,
    pub backends: Vec<StorageBackendConfig>,
}

impl StorageConfig {
    pub fn get(&self, id: Uuid) -> Option<&StorageBackendConfig> {
        self.backends.iter().find(|b| b.id == id)
    }

    /// The backend cloud delivery uses, if one is set up.
    pub fn default_backend(&self) -> Option<&StorageBackendConfig> {
        self.default.and_then(|id| self.get(id))
    }

    /// Whether cloud delivery has a usable default backend.
    pub fn is_configured(&self) -> bool {
        self.default_backend()
            .is_some_and(StorageBackendConfig::is_configured)
    }

    /// Insert `backend`, or replace the one with its id.
    pub fn upsert(&mut self, backend: StorageBackendConfig) {
        match self.backends.iter_mut().find(|b| b.id == backend.id) {
            Some(slot) => *slot = backend,
            None => self.backends.push(backend),
        }
    }

    /// Remove a backend. The default moves to the first one left. Returns whether it existed.
    pub fn remove(&mut self, id: Uuid) -> bool {
        let before = self.backends.len();
        self.backends.retain(|b| b.id != id);
        if self.default == Some(id) {
            self.default = self.backends.first().map(|b| b.id);
        }
        self.backends.len() != before
    }
}

impl StorageBackendConfig {
    /// Where its password is kept.
    pub fn secret_key(&self) -> SecretKey {
        secret_key(self.id)
    }

    pub fn is_configured(&self) -> bool {
        !self.endpoint_url.trim().is_empty()
    }

    /// Surrounding blanks removed, empty optional values unset, an empty folder back to the
    /// usual one.
    pub fn normalized(mut self) -> Self {
        let optional =
            |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        self.label = self.label.trim().to_owned();
        self.endpoint_url = self.endpoint_url.trim().to_owned();
        self.username = self.username.trim().to_owned();
        self.base_dir = self.base_dir.trim().trim_matches('/').to_owned();
        if self.base_dir.is_empty() {
            self.base_dir = DEFAULT_BASE_DIR.into();
        }
        self.site_url = optional(self.site_url);
        self.proxy_url = optional(self.proxy_url);
        if self.kind == StorageKind::Webdav {
            // Only OpenList has a site besides its WebDAV address.
            self.site_url = None;
        }
        self
    }

    /// The settings the WebDAV/OpenList client takes, with the password from the secret
    /// store.
    pub fn client_config(&self, password: &str) -> OpenListConfig {
        OpenListConfig {
            endpoint_url: self.endpoint_url.clone(),
            username: self.username.clone(),
            password: password.to_owned(),
            base_dir: self.base_dir.clone(),
            public_base_url: self.site_url.clone(),
            proxy_url: self.proxy_url.clone(),
            allow_insecure_http: self.allow_insecure_http,
        }
    }

    /// What is wrong with these settings, checked as the client will use them, without
    /// connecting anywhere. `None` when they can be saved (also when nothing is filled in).
    /// The message never repeats a value.
    pub fn issue(&self) -> Option<ConfigIssue> {
        let message = |err: StorageError| err.to_string();
        let check = |cfg: &OpenListConfig| cfg.validate();
        let full = self.client_config("");
        let err = check(&full).err()?;
        let without_proxy = OpenListConfig {
            proxy_url: None,
            ..full
        };
        if check(&without_proxy).is_ok() {
            return Some(ConfigIssue::new("storage.proxy_url", message(err)));
        }
        let without_site = OpenListConfig {
            public_base_url: None,
            ..without_proxy
        };
        let field = if check(&without_site).is_ok() {
            "storage.site_url"
        } else {
            "storage.endpoint_url"
        };
        Some(ConfigIssue::new(field, message(err)))
    }

    /// Whether the stored password would still go only where it went for `stored`.
    ///
    /// The webview never holds a password, so a save or a test without one means "the one
    /// stored". That is only honoured while it reaches the same servers as the same user: a
    /// webview that could point the saved credentials at another server (or, without TLS,
    /// through another proxy) would not need to read them.
    pub fn same_credential_targets(&self, stored: &Self) -> bool {
        CredentialTargets::of(self) == CredentialTargets::of(stored)
    }
}

pub(crate) fn secret_key(id: Uuid) -> SecretKey {
    SecretKey::storage(&id.to_string()).expect("a UUID is a valid key name")
}

/// Everything a backend's credentials are sent to, in a comparable form.
#[derive(Debug, PartialEq, Eq)]
struct CredentialTargets {
    /// Scheme, host and port of the WebDAV endpoint (Basic auth on every request).
    dav: String,
    /// The same for the site the OpenList API login goes to, when set separately.
    api: Option<String>,
    username: String,
    /// The proxy, when it could read the credentials: only for a server without TLS.
    cleartext_proxy: Option<String>,
}

impl CredentialTargets {
    fn of(config: &StorageBackendConfig) -> Self {
        let server_of = |url: &str| {
            let url = url.trim();
            match reqwest::Url::parse(url) {
                Ok(parsed) if parsed.has_host() => parsed.origin().ascii_serialization(),
                // Not usable as an address either; only the identical text is the same.
                _ => url.to_owned(),
            }
        };
        let set = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let dav = server_of(&config.endpoint_url);
        let api = set(&config.site_url)
            .filter(|_| config.kind == StorageKind::Openlist)
            .map(|url| server_of(&url));
        let encrypted = [Some(&dav), api.as_ref()]
            .into_iter()
            .flatten()
            .all(|server| server.starts_with("https://"));
        Self {
            dav,
            api,
            username: config.username.trim().to_owned(),
            cleartext_proxy: set(&config.proxy_url).filter(|_| !encrypted),
        }
    }
}

/// What [`migrate_legacy_openlist`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyMigration {
    /// There was no `[openlist]` section.
    Nothing,
    /// The section was empty and is gone.
    Dropped,
    /// It is the backend with this id now, its password in the secret store.
    Migrated(Uuid),
    /// The password could not be put into the secret store; the section is kept as it is
    /// and the next start tries again.
    Postponed,
}

impl LegacyMigration {
    /// Whether the config changed and has to be saved.
    pub fn changed(self) -> bool {
        matches!(self, Self::Dropped | Self::Migrated(_))
    }
}

/// Turn the `[openlist]` section of 0.1.0 into a `[[storage.backends]]` entry: the password
/// moves into the secret store, the section leaves the config. Blocking (the secret store);
/// the caller saves the config when [`LegacyMigration::changed`].
///
/// Safe to repeat after a crash between storing the password and saving the file: a backend
/// with the same server and user is reused instead of added a second time.
pub fn migrate_legacy_openlist(config: &mut AppConfig, secrets: &SecretStore) -> LegacyMigration {
    let Some(legacy) = config.legacy_openlist.take() else {
        return LegacyMigration::Nothing;
    };
    if !legacy.is_configured() {
        return LegacyMigration::Dropped;
    }
    let backend = StorageBackendConfig {
        id: Uuid::new_v4(),
        kind: StorageKind::Openlist,
        label: "OpenList".into(),
        endpoint_url: legacy.endpoint_url.clone(),
        username: legacy.username.clone(),
        base_dir: legacy.base_dir.clone(),
        site_url: legacy.public_base_url.clone(),
        proxy_url: legacy.proxy_url.clone(),
        allow_insecure_http: legacy.allow_insecure_http,
    }
    .normalized();
    let existing = config
        .storage
        .backends
        .iter()
        .find(|b| b.kind == StorageKind::Openlist && b.same_credential_targets(&backend))
        .map(|b| b.id);
    let id = existing.unwrap_or(backend.id);
    // A backend for the same account made since (in Settings, after a move that had to wait)
    // has the newer password: the one from 0.1.0 must not replace it.
    let newer_password = existing.is_some()
        && secrets
            .get(&secret_key(id))
            .is_ok_and(|found| found.is_some_and(|p| *p != legacy.password));
    if !legacy.password.is_empty() && !newer_password {
        if let Err(err) = secrets.set(&secret_key(id), &legacy.password) {
            warn!(
                err = secret_error_kind(&err),
                "could not move the OpenList password into the secret store; trying again next start"
            );
            config.legacy_openlist = Some(legacy);
            return LegacyMigration::Postponed;
        }
    }
    if existing.is_none() {
        config.storage.backends.push(backend);
    }
    if config.storage.default_backend().is_none() {
        config.storage.default = Some(id);
    }
    info!("moved the OpenList settings to [storage], the password to the secret store");
    LegacyMigration::Migrated(id)
}

/// A fixed word for logs: the message of the system's error is not needed there.
pub(crate) fn secret_error_kind(err: &SecretError) -> &'static str {
    match err {
        SecretError::Unavailable(_) => "unavailable",
        SecretError::TooLong { .. } => "too_long",
        SecretError::Io(_) => "io",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy(endpoint: &str, password: &str) -> OpenListConfig {
        OpenListConfig {
            endpoint_url: endpoint.into(),
            username: "alice".into(),
            password: password.into(),
            base_dir: "drops".into(),
            public_base_url: Some("https://pan.example.com".into()),
            proxy_url: Some("socks5://127.0.0.1:1080".into()),
            allow_insecure_http: false,
        }
    }

    fn with_legacy(section: Option<OpenListConfig>) -> AppConfig {
        AppConfig {
            legacy_openlist: section,
            ..Default::default()
        }
    }

    #[test]
    fn an_old_section_becomes_the_default_backend_and_its_password_a_secret() {
        let secrets = SecretStore::memory();
        let mut config = with_legacy(Some(legacy("https://pan.example.com/dav", "s3cret")));

        let outcome = migrate_legacy_openlist(&mut config, &secrets);
        let LegacyMigration::Migrated(id) = outcome else {
            panic!("{outcome:?}");
        };
        assert!(outcome.changed());
        assert_eq!(config.legacy_openlist, None);
        assert_eq!(config.storage.default, Some(id));
        let backend = config.storage.get(id).unwrap();
        assert_eq!(backend.kind, StorageKind::Openlist);
        assert_eq!(backend.endpoint_url, "https://pan.example.com/dav");
        assert_eq!(backend.username, "alice");
        assert_eq!(backend.base_dir, "drops");
        assert_eq!(backend.site_url.as_deref(), Some("https://pan.example.com"));
        assert_eq!(
            backend.proxy_url.as_deref(),
            Some("socks5://127.0.0.1:1080")
        );
        assert_eq!(
            secrets
                .get(&backend.secret_key())
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("s3cret")
        );
        // The file written afterwards holds no password and no [openlist].
        let text = toml::to_string_pretty(&config).unwrap();
        assert!(!text.contains("s3cret"), "{text}");
        assert!(!text.contains("[openlist]"), "{text}");
        assert!(text.contains("[[storage.backends]]"), "{text}");

        // Once only.
        assert_eq!(
            migrate_legacy_openlist(&mut config, &secrets),
            LegacyMigration::Nothing
        );
        assert_eq!(config.storage.backends.len(), 1);
    }

    #[test]
    fn an_empty_old_section_is_dropped() {
        let secrets = SecretStore::memory();
        let mut config = with_legacy(Some(OpenListConfig::default()));
        assert_eq!(
            migrate_legacy_openlist(&mut config, &secrets),
            LegacyMigration::Dropped
        );
        assert_eq!(config.legacy_openlist, None);
        assert!(config.storage.backends.is_empty());
        assert_eq!(config.storage.default, None);
    }

    #[test]
    fn without_an_old_section_nothing_happens() {
        let secrets = SecretStore::memory();
        let mut config = with_legacy(None);
        let before = config.clone();
        assert_eq!(
            migrate_legacy_openlist(&mut config, &secrets),
            LegacyMigration::Nothing
        );
        assert_eq!(config.storage, before.storage);
    }

    #[test]
    fn no_password_means_no_secret() {
        let secrets = SecretStore::memory();
        let mut config = with_legacy(Some(legacy("https://pan.example.com/dav", "")));
        let LegacyMigration::Migrated(id) = migrate_legacy_openlist(&mut config, &secrets) else {
            panic!()
        };
        assert!(secrets.get(&secret_key(id)).unwrap().is_none());
    }

    #[test]
    fn a_migration_repeated_after_a_crash_reuses_the_backend() {
        let secrets = SecretStore::memory();
        let mut config = with_legacy(Some(legacy("https://pan.example.com/dav", "s3cret")));
        let LegacyMigration::Migrated(first) = migrate_legacy_openlist(&mut config, &secrets)
        else {
            panic!()
        };
        // The file was not saved: the old section comes back on the next start.
        config.legacy_openlist = Some(legacy("https://pan.example.com/dav", "s3cret"));
        assert_eq!(
            migrate_legacy_openlist(&mut config, &secrets),
            LegacyMigration::Migrated(first)
        );
        assert_eq!(config.storage.backends.len(), 1);
    }

    #[test]
    fn a_password_set_since_is_not_replaced_by_the_old_one() {
        let secrets = SecretStore::memory();
        let mut config = with_legacy(Some(legacy("https://pan.example.com/dav", "s3cret")));
        let LegacyMigration::Migrated(id) = migrate_legacy_openlist(&mut config, &secrets) else {
            panic!()
        };
        secrets.set(&secret_key(id), "newer").unwrap();
        config.legacy_openlist = Some(legacy("https://pan.example.com/dav", "s3cret"));
        assert_eq!(
            migrate_legacy_openlist(&mut config, &secrets),
            LegacyMigration::Migrated(id)
        );
        assert_eq!(
            secrets
                .get(&secret_key(id))
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("newer")
        );
    }

    #[test]
    fn a_store_that_refuses_keeps_the_old_section() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the file should be: every write fails.
        let path = dir.path().join("secrets.json");
        std::fs::create_dir(&path).unwrap();
        let secrets = SecretStore::file(&path);
        let original = legacy("https://pan.example.com/dav", "s3cret");
        let mut config = with_legacy(Some(original.clone()));
        let outcome = migrate_legacy_openlist(&mut config, &secrets);
        assert_eq!(outcome, LegacyMigration::Postponed);
        assert!(!outcome.changed());
        assert_eq!(config.legacy_openlist, Some(original));
        assert!(config.storage.backends.is_empty());
    }

    #[test]
    fn the_stored_password_only_goes_where_it_went_before() {
        let stored = StorageBackendConfig {
            id: Uuid::new_v4(),
            endpoint_url: "https://pan.example.com/dav".into(),
            username: "alice".into(),
            ..Default::default()
        };
        let same = StorageBackendConfig {
            base_dir: "elsewhere".into(),
            label: "renamed".into(),
            endpoint_url: "https://pan.example.com/dav/".into(),
            ..stored.clone()
        };
        assert!(same.same_credential_targets(&stored));
        // Plain WebDAV sends it to fewer places than OpenList, not to others.
        let webdav = StorageBackendConfig {
            kind: StorageKind::Webdav,
            ..stored.clone()
        }
        .normalized();
        assert!(webdav.same_credential_targets(&stored));
        for moved in [
            StorageBackendConfig {
                endpoint_url: "https://evil.example.com/dav".into(),
                ..stored.clone()
            },
            StorageBackendConfig {
                username: "mallory".into(),
                ..stored.clone()
            },
            StorageBackendConfig {
                site_url: Some("https://evil.example.com".into()),
                ..stored.clone()
            },
            StorageBackendConfig {
                endpoint_url: "http://pan.example.com/dav".into(),
                ..stored.clone()
            },
        ] {
            assert!(!moved.same_credential_targets(&stored), "{moved:?}");
        }
        // A proxy matters only when it could read the password.
        let proxied = StorageBackendConfig {
            proxy_url: Some("http://proxy.example.com:8080".into()),
            ..stored.clone()
        };
        assert!(proxied.same_credential_targets(&stored));
        let plain = StorageBackendConfig {
            endpoint_url: "http://192.168.1.5:5244/dav".into(),
            ..stored.clone()
        };
        let plain_proxied = StorageBackendConfig {
            proxy_url: Some("http://proxy.example.com:8080".into()),
            ..plain.clone()
        };
        assert!(!plain_proxied.same_credential_targets(&plain));
    }

    #[test]
    fn unusable_addresses_name_their_field() {
        let field = |backend: StorageBackendConfig| backend.issue().map(|i| i.field);
        let base = StorageBackendConfig {
            endpoint_url: "https://nas.example.com/dav".into(),
            ..Default::default()
        };
        assert_eq!(field(base.clone()), None);
        assert_eq!(field(StorageBackendConfig::default()), None);
        assert_eq!(
            field(StorageBackendConfig {
                endpoint_url: "nas.local:5244/dav".into(),
                ..base.clone()
            }),
            Some("storage.endpoint_url")
        );
        assert_eq!(
            field(StorageBackendConfig {
                site_url: Some("http://nas.example.com".into()),
                ..base.clone()
            }),
            Some("storage.site_url")
        );
        assert_eq!(
            field(StorageBackendConfig {
                proxy_url: Some("::not a proxy::".into()),
                ..base.clone()
            }),
            Some("storage.proxy_url")
        );
        // Cleartext to the internet only when the user said so.
        let cleartext = StorageBackendConfig {
            endpoint_url: "http://nas.example.com/dav".into(),
            ..base.clone()
        };
        assert_eq!(field(cleartext.clone()), Some("storage.endpoint_url"));
        assert_eq!(
            field(StorageBackendConfig {
                allow_insecure_http: true,
                ..cleartext
            }),
            None
        );
    }

    #[test]
    fn normalizing_trims_and_fills_in_the_folder() {
        let backend = StorageBackendConfig {
            kind: StorageKind::Webdav,
            endpoint_url: "  https://dav.example.com/remote.php/dav  ".into(),
            username: " bob ".into(),
            base_dir: " /".into(),
            site_url: Some("https://ignored.example.com".into()),
            proxy_url: Some("   ".into()),
            ..Default::default()
        }
        .normalized();
        assert_eq!(
            backend.endpoint_url,
            "https://dav.example.com/remote.php/dav"
        );
        assert_eq!(backend.username, "bob");
        assert_eq!(backend.base_dir, DEFAULT_BASE_DIR);
        assert_eq!(backend.site_url, None);
        assert_eq!(backend.proxy_url, None);
    }

    #[test]
    fn removing_the_default_moves_it_to_the_next_backend() {
        let a = StorageBackendConfig {
            id: Uuid::new_v4(),
            ..Default::default()
        };
        let b = StorageBackendConfig {
            id: Uuid::new_v4(),
            ..Default::default()
        };
        let mut storage = StorageConfig {
            default: Some(a.id),
            backends: vec![a.clone(), b.clone()],
        };
        assert!(storage.remove(a.id));
        assert_eq!(storage.default, Some(b.id));
        assert!(!storage.remove(a.id));
        assert!(storage.remove(b.id));
        assert_eq!(storage.default, None);
    }
}
