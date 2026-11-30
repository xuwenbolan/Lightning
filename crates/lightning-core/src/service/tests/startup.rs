use super::*;
use lightning_net::RelayChoice;
use tempfile::tempdir;

/// A relay URL is free text in Settings, and iroh refuses to start on one it cannot parse:
/// `relay.example.com` used to keep the app from launching until config.toml was edited by
/// hand. An unusable value is now left out, and reported.
#[test]
fn an_unusable_relay_url_is_left_out_and_reported() {
    let discovery_for = |relay: Option<&str>| {
        let mut config = AppConfig::default();
        config.network.custom_relay_url = relay.map(String::from);
        let (discovery, notice) = production_discovery(&config, &NetEnv::direct());
        let DiscoveryConfig::Production { relays, .. } = discovery else {
            panic!("production discovery expected");
        };
        let url = match relays {
            RelayChoice::Default => None,
            RelayChoice::Custom {
                relays,
                with_defaults,
            } => {
                assert!(!with_defaults, "the single relay replaces n0's");
                Some(relays[0].url.clone())
            }
        };
        (url, notice)
    };

    for typo in [
        "relay.example.com",
        "https//relay.example.com",
        "localhost:3340",
    ] {
        assert_eq!(
            discovery_for(Some(typo)),
            (None, Some(StartupNotice::RelayUrlIgnored)),
            "{typo}"
        );
    }
    assert_eq!(
        discovery_for(Some(" https://relay.example.com ")),
        (Some("https://relay.example.com".to_string()), None)
    );
    assert_eq!(discovery_for(None), (None, None));
    assert_eq!(discovery_for(Some("  ")), (None, None));

    // The same for an entry of the list: the usable ones are kept, next to n0's.
    let mut config = AppConfig::default();
    config.network.relays = vec![
        crate::config::RelayEntry {
            url: "relay.example.com".into(),
            auth_token: None,
        },
        crate::config::RelayEntry {
            url: "https://ok.example.com".into(),
            auth_token: Some("t".into()),
        },
    ];
    let (discovery, notice) = production_discovery(&config, &NetEnv::direct());
    assert_eq!(notice, Some(StartupNotice::RelayUrlIgnored));
    let DiscoveryConfig::Production { relays, .. } = discovery else {
        panic!("production discovery expected");
    };
    assert_eq!(
        relays,
        RelayChoice::Custom {
            relays: vec![lightning_net::RelaySpec {
                url: "https://ok.example.com".into(),
                auth_token: Some("t".into()),
            }],
            with_defaults: true,
        }
    );
}

#[test]
fn startup_notices_serialize_for_the_frontend() {
    let recovered = StartupNotice::ConfigRecovered(crate::config::ConfigRecovery {
        backup_path: Some("/data/config.toml.bad-20261129-101500".into()),
        reset_keys: vec!["bridge.port".into()],
        full_reset: false,
    });
    assert_eq!(
        serde_json::to_value(&recovered).unwrap(),
        serde_json::json!({
            "kind": "config_recovered",
            "backup_path": "/data/config.toml.bad-20261129-101500",
            "reset_keys": ["bridge.port"],
            "full_reset": false,
        })
    );
    assert_eq!(
        serde_json::to_value(StartupNotice::RelayUrlIgnored).unwrap(),
        serde_json::json!({ "kind": "relay_url_ignored" })
    );
}

#[tokio::test]
async fn update_config_is_what_the_next_load_reads() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    // Only `LightningService::start` loads a config file, so only it can have notices.
    assert!(svc.startup_notices().is_empty());

    let mut cfg = svc.config();
    cfg.device_name = "Renamed".into();
    cfg.clipboard.sync_with_trusted_devices = false;
    svc.update_config(cfg).unwrap();
    assert_eq!(svc.config().device_name, "Renamed");

    let loaded = AppConfig::load(dir.path());
    assert_eq!(loaded.recovery, None);
    assert_eq!(loaded.config.device_name, "Renamed");
    assert!(!loaded.config.clipboard.sync_with_trusted_devices);
    assert_eq!(loaded.config.device_id, svc.config().device_id);
    svc.shutdown().await;
}

