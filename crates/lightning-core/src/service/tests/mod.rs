//! Integration tests that drive whole services over an in-memory address lookup. One file per
//! feature area, mirroring the modules under `service/`; shared helpers live here.

mod authorize;
mod blob_store;
mod clipboard_sync;
mod cloud;
mod cloud_links;
mod config_update;
mod describe;
mod devices;
mod end_to_end;
mod housekeeping;
mod ios_setup;
mod network;
mod offers;
mod pairing;
mod pairing_outbox;
mod people;
mod presence_routes;
mod relay_tokens;
mod share_policy;
mod shares;
mod startup;
mod storage;
mod transfer_lifecycle;
mod transfers;

use super::*;
use crate::config::AppConfig;
// `start` moved to `load_or_reset_secret_key`; the restart tests still load keys this way.
use lightning_net::load_or_create_secret_key;
use lightning_net::MemoryLookup;

/// A desktop with an in-memory database and blob store, reachable through `lookup`. Its LAN
/// bridge listens on a loopback port of its own once a phone is paired, never before.
async fn start_desktop(
    lookup: &MemoryLookup,
    dir: &std::path::Path,
    name: &str,
) -> Arc<LightningService> {
    let db = StateDb::open_in_memory().unwrap();
    start_desktop_with(lookup, dir, name, db, StoreConfig::InMemory)
        .await
        .unwrap()
}

/// Like [`start_desktop`], on a given database and blob store (for restart tests).
async fn start_desktop_with(
    lookup: &MemoryLookup,
    dir: &std::path::Path,
    name: &str,
    db: StateDb,
    store: StoreConfig,
) -> anyhow::Result<Arc<LightningService>> {
    let mut cfg = AppConfig::default();
    cfg.bridge.port = 0;
    cfg.bridge.enable_mdns = false;
    cfg.device_name = name.into();
    cfg.download_dir = dir.join("dl");
    let svc = LightningService::start_with_options(
        dir.to_path_buf(),
        cfg,
        db,
        SecretKey::generate(),
        store,
        DiscoveryConfig::LocalLoopback(lookup.clone()),
        true,
    )
    .await?;
    lookup.add_endpoint_info(svc.p2p().endpoint_addr());
    Ok(svc)
}

/// Pair `a` and `b` as each other's trusted devices the way users do: `a` makes an invite,
/// `b` accepts it. Returns `b` as `a` stores it and `a` as `b` stores it.
async fn pair_devices(
    a: &LightningService,
    b: &LightningService,
) -> (
    lightning_proto::TrustedDevice,
    lightning_proto::TrustedDevice,
) {
    let invite = a.create_invite(lightning_proto::PairKind::Device).unwrap();
    let lightning_proto::PairedPeer::Device(a_on_b) = b.accept_invite(&invite.uri).await.unwrap()
    else {
        panic!("a device invite pairs a device");
    };
    let b_on_a = a
        .state
        .db
        .find_device_by_node_id(&b.node_id())
        .unwrap()
        .expect("the inviter stored the joiner");
    (b_on_a, a_on_b)
}

/// A trusted desktop row written straight into `svc`'s database, with nobody asked: for
/// tests that need a one-sided or unreachable pairing, which invites never produce.
fn insert_desktop(
    svc: &LightningService,
    name: &str,
    node_id: &str,
) -> lightning_proto::TrustedDevice {
    let device = lightning_proto::TrustedDevice {
        id: uuid::Uuid::new_v4(),
        name: name.into(),
        platform: lightning_proto::DevicePlatform::MacOs,
        iroh_node_id: Some(node_id.into()),
        bridge_token_hash: None,
        bridge_key_hex: None,
        auto_accept_files: true,
        sync_clipboard: true,
        last_seen_at: None,
        created_at: Utc::now(),
    };
    svc.state.db.insert_device(&device).unwrap();
    device
}

/// The one-time code in a pairing link (`...#pair=<code>&...`).
fn pairing_code(pairing: &PhonePairing) -> String {
    let fragment = pairing.pair_links[0].url.split_once('#').unwrap().1;
    fragment
        .split('&')
        .find_map(|pair| pair.strip_prefix("pair="))
        .unwrap()
        .to_owned()
}

/// Claim `pairing` the way the bridge page does.
fn claim_pairing(
    svc: &LightningService,
    pairing: &PhonePairing,
) -> Result<lightning_bridge::ClaimedPairing, lightning_bridge::ClaimRefused> {
    svc.state
        .claim_phone_pairing(lightning_bridge::PairingClaim {
            code: pairing_code(pairing),
            device_name: None,
            platform: None,
            remote: std::net::Ipv4Addr::LOCALHOST.into(),
        })
}

/// Pair a phone end to end: show a code and claim it. The answer holds the stored device
/// and its bearer token.
async fn pair_phone(
    svc: &LightningService,
    name: &str,
    platform: lightning_proto::DevicePlatform,
) -> lightning_bridge::ClaimedPairing {
    let pairing = svc
        .start_phone_pairing(name.into(), platform)
        .await
        .unwrap();
    claim_pairing(svc, &pairing).unwrap()
}
