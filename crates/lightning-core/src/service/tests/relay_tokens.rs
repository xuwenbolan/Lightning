//! Relay tokens are kept in the secret store: a token written in config.toml is moved there
//! at start, the file and the config the frontend sees carry none, and the relay map still
//! gets it.

use super::*;
use crate::config::RelayEntry;
use crate::error::ErrorCode;
use tempfile::tempdir;

async fn start_with(dir: &std::path::Path, cfg: AppConfig) -> Arc<LightningService> {
    LightningService::start_with_options(
        dir.to_path_buf(),
        cfg,
        StateDb::open_in_memory().unwrap(),
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::LocalLoopback(MemoryLookup::new()),
        false,
    )
    .await
    .unwrap()
}

fn relay_tokens_in_use(svc: &LightningService) -> Vec<Option<String>> {
    match svc.config().network.relay_choice() {
        Ok(lightning_net::RelayChoice::Custom { relays, .. }) => {
            relays.into_iter().map(|r| r.auth_token).collect()
        }
        other => panic!("a custom relay list: {other:?}"),
    }
}

#[tokio::test]
async fn a_token_in_the_config_file_moves_into_the_secret_store() {
    let dir = tempdir().unwrap();
    // What a hand-edited (or development build's) config.toml looks like.
    let mut cfg = AppConfig::default();
    cfg.network.relays = vec![
        RelayEntry {
            url: "https://relay.example.com".into(),
            auth_token: None,
        },
        RelayEntry {
            url: "https://other.example.com:8443/".into(),
            auth_token: None,
        },
    ];
    cfg.save(dir.path()).unwrap();
    let raw = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    let raw = raw.replacen(
        "url = \"https://relay.example.com\"",
        "url = \"https://relay.example.com\"\nauth_token = \"s3cret-token\"",
        1,
    );
    std::fs::write(dir.path().join("config.toml"), raw).unwrap();
    let loaded = AppConfig::load(dir.path()).config;
    assert_eq!(
        loaded.network.relays[0].auth_token.as_deref(),
        Some("s3cret-token")
    );

    let svc = start_with(dir.path(), loaded).await;
    let on_disk = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert!(!on_disk.contains("s3cret-token"), "{on_disk}");
    assert!(on_disk.contains("relay.example.com"));
    // Not in what the frontend gets either, but the relay map has it.
    let json = serde_json::to_string(&svc.config()).unwrap();
    assert!(!json.contains("s3cret-token") && !json.contains("auth_token"));
    assert_eq!(
        relay_tokens_in_use(&svc),
        [Some("s3cret-token".to_string()), None]
    );
    assert_eq!(
        svc.relay_tokens()
            .iter()
            .map(|r| r.token_saved)
            .collect::<Vec<_>>(),
        [true, false]
    );

    // A settings save (which carries no tokens) keeps it.
    let mut edited = svc.config();
    for entry in &mut edited.network.relays {
        entry.auth_token = None;
    }
    edited.device_name = "Renamed".into();
    svc.update_config(edited).unwrap();
    assert_eq!(
        relay_tokens_in_use(&svc)[0].as_deref(),
        Some("s3cret-token")
    );
    svc.shutdown().await;
    drop(svc);

    // The next start reads it from the secret store.
    let again = start_with(dir.path(), AppConfig::load(dir.path()).config).await;
    assert_eq!(
        relay_tokens_in_use(&again)[0].as_deref(),
        Some("s3cret-token")
    );
    assert!(!std::fs::read_to_string(dir.path().join("config.toml"))
        .unwrap()
        .contains("s3cret-token"));

    // Set for the other relay (same host and port, another spelling), then removed.
    again
        .set_relay_token("https://OTHER.example.com:8443", Some("t2".into()))
        .await
        .unwrap();
    assert_eq!(relay_tokens_in_use(&again)[1].as_deref(), Some("t2"));
    again
        .set_relay_token("https://relay.example.com/", None)
        .await
        .unwrap();
    assert_eq!(relay_tokens_in_use(&again)[0], None);
    let err = again
        .set_relay_token("https://not-listed.example.com", Some("x".into()))
        .await
        .unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::InvalidConfig);
    again.shutdown().await;
}
