//! Tokens of the relays in `network.relays` live in the secret store, not in config.toml.
//!
//! `RelayEntry::auth_token` is never serialized: config.toml and the config the frontend
//! gets carry no token. At startup [`load_relay_tokens`] moves a token still written in the
//! file (by hand, or by a development build of 0.2.0) into the secret store and saves the file
//! without it, then fills every entry's token in from the secret store, in memory only, for
//! the node's relay map. A settings save never carries tokens, so `replace_config` keeps the
//! ones in memory for the relays that are still listed. Tokens are set with
//! [`LightningService::set_relay_token`] and take effect at the next start, like the relay list.

use super::LightningService;
use crate::config::{AppConfig, RelayEntry};
use crate::error::{AppError, ErrorCode};
use lightning_secrets::{SecretKey, SecretStore, MAX_SECRET_LEN};
use reqwest::Url;
use serde::Serialize;
use std::path::Path;
use tracing::warn;

/// The secret-store key of the relay at `url`: by host and port, so a trailing slash or a
/// path does not make it another relay. `None` for an address no relay can have.
pub(crate) fn relay_token_key(url: &str) -> Option<SecretKey> {
    let url = Url::parse(url.trim()).ok()?;
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    SecretKey::relay(host, port).ok()
}

fn token_of(entry: &RelayEntry) -> Option<&str> {
    entry
        .auth_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

/// Move tokens written in the file into `secrets` (saving the file without them once they
/// are there), then fill each relay's token in from `secrets`. Runs on the blocking pool:
/// the keychain may ask the user.
pub(super) async fn load_relay_tokens(
    config: &mut AppConfig,
    secrets: &SecretStore,
    data_dir: &Path,
) {
    if config.network.relays.is_empty() {
        return;
    }
    let relays = config.network.relays.clone();
    let secrets = secrets.clone();
    let done = tokio::task::spawn_blocking(move || {
        let mut moved = false;
        let mut kept_in_file = false;
        let mut filled = relays;
        for entry in &mut filled {
            let Some(key) = relay_token_key(&entry.url) else {
                entry.auth_token = None;
                continue;
            };
            if let Some(token) = token_of(entry).map(str::to_owned) {
                match secrets.set(&key, &token) {
                    Ok(()) => moved = true,
                    Err(err) => {
                        // Used for this run as it is; the file keeps it until a later
                        // start can move it.
                        warn!(%err, "could not move a relay token into the secret store");
                        kept_in_file = true;
                    }
                }
                entry.auth_token = Some(token);
                continue;
            }
            entry.auth_token = match secrets.get(&key) {
                Ok(token) => token.map(|t| t.as_str().to_owned()),
                Err(err) => {
                    warn!(%err, "could not read a relay token from the secret store");
                    None
                }
            };
        }
        (filled, moved && !kept_in_file)
    })
    .await;
    let Ok((filled, save)) = done else {
        warn!("reading the relay tokens failed; the relays are used without them");
        return;
    };
    config.network.relays = filled;
    if save {
        // The file is written without the tokens (`auth_token` is never serialized).
        if let Err(err) = config.save(data_dir) {
            warn!(%err, "could not save the config after moving the relay tokens");
        }
    }
}

/// A settings save carries no tokens: keep the ones in memory for relays still listed.
pub(super) fn keep_relay_tokens(current: &AppConfig, next: &mut AppConfig) {
    for entry in &mut next.network.relays {
        // A token in the new settings themselves (only a hand-made call can send one) is
        // not taken: tokens come from the secret store.
        let key = relay_token_key(&entry.url);
        entry.auth_token = current
            .network
            .relays
            .iter()
            .find(|old| key.is_some() && relay_token_key(&old.url) == key)
            .and_then(|old| old.auth_token.clone());
    }
}

/// Whether a relay of `network.relays` has a token saved, for Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelayTokenState {
    pub url: String,
    pub token_saved: bool,
}

impl LightningService {
    /// Which relays of `network.relays` have a token in the secret store.
    pub fn relay_tokens(&self) -> Vec<RelayTokenState> {
        self.config()
            .network
            .relays
            .iter()
            .map(|entry| RelayTokenState {
                url: entry.url.clone(),
                token_saved: token_of(entry).is_some(),
            })
            .collect()
    }

    /// Save (or with `None` / `""` remove) the token of the relay at `url`, which must be in
    /// `network.relays`. Takes effect at the next start, like the relay list itself.
    pub async fn set_relay_token(&self, url: &str, token: Option<String>) -> anyhow::Result<()> {
        let token = token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        if token.as_ref().is_some_and(|t| t.len() > MAX_SECRET_LEN) {
            return Err(
                AppError::new(ErrorCode::InvalidInput, "the relay token is too long")
                    .for_field("network.relays")
                    .into(),
            );
        }
        let key = relay_token_key(url);
        let listed = key.is_some()
            && self
                .config()
                .network
                .relays
                .iter()
                .any(|entry| relay_token_key(&entry.url) == key);
        let Some(key) = key.filter(|_| listed) else {
            return Err(AppError::new(
                ErrorCode::InvalidConfig,
                "add the relay to the list before giving it a token",
            )
            .for_field("network.relays")
            .into());
        };
        let secrets = self.state.secrets.clone();
        let stored = token.clone();
        tokio::task::spawn_blocking(move || match &stored {
            Some(token) => secrets.set(&key, token),
            None => secrets.delete(&key).map(drop),
        })
        .await?
        .map_err(|err| {
            AppError::new(ErrorCode::SecretStoreUnavailable, err.to_string())
                .for_field("network.relays")
        })?;
        let mut cfg = self.state.config.write().expect("cfg lock");
        let key = relay_token_key(url);
        for entry in &mut cfg.network.relays {
            if relay_token_key(&entry.url) == key {
                entry.auth_token = token.clone();
            }
        }
        Ok(())
    }
}
