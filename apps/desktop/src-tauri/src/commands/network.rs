//! Network status, proxy and relay credentials.

use super::*;

/// How requests leave this computer now: the proxy in force, the relay's route, TUN mode.
#[tauri::command]
pub async fn get_network_status(state: State<'_, DesktopState>) -> CmdResult<NetworkStatus> {
    Ok(state.service().await?.network_status())
}

/// Settings' "Test connection": reach the relay, the default storage backend and (when this
/// build updates itself) the update manifest, each the way real traffic goes. Sends no
/// credentials; at most about 15 seconds.
#[tauri::command]
pub async fn test_network(state: State<'_, DesktopState>) -> CmdResult<ConnectionTest> {
    let service = state.service().await?;
    let manifest = state.updater.manifest_to_test(&service.config().updater);
    Ok(service.test_connection(manifest).await)
}

/// The manual proxy's user name and whether a password is saved for it (never the password).
#[tauri::command]
pub async fn get_proxy_credentials(state: State<'_, DesktopState>) -> CmdResult<ProxyCredentials> {
    Ok(state.service().await?.proxy_credentials().await)
}

/// Save the manual proxy's password in the system keychain; `None` or empty removes it.
#[tauri::command]
pub async fn set_proxy_password(
    state: State<'_, DesktopState>,
    password: Option<String>,
) -> CmdResult<ProxyCredentials> {
    let password = validate::secret("proxy password", password)?;
    let service = state.service().await?;
    service.set_proxy_password(password).await
}

/// Which relays of `network.relays` have a token saved (never the tokens).
#[tauri::command]
pub async fn list_relay_tokens(state: State<'_, DesktopState>) -> CmdResult<Vec<RelayTokenState>> {
    Ok(state.service().await?.relay_tokens())
}

/// Save a relay's token in the system keychain; `None` or empty removes it. Takes effect at
/// the next start, like the relay list.
#[tauri::command]
pub async fn set_relay_token(
    state: State<'_, DesktopState>,
    url: String,
    token: Option<String>,
) -> CmdResult<Vec<RelayTokenState>> {
    validate::relay_url(&url)?;
    let token = validate::secret("relay token", token)?;
    let service = state.service().await?;
    service
        .set_relay_token(&url, token)
        .await
        .map_err(error::core)?;
    Ok(service.relay_tokens())
}
