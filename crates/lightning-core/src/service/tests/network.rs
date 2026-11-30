//! The service behind a proxy: OpenList traffic (upload, signed link, link download, the
//! settings check) really goes through the in-process CONNECT proxy and the transfers say
//! so; the local network never does; credentials never cross a remote proxy in clear text;
//! Settings hears about changes; the connection test reports each route.

use super::*;
use crate::error::ErrorCode;
use crate::service::network::NetworkTestTarget;
use lightning_netenv::testing::TestProxy;
use lightning_netenv::{EffectiveProxy, ProxyMode, RouteKind};
use lightning_proto::{ArchiveEncryption, SharePolicy, TransferState};
use lightning_storage::testing::MockOpenList;
use lightning_storage::OpenListConfig;
use std::time::Duration;
use tempfile::tempdir;

/// A name for the mock server that only the test proxy can resolve.
const OPENLIST_HOST: &str = "openlist.proxy-test.example";

fn through_proxy(svc: &LightningService, proxy: &str, openlist: Option<OpenListConfig>) {
    if let Some(openlist) = openlist {
        svc.state.use_storage_for_test(&openlist);
    }
    let mut cfg = svc.config();
    cfg.network.proxy.mode = ProxyMode::Manual;
    cfg.network.proxy.manual_url = proxy.into();
    svc.update_config(cfg).unwrap();
}

/// Settings' check of an OpenList account before it is saved.
async fn check_openlist(
    svc: &LightningService,
    openlist: &OpenListConfig,
) -> anyhow::Result<crate::service::StorageCheck> {
    let backend = crate::config::StorageBackendConfig {
        id: uuid::Uuid::nil(),
        kind: crate::config::StorageKind::Openlist,
        label: String::new(),
        endpoint_url: openlist.endpoint_url.clone(),
        username: openlist.username.clone(),
        base_dir: openlist.base_dir.clone(),
        site_url: openlist.public_base_url.clone(),
        proxy_url: openlist.proxy_url.clone(),
        allow_insecure_http: openlist.allow_insecure_http,
    };
    svc.test_storage(backend, Some(openlist.password.clone()))
        .await
}

/// The mock's account, at a public-looking name (plain http, which the account allows).
fn behind_name(mock: &MockOpenList) -> OpenListConfig {
    OpenListConfig {
        endpoint_url: format!("http://{OPENLIST_HOST}:{}/dav", mock.addr.port()),
        allow_insecure_http: true,
        ..mock.config()
    }
}

fn file_in(dir: &std::path::Path, name: &str, content: &[u8]) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path
}

/// The last stored row of the newest transfer.
fn newest_transfer(svc: &LightningService) -> lightning_proto::TransferProgressEvent {
    svc.list_transfers(1).unwrap().remove(0)
}

#[tokio::test]
async fn openlist_traffic_takes_the_proxy_and_the_local_network_does_not() {
    let mock = MockOpenList::start().await;
    let proxy = TestProxy::start().await;
    proxy.map_host(&format!("{OPENLIST_HOST}:{}", mock.addr.port()), mock.addr);
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let sender = start_desktop(&lookup, d1.path(), "Sender").await;
    let receiver = start_desktop(&lookup, d2.path(), "Receiver").await;
    through_proxy(&sender, &proxy.url(), Some(behind_name(&mock)));
    through_proxy(&receiver, &proxy.url(), None);

    // The settings check, the upload and the signed link: all through the proxy.
    let check = check_openlist(&sender, &behind_name(&mock)).await.unwrap();
    assert!(check.public_links);
    let src = file_in(&d1.path().join("src"), "notes.txt", b"through the proxy");
    let share = sender
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    let seen = proxy.requests_for(OPENLIST_HOST);
    for method in ["PROPFIND", "PUT", "POST"] {
        assert!(
            seen.iter().any(|r| r.method == method),
            "{method}: {seen:?}"
        );
    }
    assert!(!mock.requests().is_empty());
    let sent = newest_transfer(&sender);
    assert_eq!(sent.state, TransferState::Completed);
    assert_eq!(sent.via_proxy, Some(true));

    // The receiver has no account: it fetches the signed address, through its proxy too.
    proxy.forget_requests();
    let paths = receiver
        .receive_ticket(&share.share_uri, None, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"through the proxy");
    assert!(proxy
        .requests_for(OPENLIST_HOST)
        .iter()
        .any(|r| r.method == "GET"));
    assert_eq!(newest_transfer(&receiver).via_proxy, Some(true));

    // The same server by its address on this machine: never through the proxy.
    sender.state.use_storage_for_test(&mock.config());
    proxy.forget_requests();
    let src = file_in(&d1.path().join("src"), "lan.txt", b"directly");
    sender
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap();
    assert!(proxy.requests().is_empty(), "{:?}", proxy.requests());
    assert_eq!(newest_transfer(&sender).via_proxy, Some(false));
}