/// A database cut short (a full disk, a bad copy) used to make every start fail. It is now
/// kept next to a fresh one, and the user is told.
#[test]
fn a_damaged_database_is_set_aside_and_reported() {
    let dir = tempdir().unwrap();
    {
        let db = StateDb::open(dir.path().join("lightning.db")).unwrap();
        for i in 0..300 {
            db.upsert_transfer(&lightning_proto::TransferProgressEvent::started(
                lightning_proto::TransferDirection::Receive,
                format!("{i}-{}", "x".repeat(300)),
            ))
            .unwrap();
        }
    }
    let db_path = dir.path().join("lightning.db");
    for sidecar in ["lightning.db-wal", "lightning.db-shm"] {
        let _ = std::fs::remove_file(dir.path().join(sidecar));
    }
    let len = std::fs::metadata(&db_path).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&db_path)
        .unwrap()
        .set_len(len / 3)
        .unwrap();

    let owned = OwnedDataDir::take(dir.path()).unwrap();
    let [StartupNotice::StateDbRecovered { backup_path }] = owned.notices.as_slice() else {
        panic!("expected one notice, got {:?}", owned.notices);
    };
    assert!(backup_path.exists(), "the damaged file is kept");
    assert_eq!(std::fs::metadata(backup_path).unwrap().len(), len / 3);
    assert!(owned.db.list_transfers(10).unwrap().is_empty());
    assert_eq!(
        serde_json::to_value(&owned.notices[0]).unwrap()["kind"],
        "state_db_recovered"
    );
}

/// A second process on the same data directory stops before it changes anything: it does
/// not repair the config, set the database aside or sweep anything.
#[test]
fn a_second_owner_is_refused_before_it_touches_anything() {
    let dir = tempdir().unwrap();
    let first = OwnedDataDir::take(dir.path()).unwrap();
    std::fs::write(dir.path().join("config.toml"), "device_name = [broken").unwrap();
    let before = std::fs::read_dir(dir.path()).unwrap().count();

    let err = OwnedDataDir::take(dir.path()).err().expect("refused");
    assert_eq!(ErrorCode::of(&err), ErrorCode::AlreadyRunning);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), before);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("config.toml")).unwrap(),
        "device_name = [broken"
    );
    assert!(crate::is_data_dir_in_use(dir.path()));
    drop(first);
    assert!(!crate::is_data_dir_in_use(dir.path()));
}

#[cfg(unix)]
#[test]
fn the_data_dir_is_private_once_taken() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempdir().unwrap();
    let data = root.path().join("lightning");
    let owned = OwnedDataDir::take(&data).unwrap();
    owned.db.list_shares().unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&data), 0o700);
    for file in ["config.toml", "lightning.db", "lightning.lock"] {
        assert_eq!(mode(&data.join(file)), 0o600, "{file}");
    }
}

/// The service's bundle is built from what it stores, and the names in it stay out.
#[tokio::test]
async fn the_diagnostics_bundle_counts_what_the_service_stores() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Secret-Desk-Name").await;
    let file = dir.path().join("Private Plans.txt");
    std::fs::write(&file, b"plans").unwrap();
    svc.create_p2p_share(
        vec![file],
        lightning_proto::ShareMode::P2pSeeding,
        Default::default(),
    )
    .await
    .unwrap();
    let logs = dir.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("lightning.log.2026-11-29"),
        "{\"level\":\"INFO\",\"fields\":{\"message\":\"seeding Private Plans.txt for Secret-Desk-Name\"}}\n",
    )
    .unwrap();

    let dest = dir.path().join("diag.zip");
    svc.export_diagnostics(&dest).unwrap();
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
    let mut text = String::new();
    for i in 0..archive.len() {
        std::io::Read::read_to_string(&mut archive.by_index(i).unwrap(), &mut text).unwrap();
    }
    assert!(text.contains("\"p2p_seeding\": 1"), "{text}");
    assert!(!text.contains("Private Plans"));
    assert!(!text.contains("Secret-Desk-Name"));
    svc.shutdown().await;
}
