use super::*;
use crate::error::ErrorCode;
use serde_json::json;
use tempfile::tempdir;

fn field(err: &anyhow::Error) -> (ErrorCode, Option<String>) {
    let app = AppError::from(err);
    (app.code, app.field)
}

/// A refused save changes nothing: not the settings in memory, not the file.
#[tokio::test]
async fn a_refused_save_leaves_everything_as_it_was() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    svc.update_config(svc.config()).unwrap();
    let on_disk = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    let before = svc.config();

    let mut cfg = svc.config();
    cfg.theme = "dark".into();
    // Not 0: the test services already run their bridge on port 0 (any free port), and only
    // a changed value is judged.
    cfg.bridge.port = 1;
    let err = svc.update_config(cfg).unwrap_err();
    assert_eq!(
        field(&err),
        (ErrorCode::InvalidConfig, Some("bridge.port".into()))
    );

    let mut cfg = svc.config();
    cfg.network.custom_relay_url = Some("relay.example.com".into());
    let err = svc.update_config(cfg).unwrap_err();
    assert_eq!(
        field(&err),
        (
            ErrorCode::InvalidConfig,
            Some("network.custom_relay_url".into())
        )
    );

    let mut cfg = svc.config();
    cfg.download_dir = "relative/dir".into();
    let err = svc.update_config(cfg).unwrap_err();
    assert_eq!(field(&err).1.as_deref(), Some("download_dir"));

    let after = svc.config();
    assert_eq!(after.theme, before.theme);
    assert_eq!(after.bridge.port, before.bridge.port);
    assert_eq!(after.network.custom_relay_url, None);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("config.toml")).unwrap(),
        on_disk
    );
    svc.shutdown().await;
}

/// What a partial payload used to do: the keys it leaves out took their defaults, i.e. new
/// random ids and the sharing switches on.
#[tokio::test]
async fn a_whole_config_with_other_ids_is_refused() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let before = svc.config();

    // `{"theme": "dark"}` read as a whole `AppConfig`, as the desktop command does.
    let partial: AppConfig = serde_json::from_value(json!({ "theme": "dark" })).unwrap();
    let err = svc.update_config(partial).unwrap_err();
    assert_eq!(
        field(&err),
        (ErrorCode::InvalidConfig, Some("device_id".into()))
    );

    let mut new_install = svc.config();
    new_install.telemetry.install_id = uuid::Uuid::new_v4();
    let err = svc.update_config(new_install).unwrap_err();
    assert_eq!(field(&err).1.as_deref(), Some("telemetry.install_id"));

    let after = svc.config();
    assert_eq!(after.device_id, before.device_id);
    assert_eq!(after.telemetry.install_id, before.telemetry.install_id);
    svc.shutdown().await;
}

#[tokio::test]
async fn a_patch_changes_only_what_it_names() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut cfg = svc.config();
    cfg.clipboard.enabled = false;
    cfg.clipboard.sync_with_trusted_devices = false;
    cfg.network.custom_relay_url = Some("https://relay.example.com".into());
    svc.update_config(cfg).unwrap();
    let before = svc.config();

    let stored = svc
        .update_config_patch(json!({ "theme": "dark", "clipboard": { "max_history": 50 } }))
        .unwrap();
    assert_eq!(stored.theme, "dark");
    assert_eq!(stored.clipboard.max_history, 50);
    // Everything not named is untouched: ids, privacy switches, the rest of the group.
    assert_eq!(stored.device_id, before.device_id);
    assert_eq!(stored.telemetry.install_id, before.telemetry.install_id);
    assert!(!stored.clipboard.enabled);
    assert!(!stored.clipboard.sync_with_trusted_devices);
    assert!(!stored.telemetry.enabled);
    assert_eq!(stored.device_name, before.device_name);
    assert_eq!(
        AppConfig::load(dir.path()).config.clipboard.max_history,
        50,
        "saved"
    );

    // `null` clears an optional value.
    let stored = svc
        .update_config_patch(json!({ "network": { "custom_relay_url": null } }))
        .unwrap();
    assert_eq!(stored.network.custom_relay_url, None);

    // A patch cannot change an id either, and a wrong type is a config error.
    let err = svc
        .update_config_patch(json!({ "device_id": uuid::Uuid::new_v4() }))
        .unwrap_err();
    assert_eq!(field(&err).1.as_deref(), Some("device_id"));
    let err = svc
        .update_config_patch(json!({ "bridge": { "port": "eighty" } }))
        .unwrap_err();
    assert_eq!(field(&err).0, ErrorCode::InvalidConfig);
    let err = svc.update_config_patch(json!(["theme"])).unwrap_err();
    assert_eq!(field(&err).0, ErrorCode::InvalidConfig);
    assert_eq!(svc.config().theme, "dark");
    svc.shutdown().await;
}