#[tokio::test]
async fn the_password_never_crosses_a_remote_proxy_in_clear_text() {
    let mock = MockOpenList::start().await;
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desktop").await;
    // A proxy on another machine; nothing listens there, nothing must be tried.
    through_proxy(
        &svc,
        "http://proxy.proxy-test.example:3128",
        Some(behind_name(&mock)),
    );

    let err = check_openlist(&svc, &behind_name(&mock)).await.unwrap_err();
    assert_eq!(
        ErrorCode::of(&err),
        ErrorCode::ProxyCleartextRefused,
        "{err:#}"
    );
    let src = file_in(&dir.path().join("src"), "secret.txt", b"x");
    let err = svc
        .create_cloud_archive(vec![src], ArchiveEncryption::E2ee, SharePolicy::default())
        .await
        .unwrap_err();
    assert_eq!(
        ErrorCode::of(&err),
        ErrorCode::ProxyCleartextRefused,
        "{err:#}"
    );
    assert_eq!(
        newest_transfer(&svc).error_code.as_deref(),
        Some("proxy_cleartext_refused")
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn settings_changes_are_announced_and_the_connection_test_reports_each_route() {
    let mock = MockOpenList::start().await;
    let proxy = TestProxy::start().await;
    proxy.map_host(&format!("{OPENLIST_HOST}:{}", mock.addr.port()), mock.addr);
    proxy.map_host(
        &format!("updates.proxy-test.example:{}", mock.addr.port()),
        mock.addr,
    );
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desktop").await;
    assert_eq!(svc.network_status().proxy.effective, EffectiveProxy::Direct);

    let mut events = svc.subscribe();
    let mut cfg = svc.config();
    cfg.network.custom_relay_url = Some("https://relay.proxy-test.example".into());
    cfg.network.proxy.mode = ProxyMode::Manual;
    cfg.network.proxy.manual_url = proxy.url();
    svc.state.use_storage_for_test(&behind_name(&mock));
    svc.update_config(cfg).unwrap();
    let status = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(AppEvent::NetworkStatus { status }) = events.recv().await {
                return status;
            }
        }
    })
    .await
    .expect("a network status event");
    assert_eq!(status.proxy.effective, EffectiveProxy::Manual);
    assert_eq!(status.proxy.display, Some(proxy.addr.to_string()));
    assert_eq!(status.relay.route, RouteKind::Proxy);
    let json = serde_json::to_value(AppEvent::NetworkStatus { status }).unwrap();
    assert_eq!(json["event"], "network_status");
    assert_eq!(json["status"]["proxy"]["effective"], "manual");

    let updater = format!(
        "http://updates.proxy-test.example:{}/latest.json",
        mock.addr.port()
    );
    let rows = svc.test_network(Some(updater)).await;
    let row = |target| rows.iter().find(|r| r.target == target).unwrap();
    let relay = row(NetworkTestTarget::Relay);
    // The relay name resolves nowhere, not even behind the proxy.
    assert_eq!((relay.ok, relay.route), (false, RouteKind::Proxy));
    assert_eq!(relay.error_code, Some(ErrorCode::NetworkUnreachable));
    let openlist = row(NetworkTestTarget::OpenList);
    assert_eq!(
        (openlist.ok, openlist.route),
        (true, RouteKind::Proxy),
        "{openlist:?}"
    );
    assert!(openlist.latency_ms.is_some());
    let update = row(NetworkTestTarget::Updater);
    assert_eq!(
        (update.ok, update.route),
        (true, RouteKind::Proxy),
        "{update:?}"
    );
    assert!(proxy
        .requests_for("relay.proxy-test.example")
        .iter()
        .any(|r| r.method == "CONNECT"));

    // The proxy goes away: the test says so.
    let gone = proxy.url();
    drop(proxy);
    let mut cfg = svc.config();
    cfg.network.proxy.manual_url = gone;
    svc.update_config(cfg).unwrap();
    let rows = svc.test_network(None).await;
    let openlist = rows
        .iter()
        .find(|r| r.target == NetworkTestTarget::OpenList)
        .unwrap();
    assert_eq!(
        openlist.error_code,
        Some(ErrorCode::ProxyUnreachable),
        "{openlist:?}"
    );
    // The updater is only tested when the shell names its manifest.
    assert!(rows.iter().all(|r| r.target != NetworkTestTarget::Updater));
}

