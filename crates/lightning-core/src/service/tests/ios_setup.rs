//! The iPhone setup guide: it keeps the bridge listening while open, its downloads work once
//! over TLS that the root it hands out vouches for, and the Shortcut credentials it ends with
//! announce their first use.

use super::*;
use crate::service::ios_setup::{SETUP_TOKEN_TTL, SETUP_TTL};
use std::time::{Duration, Instant};
use tempfile::tempdir;

/// The token of a setup link: the last path segment.
fn token_of(url: &str) -> String {
    url.rsplit('/').next().unwrap().to_owned()
}

/// Whether the bridge says an iPhone profile with an earlier root went out.
async fn profile_outdated(svc: &LightningService) -> bool {
    svc.bridge
        .lock()
        .await
        .as_ref()
        .unwrap()
        .ios_profile_outdated()
}

#[tokio::test]
async fn the_profile_is_served_once_through_tls_its_root_vouches_for() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    assert_eq!(svc.bridge_status(), BridgeStatus::Idle);

    let setup = svc.start_ios_setup().await.unwrap();
    let BridgeStatus::Running { port, .. } = svc.bridge_status() else {
        panic!("the guide starts the bridge");
    };
    let ca_der = {
        let slot = svc.bridge.lock().await;
        slot.as_ref().unwrap().ca_certificate_der().unwrap()
    };
    assert_eq!(
        setup.ca_fingerprint,
        svc.bridge
            .lock()
            .await
            .as_ref()
            .unwrap()
            .ca_fingerprint()
            .unwrap()
    );
    assert!(setup
        .ca_fingerprint
        .starts_with(&setup.ca_fingerprint_short));
    assert_eq!(setup.ca_fingerprint_short.len(), 11);
    assert!(setup.web_clip_url.starts_with("https://") && setup.web_clip_url.contains(".local:"));
    // Only the `.local` name, which the root vouches for.
    let [last] = setup.profile_links.as_slice() else {
        panic!("one profile link");
    };
    assert_eq!(
        last.address,
        format!("https://{}:{port}", setup.local_host_hint)
    );
    // One token for every address.
    let token = token_of(&last.url);
    assert!(setup
        .profile_links
        .iter()
        .all(|link| token_of(&link.url) == token && link.qr_svg.starts_with("<?xml")));

    // As the phone would fetch it by the `.local` name, with the root trusted: the name in
    // the certificate and the root's constraints hold.
    let bridge_addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
    let client = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_der(&ca_der).unwrap())
        .resolve(&setup.local_host_hint, bridge_addr)
        .build()
        .unwrap();
    let url = last.url.clone();
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"],
        "application/x-apple-aspen-config"
    );
    let profile = response.text().await.unwrap();
    assert!(profile.contains("com.apple.security.root"));
    assert!(profile.contains(&format!("Lightning ({})", setup.ca_fingerprint_short)));
    assert!(profile.contains(&setup.web_clip_url));

    // Once.
    assert_eq!(client.get(&url).send().await.unwrap().status(), 404);
    assert!(!profile_outdated(&svc).await);

    // A guide opened now carries the current root. Renamed while it is open: the bridge
    // moves to the new name at once, which re-issues the root, and the bridge remembers that
    // a profile with the old one went out, so the frontend hears it now.
    let stale = svc.start_ios_setup().await.unwrap();
    let mut events = svc.subscribe();
    let mut config = svc.config();
    config.device_name = "Den".into();
    svc.update_config(config).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let AppEvent::IosProfileOutdated = events.recv().await.unwrap() {
                break;
            }
        }
    })
    .await
    .expect("the rename is announced");
    assert!(profile_outdated(&svc).await);
    assert_ne!(
        svc.bridge
            .lock()
            .await
            .as_ref()
            .unwrap()
            .ca_fingerprint()
            .unwrap(),
        setup.ca_fingerprint
    );
    // The profile that guide built has the old root: handing it out does not count.
    let any_certificate = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .resolve(&stale.local_host_hint, bridge_addr)
        .build()
        .unwrap();
    let response = any_certificate
        .get(&stale.profile_links[0].url)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(profile_outdated(&svc).await);
    // One with the new root does.
    let fresh = svc.start_ios_setup().await.unwrap();
    assert_ne!(fresh.local_host_hint, stale.local_host_hint);
    let response = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .resolve(&fresh.local_host_hint, bridge_addr)
        .build()
        .unwrap()
        .get(&fresh.profile_links[0].url)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(!profile_outdated(&svc).await);
    let setup = fresh;

    // Closed: no phone is paired, so the bridge stops.
    assert!(svc.cancel_ios_setup(setup.setup_id).await);
    assert_eq!(svc.bridge_status(), BridgeStatus::Idle);
    assert!(!svc.cancel_ios_setup(setup.setup_id).await);
}

