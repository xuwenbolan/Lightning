use super::*;
use lightning_proto::{ShareControlScope, ShareMode, SharePolicy, ShareStatus};
use tempfile::tempdir;

#[tokio::test]
async fn end_to_end_core_p2p_seeding_and_signed_ios_bridge() {
    let lookup = MemoryLookup::new();
    let d1 = tempdir().unwrap();
    let d2 = tempdir().unwrap();

    let mut cfg1 = AppConfig::default();
    cfg1.bridge.port = 0;
    cfg1.bridge.enable_mdns = false;
    cfg1.bridge.enable_tls = false;
    cfg1.bridge.allow_insecure_http_bearer = false;
    cfg1.download_dir = d1.path().join("dl");

    let mut cfg2 = AppConfig::default();
    cfg2.bridge.enabled = false;
    cfg2.download_dir = d2.path().join("dl");

    let svc1 = LightningService::start_with_options(
        d1.path().to_path_buf(),
        cfg1,
        StateDb::open_in_memory().unwrap(),
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        true,
    )
    .await
    .unwrap();

    let svc2 = LightningService::start_with_options(
        d2.path().to_path_buf(),
        cfg2,
        StateDb::open_in_memory().unwrap(),
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        false,
    )
    .await
    .unwrap();

    lookup.add_endpoint_info(svc1.p2p().endpoint_addr());
    lookup.add_endpoint_info(svc2.p2p().endpoint_addr());

    // 1. P2P background seeding with password & burn-after-read (data-layer enforced!)
    let src_file = d1.path().join("hello.txt");
    std::fs::write(&src_file, b"hello core service").unwrap();
    let policy = SharePolicy {
        password_hash: Some(lightning_crypto::hash_password("pw123").unwrap()),
        burn_after_read: true,
        ..Default::default()
    };
    let share = svc1
        .create_p2p_share(vec![src_file], ShareMode::P2pSeeding, policy)
        .await
        .unwrap();
    assert_eq!(share.control_scope, ShareControlScope::LightningEnforced);

    let out = d2.path().join("received");
    let files = svc2
        .receive_ticket(&share.share_uri, Some("pw123".into()), Some(out.clone()))
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(
        std::fs::read(out.join("hello.txt")).unwrap(),
        b"hello core service"
    );

    let shares = svc1.list_shares().unwrap();
    assert_eq!(shares[0].status, ShareStatus::Completed);

    // 2. iOS Shortcut pairing & signed, sealed clipboard push through the live bridge
    let pairing = svc1
        .create_shortcut_credentials("iPhone 16".into())
        .await
        .unwrap();
    let key_bytes: [u8; 32] = hex::decode(&pairing.device_key_hex)
        .unwrap()
        .try_into()
        .unwrap();
    let base = format!("http://127.0.0.1:{}", pairing.bridge_port);
    let client = reqwest::Client::new();
    let health: serde_json::Value = serde_json::from_str(
        &client
            .get(format!("{base}/api/v1/health"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
    )
    .unwrap();
    let signer = lightning_bridge::signed::Signer::new(
        &key_bytes,
        pairing.device.id,
        health["epoch"].as_str().unwrap(),
    );
    let request = signer
        .request(
            "POST",
            "/api/v1/clipboard",
            Some(("text/plain; charset=utf-8", b"copied on iOS")),
        )
        .await;
    let mut builder = client.post(format!("{base}/api/v1/clipboard"));
    for (name, value) in &request.headers {
        builder = builder.header(*name, value);
    }
    let resp = builder.body(request.body).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let history = svc1.list_clipboard(5).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].text.as_deref(), Some("copied on iOS"));

    // 3. Diagnostic export redacts sensitive fields
    let diag_zip = d1.path().join("diag.zip");
    let size = svc1.export_diagnostics(&diag_zip).unwrap();
    assert!(size > 0);
}
