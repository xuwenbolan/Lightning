//! Pairing phones by one-time code (D5): nothing exists before a claim, a code works once
//! and only for a while, re-linking keeps the device, and the desktop hears about all of it.

use super::*;
use crate::error::ErrorCode;
use crate::service::pairing::desktop_id;
use lightning_bridge::{ClaimRefused, PairingClaim};
use lightning_proto::DevicePlatform;
use std::time::{Duration, Instant};
use tempfile::tempdir;
use uuid::Uuid;

async fn next_pairing_event(
    events: &mut broadcast::Receiver<AppEvent>,
) -> (Uuid, PhonePairingOutcome) {
    loop {
        if let AppEvent::PhonePairing {
            pairing_id,
            outcome,
        } = events.recv().await.unwrap()
        {
            return (pairing_id, outcome);
        }
    }
}

fn claim_with(code: String) -> PairingClaim {
    PairingClaim {
        code,
        device_name: None,
        platform: None,
        remote: std::net::Ipv4Addr::new(192, 168, 1, 40).into(),
    }
}

fn after_ttl() -> Instant {
    Instant::now() + PAIRING_CODE_TTL + Duration::from_secs(1)
}

#[tokio::test]
async fn nothing_exists_until_a_phone_claims_the_code_and_it_works_once() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut events = svc.subscribe();

    let pairing = svc
        .start_phone_pairing("Realme Neo8".into(), DevicePlatform::Android)
        .await
        .unwrap();
    assert!(
        svc.list_devices().unwrap().is_empty(),
        "no device before a claim"
    );
    assert!(pairing.device_id.is_none());
    let left = pairing.expires_at - Utc::now();
    assert!(left > chrono::TimeDelta::minutes(9) && left <= chrono::TimeDelta::minutes(10));

    // What the QR carries: the code, this desktop's id and the key pin; never a token.
    let code = pairing_code(&pairing);
    let BridgeStatus::Running { port, .. } = svc.bridge_status() else {
        panic!("pairing starts the bridge");
    };
    let (pin, certificate_sha256) = {
        let slot = svc.bridge.lock().await;
        let handle = slot.as_ref().unwrap();
        (
            handle.tls_pin.clone().unwrap(),
            handle.certificate_fingerprint(),
        )
    };
    // What a phone's certificate viewer shows for the certificate the links lead to.
    assert!(certificate_sha256.is_some());
    assert_eq!(pairing.tls_certificate_sha256, certificate_sha256);
    assert_ne!(pairing.tls_certificate_sha256, pairing.tls_fingerprint);
    for link in &pairing.pair_links {
        assert!(
            link.address.starts_with("https://") && link.address.ends_with(&format!(":{port}"))
        );
        assert_eq!(
            link.url,
            format!(
                "{}/#pair={code}&id={}&fp={pin}",
                link.address, pairing.desktop_id
            )
        );
        assert!(link.qr_svg.contains("<svg"));
    }
    // First: the origin the iPhone's Home Screen icon opens (pairing is kept per origin),
    // and the one the root certificate vouches for. The addresses follow as fallbacks.
    assert_eq!(
        pairing.pair_links.first().unwrap().address,
        format!("https://desk-{}.local:{port}", &pairing.desktop_id[..4]),
        "SB-14: two desks with one name do not share a host name"
    );
    assert!(pairing.pair_links[1..]
        .iter()
        .all(|l| !l.address.contains(".local")));
    assert_eq!(pairing.desktop_id, desktop_id(svc.config().device_id));

    let claimed = svc
        .state
        .claim_phone_pairing(claim_with(code.clone()))
        .unwrap();
    assert!(!claimed.relinked);
    assert_eq!(claimed.device.name, "Realme Neo8");
    assert_eq!(claimed.device.platform, DevicePlatform::Android);
    assert!(claimed.device.iroh_node_id.is_none(), "never a P2P peer");
    assert!(claimed.device.last_seen_at.is_some());
    assert_eq!(svc.list_devices().unwrap(), vec![claimed.device.clone()]);

    let (id, outcome) = next_pairing_event(&mut events).await;
    assert_eq!(id, pairing.pairing_id);
    assert_eq!(
        outcome,
        PhonePairingOutcome::Paired {
            device: claimed.device.clone(),
            relinked: false,
            from: "192.168.1.40".parse().unwrap(),
        }
    );
    let json = serde_json::to_value(AppEvent::PhonePairing {
        pairing_id: id,
        outcome,
    })
    .unwrap();
    assert_eq!(json["event"], "phone_pairing");
    assert_eq!(json["outcome"]["state"], "paired");
    assert!(json["outcome"]["device"].get("bridge_token_hash").is_none());

    // The credentials work; the code does not, a second time.
    let signed_in = svc.state.authenticate_bridge_token(&claimed.token).unwrap();
    assert_eq!(signed_in.id, claimed.device.id);
    assert_eq!(
        hex::encode(lightning_crypto::derive_device_key(&claimed.token)),
        claimed.device_key_hex
    );
    assert_eq!(
        svc.state.claim_phone_pairing(claim_with(code)).unwrap_err(),
        ClaimRefused::Invalid
    );
    assert!(!svc.state.pairing_open());
    assert_eq!(svc.list_devices().unwrap().len(), 1);
    svc.shutdown().await;
}

