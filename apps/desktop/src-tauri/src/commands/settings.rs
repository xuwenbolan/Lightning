//! Settings, onboarding, the login item, shortcuts, diagnostics, the Explorer menu, updates.

use super::*;

/// What `update_config` reports back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigApplied {
    pub material: Material,
    pub shortcut_errors: ShortcutErrors,
}

/// The config as Settings sends it back: the core's config plus what the shell stores itself.
#[derive(Debug, Deserialize)]
pub struct ConfigInput {
    #[serde(flatten)]
    core: AppConfig,
    /// Missing when the sender does not know the setting: what is stored stays.
    #[serde(default)]
    notifications: Option<NotificationPrefs>,
}

#[derive(Debug, Deserialize)]
pub struct OnboardingPayload {
    pub device_name: String,
    pub locale: String,
    pub shortcuts: HotkeyConfig,
    pub telemetry_enabled: bool,
    #[serde(default)]
    pub autostart: bool,
    /// "Your name". Missing (an older page) or empty: not set, the device name is shown.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Show the name to others. Missing (an older page): the setting stays as it is.
    #[serde(default)]
    pub share_identity: Option<bool>,
}

/// Save the config and apply it. A shortcut that cannot be registered does not fail the save;
/// it is reported in the result so Settings can show it next to the field.
#[tauri::command]
pub async fn update_config(
    app: AppHandle,
    state: State<'_, DesktopState>,
    config: ConfigInput,
) -> CmdResult<ConfigApplied> {
    let service = state.service().await?;
    let _serial = state.lock_config().await;
    let ConfigInput {
        core: config,
        notifications,
    } = config;
    let stored = service.config();
    validate::config(&config, &stored)?;
    // Login item first: if it cannot be changed, the setting is not saved either.
    apply_autostart(&app, config.autostart)?;
    let previous_prefs = state.prefs.get();
    if let Some(notifications) = notifications {
        state
            .prefs
            .set(DesktopPrefs {
                notifications,
                ..previous_prefs
            })
            .map_err(error::core)?;
    }
    if let Err(err) = service.update_config(config.clone()) {
        // One save from the user's point of view: both files change or neither does.
        let _ = state.prefs.set(previous_prefs);
        return Err(error::core(err));
    }
    if config.updater.auto_check_and_download && !stored.updater.auto_check_and_download {
        state.updater.check_soon();
    }
    Ok(state.apply_config(&app, &config))
}

#[tauri::command]
pub async fn complete_onboarding(
    app: AppHandle,
    state: State<'_, DesktopState>,
    payload: OnboardingPayload,
) -> CmdResult<ConfigView> {
    let service = state.service().await?;
    let _serial = state.lock_config().await;
    let device_name = validate::display_name(&payload.device_name)?;
    let display_name = validate::your_name(payload.display_name.as_deref())?;
    validate::locale(&payload.locale)?;
    let mut cfg = service.config();
    cfg.device_name = device_name;
    cfg.display_name = display_name;
    if let Some(share) = payload.share_identity {
        cfg.privacy.share_identity = share;
    }
    cfg.locale = payload.locale;
    cfg.shortcuts = payload.shortcuts;
    cfg.telemetry.enabled = payload.telemetry_enabled;
    cfg.onboarding_completed = true;
    // A login item that cannot be registered should not block finishing setup.
    cfg.autostart = apply_autostart(&app, payload.autostart).is_ok() && payload.autostart;
    service.update_config(cfg.clone()).map_err(error::core)?;
    state.apply_config(&app, &cfg);
    Ok(ConfigView::new(&cfg, &state.prefs.get()))
}

/// Register or remove the login item (macOS LaunchAgent, Windows Run key) to match the setting.
pub fn apply_autostart(app: &AppHandle, enabled: bool) -> CmdResult<()> {
    let launcher = app.autolaunch();
    if launcher.is_enabled().unwrap_or(false) == enabled {
        return Ok(());
    }
    let result = if enabled {
        launcher.enable()
    } else {
        launcher.disable()
    };
    result.map_err(error::core)
}

/// Stop or resume the global shortcuts while Settings records a new combo: a registered combo
/// never reaches the webview, it triggers its action instead.
#[tauri::command]
pub async fn set_shortcuts_suspended(
    app: AppHandle,
    state: State<'_, DesktopState>,
    suspended: bool,
) -> CmdResult<ShortcutErrors> {
    // Resuming reads the shortcuts from the config, which needs the core.
    state.service().await?;
    let _serial = state.lock_config().await;
    Ok(state.suspend_shortcuts(&app, suspended))
}