#[tokio::test]
async fn links_and_the_guide_run_out() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let first = svc.start_ios_setup().await.unwrap();
    let left = first.links_expire_at - Utc::now();
    assert!(left > chrono::TimeDelta::minutes(9) && left <= chrono::TimeDelta::minutes(10));

    // Opening the guide again replaces the earlier one and its links.
    let second = svc.start_ios_setup().await.unwrap();
    let old = token_of(&first.profile_links[0].url);
    assert!(svc.state.redeem_setup_download(&old).is_none());
    assert!(!svc.cancel_ios_setup(first.setup_id).await);

    let token = token_of(&second.profile_links[0].url);
    let later = Instant::now() + SETUP_TOKEN_TTL + Duration::from_secs(1);
    assert!(svc.state.redeem_setup_download_at(&token, later).is_none());
    assert!(
        svc.state.setup_downloads_open(),
        "the guide outlives its links"
    );

    // A pairing code ending does not stop the bridge the guide still needs.
    let pairing = svc
        .start_phone_pairing(String::new(), lightning_proto::DevicePlatform::Ios)
        .await
        .unwrap();
    svc.cancel_phone_pairing(pairing.pairing_id).await;
    assert!(matches!(svc.bridge_status(), BridgeStatus::Running { .. }));

    // The guide's own time is up: nothing keeps the bridge listening any more.
    assert!(svc.expire_ios_setup(Instant::now() + SETUP_TTL + Duration::from_secs(1)));
    assert!(!svc.state.setup_downloads_open());
    svc.stop_bridge_if_unused().await;
    assert_eq!(svc.bridge_status(), BridgeStatus::Idle);
}

#[tokio::test]
async fn shortcut_credentials_carry_a_setup_code_and_announce_their_first_use() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut events = svc.subscribe();
    let credentials = svc
        .create_shortcut_credentials("iPhone".into())
        .await
        .unwrap();

    let code: serde_json::Value = serde_json::from_str(&credentials.setup_code).unwrap();
    assert_eq!(code["token"], credentials.bearer_token.as_str());
    assert_eq!(code["device"], credentials.device.id.to_string());
    let url = code["url"].as_str().unwrap();
    assert!(
        url.starts_with("https://") && url.contains(".local:"),
        "{url}"
    );
    assert_eq!(url, credentials.addresses.first().unwrap());
    assert!(credentials.setup_qr_svg.starts_with("<?xml"));

    // First request with the token: announced once.
    for _ in 0..2 {
        assert!(svc
            .state
            .authenticate_bridge_token(&credentials.bearer_token)
            .is_some());
    }
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let AppEvent::PhoneFirstSeen { device_id } = event {
            seen.push(device_id);
        }
    }
    assert_eq!(seen, vec![credentials.device.id]);
}

#[tokio::test]
async fn the_guide_needs_https() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut config = svc.config();
    config.bridge.enable_tls = false;
    config.bridge.allow_insecure_http_bearer = true;
    svc.update_config(config).unwrap();
    assert_eq!(svc.ios_setup_blocked(), Some(ErrorCode::BridgeTlsRequired));
    let err = svc.start_ios_setup().await.unwrap_err();
    assert_eq!(ErrorCode::of(&err), ErrorCode::BridgeTlsRequired);
    assert_eq!(svc.bridge_status(), BridgeStatus::Idle);
}