#[tokio::test]
async fn an_unclaimed_code_expires_and_leaves_nothing_behind() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut events = svc.subscribe();
    let pairing = svc
        .start_phone_pairing("Phone".into(), DevicePlatform::Android)
        .await
        .unwrap();
    assert!(svc.state.pairing_open());

    // A phone that scans the QR too late.
    let late = svc
        .state
        .claim_phone_pairing_at(claim_with(pairing_code(&pairing)), after_ttl());
    assert_eq!(late.unwrap_err(), ClaimRefused::Invalid);

    assert_eq!(svc.state.expire_pairings(after_ttl()), 1);
    assert_eq!(
        next_pairing_event(&mut events).await,
        (pairing.pairing_id, PhonePairingOutcome::Expired)
    );
    assert!(!svc.state.pairing_open());
    assert!(claim_pairing(&svc, &pairing).is_err(), "gone for good");
    assert!(svc.list_devices().unwrap().is_empty(), "no ghost device");

    // The bridge was only listening for that code.
    assert_eq!(svc.stop_bridge_if_unused().await, BridgeStatus::Idle);
    assert_eq!(svc.bridge_port().await, None);
    svc.shutdown().await;
}

#[tokio::test]
async fn a_new_code_replaces_the_last_one_and_a_withdrawn_code_is_dead() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut events = svc.subscribe();

    // "Add phone" pressed twice: one code is live, the other is announced as replaced.
    let first = svc
        .start_phone_pairing("Phone".into(), DevicePlatform::Android)
        .await
        .unwrap();
    let second = svc
        .start_phone_pairing("Phone".into(), DevicePlatform::Android)
        .await
        .unwrap();
    assert_eq!(
        next_pairing_event(&mut events).await,
        (first.pairing_id, PhonePairingOutcome::Replaced)
    );
    assert_eq!(
        claim_pairing(&svc, &first).unwrap_err(),
        ClaimRefused::Invalid
    );

    assert!(svc.cancel_phone_pairing(second.pairing_id).await);
    assert_eq!(
        next_pairing_event(&mut events).await,
        (second.pairing_id, PhonePairingOutcome::Cancelled)
    );
    assert!(!svc.cancel_phone_pairing(second.pairing_id).await);
    assert_eq!(
        claim_pairing(&svc, &second).unwrap_err(),
        ClaimRefused::Invalid
    );
    assert!(svc.list_devices().unwrap().is_empty());
    assert_eq!(
        svc.bridge_status(),
        BridgeStatus::Idle,
        "nothing needs the bridge any more"
    );

    // A code for a new phone and one that re-links a paired phone do not replace each other.
    let phone = pair_phone(&svc, "Phone", DevicePlatform::Android).await;
    let relink = svc.relink_phone(phone.device.id).await.unwrap();
    let another = svc
        .start_phone_pairing("Tablet".into(), DevicePlatform::Android)
        .await
        .unwrap();
    assert!(claim_pairing(&svc, &relink).is_ok());
    assert!(claim_pairing(&svc, &another).is_ok());
    svc.shutdown().await;
}