#[tokio::test]
async fn the_proxy_password_lives_in_the_secret_store_and_reaches_the_proxy() {
    let mock = MockOpenList::start().await;
    let proxy = TestProxy::start().await;
    proxy.require_auth("alice", "s3cret pass");
    let updates = format!("updates.proxy-test.example:{}", mock.addr.port());
    proxy.map_host(&updates, mock.addr);
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desktop").await;

    // No proxy address yet: nothing to keep a password for.
    let err = svc
        .set_proxy_password(Some("s3cret pass".into()))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_deref()),
        (ErrorCode::InvalidConfig, Some("network.proxy.manual_url"))
    );
    let mut cfg = svc.config();
    cfg.network.proxy.mode = ProxyMode::Manual;
    cfg.network.proxy.manual_url = proxy.url();
    svc.update_config(cfg.clone()).unwrap();
    // A password needs a user name.
    let err = svc
        .set_proxy_password(Some("s3cret pass".into()))
        .await
        .unwrap_err();
    assert_eq!(err.field.as_deref(), Some("network.proxy.username"));
    cfg.network.proxy.username = "alice".into();
    svc.update_config(cfg.clone()).unwrap();

    let creds = svc
        .set_proxy_password(Some("s3cret pass".into()))
        .await
        .unwrap();
    assert!(creds.password_saved);
    assert_eq!(creds.username.as_deref(), Some("alice"));
    assert!(!creds.password_in_clear, "a proxy on this machine");
    // Services started this way keep secrets in a private file, never in the settings.
    assert!(creds.fallback_in_use);
    let settings_file = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    assert!(settings_file.contains("alice"));
    assert!(!settings_file.contains("s3cret"));
    assert!(!serde_json::to_string(&creds).unwrap().contains("s3cret"));

    let manifest = format!("http://{updates}/latest.json");
    let rows = svc.test_network(Some(manifest.clone())).await;
    let update = rows
        .iter()
        .find(|r| r.target == NetworkTestTarget::Updater)
        .unwrap();
    assert!(update.ok, "{update:?}");
    let seen = proxy.requests_for("updates.proxy-test.example");
    assert!(
        !seen.is_empty() && seen.iter().all(|r| r.authorized),
        "{seen:?}"
    );
    // The updater gets the credentials too (its client is not Lightning's).
    let route = svc.updater_route(&manifest);
    assert_eq!(route.proxy.unwrap().password(), Some("s3cret%20pass"));

    // A later run with the same proxy finds the password again.
    svc.shutdown().await;
    drop(svc);
    let again = start_desktop(&lookup, dir.path(), "Desktop").await;
    let mut same_proxy = again.config();
    same_proxy.network.proxy = cfg.network.proxy.clone();
    again.update_config(same_proxy).unwrap();
    assert!(again.proxy_credentials().await.password_saved);
    assert_eq!(
        again
            .net_env()
            .settings()
            .manual
            .unwrap()
            .password
            .as_deref(),
        Some("s3cret pass")
    );
    // Removing it takes effect at once.
    let creds = again.set_proxy_password(None).await.unwrap();
    assert!(!creds.password_saved);
    assert_eq!(again.net_env().settings().manual.unwrap().password, None);
}