#[tauri::command]
pub async fn export_diagnostics(
    state: State<'_, DesktopState>,
    dest_zip: String,
) -> CmdResult<u64> {
    let service = state.service().await?;
    let dest = validate::diagnostics_destination(&dest_zip, &state.data_dir)?;
    // The core writes the zip on the blocking pool.
    service
        .export_diagnostics_async(dest)
        .await
        .map_err(error::core)
}

#[tauri::command]
pub async fn register_win11_context_menu(
    state: State<'_, DesktopState>,
    enable: bool,
) -> CmdResult<()> {
    let service = state.service().await?;
    // The same lock as `update_config`, which also writes desktop.json.
    let _serial = state.lock_config().await;
    if enable {
        let lang = crate::i18n::Lang::resolve(&service.config().locale);
        win_context_menu::register_context_menu(crate::i18n::strings(lang).context_menu_send)
            .map_err(internal)?;
    } else {
        win_context_menu::unregister_context_menu().map_err(internal)?;
    }
    // Remembered so that the start-up registration never brings a removed entry back.
    let prefs = state.prefs.get();
    state
        .prefs
        .set(DesktopPrefs {
            explorer_menu_removed: !enable,
            ..prefs
        })
        .map_err(error::core)
}

/// The updater's state. Answers at once, also while the core is still starting.
#[tauri::command]
pub fn get_update_status(state: State<'_, DesktopState>) -> UpdateStatus {
    state.updater.status()
}

/// Check now and download a newer version if there is one. Resolves with the version that is
/// ready to install, or nothing when up to date.
#[tauri::command]
pub async fn check_for_updates(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> CmdResult<Option<String>> {
    let service = state.service().await?;
    // The step that failed, and why, is in `UpdateStatus::last_error` as well.
    state
        .updater
        .check_and_download(&app, &service)
        .await
        .map_err(internal)
}

/// Install the downloaded update and restart; see `Updater::install` for `force`. Answers
/// before the restart happens. An update can only be pending once the core runs, so there is
/// nothing to wait for.
#[tauri::command]
pub fn apply_pending_update(
    app: AppHandle,
    state: State<'_, DesktopState>,
    force: bool,
) -> CmdResult<InstallOutcome> {
    let service = state
        .service_if_ready()
        .ok_or_else(|| internal("Lightning is still starting"))?;
    Ok(state.updater.install(&app, &service, force))
}

/// Take back "install when the transfers have ended".
#[tauri::command]
pub fn cancel_pending_update(app: AppHandle, state: State<'_, DesktopState>) -> UpdateStatus {
    state.updater.cancel_deferred_install(&app);
    state.updater.status()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_may_send_the_config_back_with_or_without_the_shell_keys() {
        let stored = AppConfig::default();
        let view =
            serde_json::to_value(ConfigView::new(&stored, &DesktopPrefs::default())).unwrap();

        // A frontend that knows the notification switch.
        let mut with_switch = view.clone();
        with_switch["notifications"]["transfer_received"] = false.into();
        let input: ConfigInput = serde_json::from_value(with_switch).unwrap();
        assert_eq!(
            input.notifications,
            Some(NotificationPrefs {
                transfer_received: false
            })
        );
        assert_eq!(input.core.device_id, stored.device_id);
        assert_eq!(input.core.bridge.port, stored.bridge.port);
        assert_eq!(input.core.download_dir, stored.download_dir);

        // One that predates it sends the core's config only.
        let plain = serde_json::to_value(&stored).unwrap();
        let input: ConfigInput = serde_json::from_value(plain).unwrap();
        assert_eq!(input.notifications, None);
        assert_eq!(input.core.device_id, stored.device_id);
    }

    #[test]
    fn onboarding_takes_the_name_and_the_switch_and_an_older_page_sends_neither() {
        let shortcuts = serde_json::to_value(HotkeyConfig::default()).unwrap();
        let payload: OnboardingPayload = serde_json::from_value(serde_json::json!({
            "device_name": "Mac",
            "locale": "auto",
            "shortcuts": shortcuts,
            "telemetry_enabled": false,
            "autostart": true,
            "display_name": "Anna",
            "share_identity": false,
        }))
        .unwrap();
        assert_eq!(payload.display_name.as_deref(), Some("Anna"));
        assert_eq!(payload.share_identity, Some(false));

        let older: OnboardingPayload = serde_json::from_value(serde_json::json!({
            "device_name": "Mac",
            "locale": "auto",
            "shortcuts": shortcuts,
            "telemetry_enabled": false,
        }))
        .unwrap();
        assert_eq!(older.display_name, None);
        assert_eq!(older.share_identity, None);
    }
}