#[tokio::test]
async fn the_phone_names_itself_only_when_the_desktop_did_not() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let pairing = svc
        .start_phone_pairing("  ".into(), DevicePlatform::Unknown)
        .await
        .unwrap();
    let claimed = svc
        .state
        .claim_phone_pairing(PairingClaim {
            device_name: Some("Pixel 9".into()),
            platform: Some(DevicePlatform::Android),
            ..claim_with(pairing_code(&pairing))
        })
        .unwrap();
    assert_eq!(claimed.device.name, "Pixel 9");
    assert_eq!(claimed.device.platform, DevicePlatform::Android);

    let pairing = svc
        .start_phone_pairing("Work phone".into(), DevicePlatform::Ios)
        .await
        .unwrap();
    let claimed = svc
        .state
        .claim_phone_pairing(PairingClaim {
            device_name: Some("iPhone of someone else".into()),
            platform: Some(DevicePlatform::Android),
            ..claim_with(pairing_code(&pairing))
        })
        .unwrap();
    assert_eq!(claimed.device.name, "Work phone");
    assert_eq!(claimed.device.platform, DevicePlatform::Ios);
    svc.shutdown().await;
}

/// SB-M01 / MW-03: the desktop's address changed and the phone's page lost it. Showing the
/// QR again for that phone brings back the same device, queue and settings.
#[tokio::test]
async fn re_linking_keeps_the_device_its_queue_and_its_settings() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut events = svc.subscribe();
    let phone = pair_phone(&svc, "Phone", DevicePlatform::Android).await;
    svc.update_device_options(phone.device.id, false, false)
        .unwrap();
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "hi").unwrap();
    let queued = svc
        .queue_for_phone(phone.device.id, vec![file])
        .await
        .unwrap();

    let relink = svc.relink_phone(phone.device.id).await.unwrap();
    assert_eq!(relink.device_id, Some(phone.device.id));
    assert!(relink.pair_links[0].url.ends_with("&relink=1"));
    // Until the phone scans it, nothing changes.
    assert!(svc.state.authenticate_bridge_token(&phone.token).is_some());

    let relinked = claim_pairing(&svc, &relink).unwrap();
    assert!(relinked.relinked);
    assert_eq!(relinked.device.id, phone.device.id);
    assert_ne!(relinked.token, phone.token);
    assert!(!relinked.device.auto_accept_files && !relinked.device.sync_clipboard);
    assert!(
        svc.state.authenticate_bridge_token(&phone.token).is_none(),
        "the old credentials are retired"
    );
    assert!(svc
        .state
        .authenticate_bridge_token(&relinked.token)
        .is_some());
    assert_eq!(svc.list_devices().unwrap().len(), 1, "not a second device");
    assert_eq!(svc.list_outbox().unwrap()[0].id, queued[0].id);
    assert_eq!(
        svc.list_outbox().unwrap()[0].target_device_id,
        phone.device.id
    );
    let paired = loop {
        if let (id, PhonePairingOutcome::Paired { relinked, .. }) =
            next_pairing_event(&mut events).await
        {
            if id == relink.pairing_id {
                break relinked;
            }
        }
    };
    assert!(paired);
    svc.shutdown().await;
}

#[tokio::test]
async fn a_re_link_code_for_a_removed_phone_brings_nothing_back() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let phone = pair_phone(&svc, "Phone", DevicePlatform::Android).await;
    let relink = svc.relink_phone(phone.device.id).await.unwrap();
    let mut events = svc.subscribe();
    assert!(svc.bridge_port().await.is_some());
    assert!(svc.remove_device(phone.device.id).unwrap());

    // The code went with the phone, and the UI is told.
    assert_eq!(
        next_pairing_event(&mut events).await,
        (relink.pairing_id, PhonePairingOutcome::Cancelled)
    );
    assert!(!svc.state.pairing_open());
    assert_eq!(
        claim_pairing(&svc, &relink).unwrap_err(),
        ClaimRefused::Invalid
    );
    assert!(svc.list_devices().unwrap().is_empty(), "not resurrected");
    // That was the last phone: the next expiry round closes the port.
    svc.expire_phone_pairings().await;
    assert_eq!(svc.bridge_port().await, None);
    assert_eq!(svc.bridge_status(), BridgeStatus::Idle);
    let code = |err: anyhow::Error| ErrorCode::of(&err);
    assert_eq!(
        code(svc.relink_phone(phone.device.id).await.unwrap_err()),
        ErrorCode::DeviceNotFound
    );
    let desktop = insert_desktop(&svc, "Mac", "node");
    assert_eq!(
        code(svc.relink_phone(desktop.id).await.unwrap_err()),
        ErrorCode::DeviceKindMismatch
    );
    svc.shutdown().await;
}