#[tokio::test]
async fn each_proxy_address_gets_its_own_password_through_settings_patches() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desktop").await;
    let password = |svc: &LightningService| svc.net_env().settings().manual.unwrap().password;
    svc.update_config_patch(serde_json::json!({"network": {"proxy": {
        "mode": "manual", "manual_url": "http://127.0.0.1:7890", "username": "alice"
    }}}))
    .unwrap();
    svc.set_proxy_password(Some("first".into())).await.unwrap();
    assert_eq!(password(&svc).as_deref(), Some("first"));

    // Another address has no password saved: none is sent to it.
    svc.update_config_patch(serde_json::json!({"network": {"proxy": {
        "manual_url": "http://127.0.0.1:7891"
    }}}))
    .unwrap();
    assert_eq!(password(&svc), None);
    assert!(!svc.proxy_credentials().await.password_saved);
    // Back to the first: its password is read again.
    svc.update_config_patch(serde_json::json!({"network": {"proxy": {
        "manual_url": "http://127.0.0.1:7890"
    }}}))
    .unwrap();
    assert_eq!(password(&svc).as_deref(), Some("first"));
    // A refused change leaves the password in use as it was.
    assert!(svc
        .update_config_patch(serde_json::json!({"network": {"proxy": {
            "manual_url": "socks4://127.0.0.1:7892"
        }}}))
        .is_err());
    assert_eq!(password(&svc).as_deref(), Some("first"));
}

#[tokio::test]
async fn the_connection_test_names_the_reason_and_a_blocked_destination() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desktop").await;
    let mut cfg = svc.config();
    cfg.network.custom_relay_url = Some("https://relay.proxy-test.example".into());
    cfg.network.proxy.rules = vec![crate::config::ProxyRuleConfig {
        target: "relay".into(),
        mode: lightning_netenv::RuleMode::ProxyOnly,
    }];
    svc.update_config(cfg).unwrap();
    let test = svc.test_connection(None).await;
    let relay = test
        .rows
        .iter()
        .find(|r| r.target == NetworkTestTarget::Relay)
        .unwrap();
    // A proxy-only rule and no proxy: nothing is sent, and the test says why.
    assert_eq!(
        (relay.ok, relay.route, relay.error_code),
        (false, RouteKind::Blocked, Some(ErrorCode::ProxyBlocked))
    );
    assert_eq!(relay.reason, lightning_netenv::RouteReason::RuleProxyOnly);
    assert_eq!(test.status.relay.route, RouteKind::Blocked);
    let json = serde_json::to_value(&test).unwrap();
    assert_eq!(json["rows"][0]["reason"], "rule_proxy_only");
    assert_eq!(json["status"]["tun"]["detected"], false);
    // A bad rule is refused with the field it is about.
    let mut cfg = svc.config();
    cfg.network.proxy.rules[0].target = "peer:someone".into();
    let err = svc.update_config(cfg).unwrap_err();
    assert_eq!(
        crate::error::AppError::from(&err).field.as_deref(),
        Some("network.proxy.rules")
    );
}

#[tokio::test]
async fn the_diagnostics_bundle_describes_the_network_without_names() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desktop").await;
    let mut cfg = svc.config();
    cfg.network.proxy.mode = ProxyMode::Manual;
    cfg.network.proxy.manual_url = "http://proxy.secret-corp.example:3128".into();
    cfg.network.proxy.username = "carol-the-admin".into();
    svc.update_config(cfg).unwrap();
    let zip_path = dir.path().join("diag.zip");
    svc.export_diagnostics(&zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
    let mut text = String::new();
    for i in 0..archive.len() {
        use std::io::Read;
        let mut file = archive.by_index(i).unwrap();
        if file.name().is_ok_and(|n| n.ends_with(".json")) {
            file.read_to_string(&mut text).unwrap();
        }
    }
    assert!(text.contains("\"manual_set\": true"), "{text}");
    assert!(text.contains("<remote>:3128"), "{text}");
    for secret in ["secret-corp", "carol-the-admin"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}