/// Two requests with the same code at the same moment (a double tap, a retry racing the
/// first try): exactly one device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_code_claimed_twice_at_once_pairs_one_phone() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    for _ in 0..20 {
        let pairing = svc
            .start_phone_pairing("Phone".into(), DevicePlatform::Android)
            .await
            .unwrap();
        let code = pairing_code(&pairing);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let claims: Vec<_> = (0..2)
            .map(|_| {
                let (svc, code, barrier) = (svc.clone(), code.clone(), barrier.clone());
                tokio::task::spawn_blocking(move || {
                    barrier.wait();
                    svc.state.claim_phone_pairing(claim_with(code)).is_ok()
                })
            })
            .collect();
        let mut won = 0;
        for claim in claims {
            won += usize::from(claim.await.unwrap());
        }
        assert_eq!(won, 1);
    }
    assert_eq!(svc.list_devices().unwrap().len(), 20);
    svc.shutdown().await;
}

/// The whole path a phone takes, over the live bridge: claim the code, then use the
/// credentials. A signed request is a sign of life too, recorded only once its signature
/// has been checked (core.md 8).
#[tokio::test]
async fn a_phone_pairs_over_the_bridge_and_its_signed_requests_mark_it_seen() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let mut events = svc.subscribe();
    let pairing = svc
        .start_phone_pairing("Phone".into(), DevicePlatform::Android)
        .await
        .unwrap();
    let base = format!("https://127.0.0.1:{}", pairing.bridge_port);
    // Loopback in a test; a real phone sees the same certificate and the browser's warning.
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let response = client
        .post(format!("{base}/api/v1/pair"))
        .json(&serde_json::json!({ "code": pairing_code(&pairing) }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let answer: serde_json::Value = response.json().await.unwrap();
    assert_eq!(answer["desktop_id"], pairing.desktop_id.as_str());
    assert_eq!(answer["desktop_name"], "Desk");
    let device_id: Uuid = answer["device_id"].as_str().unwrap().parse().unwrap();
    assert!(matches!(
        next_pairing_event(&mut events).await.1,
        PhonePairingOutcome::Paired { device, .. } if device.id == device_id
    ));
    // Spent, and no other code is waiting: the route is gone.
    let again = client
        .post(format!("{base}/api/v1/pair"))
        .json(&serde_json::json!({ "code": pairing_code(&pairing) }))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 404);

    // Forget the sign of life of the claim, then sign a request with the device key.
    svc.state
        .db
        .update_device(device_id, |d| d.last_seen_at = None)
        .unwrap();
    let key: [u8; 32] = hex::decode(answer["device_key"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let health: serde_json::Value = client
        .get(format!("{base}/api/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let signer =
        lightning_bridge::signed::Signer::new(&key, device_id, health["epoch"].as_str().unwrap());

    // A request with a bad signature is no sign of life.
    let forged = lightning_bridge::signed::Signer::new(
        &[7; 32],
        device_id,
        health["epoch"].as_str().unwrap(),
    )
    .request("GET", "/api/v1/session", None)
    .await;
    let mut builder = client.get(format!("{base}/api/v1/session"));
    for (name, value) in &forged.headers {
        builder = builder.header(*name, value);
    }
    assert_eq!(builder.send().await.unwrap().status(), 401);
    let device = svc.state.db.find_device_by_id(device_id).unwrap().unwrap();
    assert!(device.last_seen_at.is_none());

    let request = signer.request("GET", "/api/v1/session", None).await;
    let mut builder = client.get(format!("{base}/api/v1/session"));
    for (name, value) in &request.headers {
        builder = builder.header(*name, value);
    }
    assert_eq!(builder.send().await.unwrap().status(), 200);
    let device = svc.state.db.find_device_by_id(device_id).unwrap().unwrap();
    assert!(device.last_seen_at.is_some());
    svc.shutdown().await;
}

#[test]
fn the_desktop_id_is_stable_short_and_does_not_reveal_the_device_id() {
    let id = Uuid::new_v4();
    assert_eq!(desktop_id(id), desktop_id(id));
    assert_ne!(desktop_id(id), desktop_id(Uuid::new_v4()));
    assert_eq!(desktop_id(id).len(), 16);
    assert!(!id.simple().to_string().contains(&desktop_id(id)));
}

/// UX-15 / MW-03: a paired phone can be sent back to the page at any time with a QR that
/// holds no secret; with no phone paired the bridge is not listening and there is nothing to
/// open.
#[tokio::test]
async fn the_page_can_be_opened_again_without_a_secret_in_the_link() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    assert!(svc.phone_page_links().await.unwrap().is_empty());

    let phone = pair_phone(&svc, "Phone", DevicePlatform::Android).await;
    let links = svc.phone_page_links().await.unwrap();
    let BridgeStatus::Running { port, .. } = svc.bridge_status() else {
        panic!("a paired phone keeps the bridge listening");
    };
    assert!(!links.is_empty());
    for link in &links {
        assert!(
            link.address.starts_with("https://") && link.address.ends_with(&format!(":{port}"))
        );
        assert_eq!(link.url, format!("{}/", link.address));
        assert!(!link.url.contains('#') && !link.url.contains(&phone.token));
        assert!(link.qr_svg.contains("<svg"));
    }
    assert_eq!(
        links.first().unwrap().address,
        format!("https://desk-{}.local:{port}", &svc.desktop_id()[..4])
    );
    assert!(!svc.state.pairing_open(), "no code was issued");
    svc.shutdown().await;
}

/// A page paired by address moves to the `.local` name: signed in, it gets a one-time code
/// that re-links its own device (the bridge hands the authenticated device, nothing else).
/// Claiming it keeps the device's id, queue and settings and retires the old credentials.
#[tokio::test]
async fn a_paired_page_moves_to_the_local_name_with_a_relink_code_for_itself() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    let phone = pair_phone(&svc, "Phone", DevicePlatform::Ios).await;
    let other = pair_phone(&svc, "Other", DevicePlatform::Android).await;
    svc.update_device_options(phone.device.id, false, false)
        .unwrap();
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "hi").unwrap();
    let queued = svc
        .queue_for_phone(phone.device.id, vec![file])
        .await
        .unwrap();

    let code = svc.state.relink_code_for(&phone.device).unwrap();
    assert!(svc.state.pairing_open(), "the pair route is open for it");
    // Until it is claimed, the old credentials keep working.
    assert!(svc.state.authenticate_bridge_token(&phone.token).is_some());

    let moved = svc
        .state
        .claim_phone_pairing(claim_with(code.clone()))
        .unwrap();
    assert!(moved.relinked);
    assert_eq!(moved.device.id, phone.device.id);
    assert_ne!(moved.token, phone.token);
    assert!(!moved.device.auto_accept_files && !moved.device.sync_clipboard);
    assert!(svc.state.authenticate_bridge_token(&phone.token).is_none());
    assert_eq!(
        svc.state
            .authenticate_bridge_token(&moved.token)
            .unwrap()
            .id,
        phone.device.id
    );
    assert_eq!(
        svc.state.db.list_outbox(Some(phone.device.id)).unwrap()[0].id,
        queued[0].id,
        "the queue stays with the device"
    );
    // The other phone is untouched, and the code worked once.
    assert!(svc.state.authenticate_bridge_token(&other.token).is_some());
    assert!(matches!(
        svc.state.claim_phone_pairing(claim_with(code)),
        Err(ClaimRefused::Invalid)
    ));

    // A removed phone, or a device not paired over the bridge, gets no code.
    assert!(svc.remove_device(other.device.id).unwrap());
    assert!(svc.state.relink_code_for(&other.device).is_none());
    let mut desktop = moved.device.clone();
    desktop.id = Uuid::new_v4();
    desktop.bridge_token_hash = None;
    desktop.bridge_key_hex = None;
    desktop.platform = DevicePlatform::Windows;
    svc.state.db.insert_device(&desktop).unwrap();
    assert!(svc.state.relink_code_for(&desktop).is_none());
    svc.shutdown().await;
}
