use super::*;
use tempfile::tempdir;

#[tokio::test]
async fn clipboard_syncs_between_trusted_desktops_only_when_enabled() {
    let lookup = MemoryLookup::new();
    let (d1, d2, d3) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, d1.path(), "Mac").await;
    let pc = start_desktop(&lookup, d2.path(), "PC").await;
    let stranger = start_desktop(&lookup, d3.path(), "Stranger").await;
    let (mac_on_pc, _) = pair_devices(&pc, &mac).await;
    // The stranger trusts the Mac, but the Mac does not trust the stranger.
    insert_desktop(&stranger, "Mac", &mac.node_id());

    let texts = |svc: &LightningService| -> Vec<String> {
        svc.list_clipboard(10)
            .unwrap()
            .into_iter()
            .filter_map(|i| i.text)
            .collect()
    };

    // A copy on the Mac lands in both histories, attributed to the Mac.
    let item = mac
        .share_local_clipboard_text("hello from the mac".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(texts(&mac), ["hello from the mac"]);
    assert_eq!(texts(&pc), ["hello from the mac"]);
    assert_eq!(pc.list_clipboard(1).unwrap()[0].source_device_name, "Mac");
    // And it is put on the PC's clipboard (a stand-in here, never the real one).
    let on_clipboard = |svc: &LightningService| svc.state.clipboard.system.detached_text();
    assert_eq!(on_clipboard(&pc).as_deref(), Some("hello from the mac"));

    // Seeing the same content again (the echo after writing it) is not a new copy,
    // and re-delivering the same item is harmless.
    assert!(mac
        .share_local_clipboard_text("hello from the mac".into())
        .await
        .unwrap()
        .is_none());
    mac.push_clipboard_to_devices(&item).await;
    assert_eq!(texts(&pc).len(), 1);

    // A row on one side only (pasted under 0.1.0): the stranger does not even send, since
    // the Mac's answer to a ping does not say it has the stranger as a device. A pair made
    // through an invite is mutual.
    assert!(mac.trusts_this_device_back(&pc.node_id()).await);
    assert!(!stranger.trusts_this_device_back(&mac.node_id()).await);
    let stray = stranger
        .share_local_clipboard_text("from a stranger".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stranger.push_clipboard_to_devices(&stray).await, 0);
    assert!(!texts(&mac).contains(&"from a stranger".to_string()));

    // The PC turns sync off for the Mac: further copies stay on the Mac.
    pc.set_device_options(mac_on_pc.id, true, false).unwrap();
    mac.share_local_clipboard_text("private".into())
        .await
        .unwrap();
    assert!(!texts(&pc).contains(&"private".to_string()));

    // Back on for the device, but the PC's global switch is off.
    pc.set_device_options(mac_on_pc.id, true, true).unwrap();
    let mut cfg = pc.config();
    cfg.clipboard.sync_with_trusted_devices = false;
    pc.update_config(cfg).unwrap();
    mac.share_local_clipboard_text("still private".into())
        .await
        .unwrap();
    assert!(!texts(&pc).contains(&"still private".to_string()));

    // Nothing that was refused reached a clipboard either.
    assert_eq!(on_clipboard(&pc).as_deref(), Some("hello from the mac"));
    assert_eq!(on_clipboard(&mac), None);

    for svc in [mac, pc, stranger] {
        svc.shutdown().await;
    }
}

use crate::clipboard::{ClipboardSource, Snapshot, MAX_CLIPBOARD_TEXT_BYTES};
use crate::service::clipboard_sync::{ClipboardRefusal, ClipboardSender};
use crate::state::CoreState;
use lightning_proto::{ClipboardItem, ClipboardKind, DevicePlatform, TrustedDevice};
use std::sync::Weak;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// An item as another device would send it.
fn remote_item(text: &str) -> ClipboardItem {
    ClipboardItem {
        id: Uuid::new_v4(),
        kind: ClipboardKind::Text,
        content_hash: lightning_crypto::blake3_hex(text.as_bytes()),
        text: Some(text.into()),
        image_b64: None,
        file_name: None,
        size_bytes: text.len() as u64,
        source_device_id: "remote-device".into(),
        source_device_name: "Remote".into(),
        pinned: false,
        created_at: Utc::now(),
    }
}

fn device(name: &str, platform: DevicePlatform, node_id: Option<&str>) -> TrustedDevice {
    TrustedDevice {
        id: Uuid::new_v4(),
        name: name.into(),
        platform,
        iroh_node_id: node_id.map(str::to_owned),
        bridge_token_hash: None,
        bridge_key_hex: None,
        auto_accept_files: false,
        sync_clipboard: true,
        last_seen_at: None,
        created_at: Utc::now(),
    }
}

/// A desktop with one trusted desktop (`peer-node`) and one paired phone, both with clipboard
/// sync on.
async fn desktop_with_peer_and_phone(
    lookup: &MemoryLookup,
    dir: &std::path::Path,
) -> (Arc<LightningService>, TrustedDevice, TrustedDevice) {
    let svc = start_desktop(lookup, dir, "Desk").await;
    let peer = device("Laptop", DevicePlatform::MacOs, Some("peer-node"));
    let phone = device("Phone", DevicePlatform::Ios, None);
    svc.state.db.insert_device(&peer).unwrap();
    svc.state.db.insert_device(&phone).unwrap();
    (svc, peer, phone)
}

fn history(svc: &LightningService) -> Vec<String> {
    svc.list_clipboard(100)
        .unwrap()
        .into_iter()
        .filter_map(|i| i.text)
        .collect()
}

fn set_clipboard_switches(svc: &LightningService, enabled: bool, sync_with_desktops: bool) {
    let mut cfg = svc.config();
    cfg.clipboard.enabled = enabled;
    cfg.clipboard.sync_with_trusted_devices = sync_with_desktops;
    svc.update_config(cfg).unwrap();
}

/// BC-12 / SB-11 / MW-M04: desktops and phones go through the same switches.
#[tokio::test]
async fn both_inbound_paths_obey_the_same_switches() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let (svc, peer, phone) = desktop_with_peer_and_phone(&lookup, dir.path()).await;
    let state = &svc.state;
    let from_peer =
        |text: &str| state.accept_peer_clipboard("peer-node", remote_item(text), false, true);
    let from_phone = |text: &str| state.accept_bridge_clipboard(&phone, remote_item(text));

    // Everything on, but the push did not come over the local network: refused, even from
    // a trusted device with every switch on.
    assert!(!state.accept_peer_clipboard("peer-node", remote_item("relayed"), false, false));
    assert!(state.latest_clipboard().is_none());

    // Everything on: both are taken, written to the clipboard and recorded.
    assert!(from_peer("peer 1"));
    assert_eq!(
        state.clipboard.system.detached_text().as_deref(),
        Some("peer 1")
    );
    assert_eq!(from_phone("phone 1"), Ok(()));
    assert_eq!(
        state.clipboard.system.detached_text().as_deref(),
        Some("phone 1")
    );
    assert_eq!(
        state.latest_clipboard().unwrap().text.as_deref(),
        Some("phone 1")
    );

    // Clipboard history off: neither is taken, and a phone cannot read what is stored.
    set_clipboard_switches(&svc, false, true);
    assert!(!from_peer("peer 2"));
    assert_eq!(from_phone("phone 2"), Err("clipboard_off".to_string()));
    assert!(state.latest_clipboard().is_none());

    // Sync with computers off: that is the switch for desktops; phones have their own toggle.
    set_clipboard_switches(&svc, true, false);
    assert!(!from_peer("peer 3"));
    assert_eq!(from_phone("phone 3"), Ok(()));

    // The per-device toggle, for each kind of sender.
    set_clipboard_switches(&svc, true, true);
    for id in [peer.id, phone.id] {
        state
            .db
            .update_device(id, |d| d.sync_clipboard = false)
            .unwrap();
    }
    assert!(!from_peer("peer 4"));
    let phone_off = state.db.find_device_by_id(phone.id).unwrap().unwrap();
    assert_eq!(
        state.accept_bridge_clipboard(&phone_off, remote_item("phone 4")),
        Err("device_clipboard_off".to_string())
    );
    // A node that is not a trusted device at all.
    assert!(!state.accept_peer_clipboard("stranger-node", remote_item("stranger"), false, true));

    assert_eq!(history(&svc), ["phone 3", "phone 1", "peer 1"]);
    assert_eq!(
        state.clipboard.system.detached_text().as_deref(),
        Some("phone 3")
    );
    svc.shutdown().await;
}

/// SP-14 / BC-12: only the text of an inbound item is taken; everything the sender claims
/// about it is recomputed or set from the sender's own device row.
#[tokio::test]
async fn hostile_inbound_items_are_rebuilt_from_their_text() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let (svc, peer, phone) = desktop_with_peer_and_phone(&lookup, dir.path()).await;
    let state = &svc.state;
    let mine = svc
        .record_local_clipboard_text("my own entry".into())
        .unwrap()
        .unwrap();

    // Reusing my entry's id is taken as one of mine coming back: nothing happens.
    let same_id = ClipboardItem {
        id: mine.id,
        ..remote_item("replaces yours")
    };
    assert!(state
        .accept_remote_clipboard(ClipboardSender::Desktop(&peer), same_id)
        .unwrap()
        .is_none());

    // Reuses the hash of my entry, claims to be pinned, tiny, from the future and from
    // someone else, and carries an image and a file name along.
    let hostile = ClipboardItem {
        content_hash: mine.content_hash.clone(),
        size_bytes: 1,
        pinned: true,
        created_at: Utc::now() + chrono::Duration::days(365),
        source_device_name: "Your Bank".into(),
        image_b64: Some("A".repeat(4096)),
        file_name: Some("x.exe".into()),
        ..remote_item("hostile text")
    };
    let stored = state
        .accept_remote_clipboard(ClipboardSender::Desktop(&peer), hostile)
        .unwrap()
        .unwrap();
    assert_ne!(stored.id, mine.id);
    assert_eq!(
        stored.content_hash,
        lightning_crypto::blake3_hex(b"hostile text")
    );
    assert_eq!(stored.size_bytes, "hostile text".len() as u64);
    assert!(!stored.pinned);
    assert!(stored.created_at <= Utc::now());
    assert_eq!(stored.source_device_name, "Laptop");
    assert_eq!(stored.source_device_id, peer.id.to_string());
    assert!(stored.image_b64.is_none() && stored.file_name.is_none());
    // My entry is untouched (a claimed hash used to delete entries with that hash, and a
    // claimed id to overwrite the entry), and the new one is the latest copy.
    let items = svc.list_clipboard(10).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[1], mine);
    assert_eq!(state.db.latest_clipboard().unwrap().unwrap().id, stored.id);

    // Refused whatever the item says about itself.
    let too_large = ClipboardItem {
        size_bytes: 10,
        ..remote_item(&"x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1))
    };
    let image = ClipboardItem {
        kind: ClipboardKind::ImagePng,
        text: None,
        image_b64: Some("iVBORw0KGgo=".into()),
        ..remote_item("")
    };
    let no_text = ClipboardItem {
        text: None,
        ..remote_item("declared text")
    };
    for (item, refusal) in [
        (too_large, ClipboardRefusal::TooLarge),
        (image, ClipboardRefusal::NotText),
        (no_text, ClipboardRefusal::NotText),
        (remote_item(" \n "), ClipboardRefusal::Empty),
    ] {
        for sender in [
            ClipboardSender::Desktop(&peer),
            ClipboardSender::Phone(&phone),
        ] {
            assert_eq!(
                state
                    .accept_remote_clipboard(sender, item.clone())
                    .unwrap_err(),
                refusal
            );
        }
    }
    // Delivered twice: taken once.
    let twice = remote_item("twice");
    assert!(state
        .accept_remote_clipboard(ClipboardSender::Phone(&phone), twice.clone())
        .unwrap()
        .is_some());
    assert!(state
        .accept_remote_clipboard(ClipboardSender::Phone(&phone), twice)
        .unwrap()
        .is_none());
    assert_eq!(svc.list_clipboard(10).unwrap().len(), 3);
    svc.shutdown().await;
}

/// BC-11 / SB-09 / MW-02: a phone gets the latest copy, not the newest pinned entry or one
/// with a fast clock, and nothing while the clipboard holds something unrecorded.
#[tokio::test]
async fn a_phone_gets_the_latest_copy() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let (svc, peer, _phone) = desktop_with_peer_and_phone(&lookup, dir.path()).await;
    let state = &svc.state;
    let latest = || state.latest_clipboard().and_then(|i| i.text);

    let old = svc
        .record_local_clipboard_text("old pinned snippet".into())
        .unwrap()
        .unwrap();
    svc.set_clipboard_pinned(old.id, true).unwrap();
    let ahead = ClipboardItem {
        created_at: Utc::now() + chrono::Duration::hours(1),
        ..remote_item("from a fast clock")
    };
    state
        .accept_remote_clipboard(ClipboardSender::Desktop(&peer), ahead)
        .unwrap();
    svc.record_local_clipboard_text("newest copy".into())
        .unwrap()
        .unwrap();
    assert_eq!(latest().as_deref(), Some("newest copy"));

    // A token copied for the user: not recorded, and not answered with "newest copy" either.
    assert!(
        !svc.copy_for_user("bearer-token"),
        "a detached clipboard is not the OS one"
    );
    assert_eq!(
        state.clipboard.system.detached_text().as_deref(),
        Some("bearer-token")
    );
    assert_eq!(latest(), None);
    assert!(!history(&svc).contains(&"bearer-token".to_string()));
    svc.record_local_clipboard_text("after the token".into())
        .unwrap()
        .unwrap();
    assert_eq!(latest().as_deref(), Some("after the token"));

    // The latest entry deleted (a secret copied by mistake): it is still what the clipboard
    // holds, so no older entry is handed out as the latest. Deleting an older one changes
    // nothing for the latest.
    let mistake = svc
        .record_local_clipboard_text("my password, oops".into())
        .unwrap()
        .unwrap();
    assert!(svc.delete_clipboard(mistake.id).unwrap());
    assert_eq!(latest(), None);
    let fine = svc
        .record_local_clipboard_text("fine to share".into())
        .unwrap()
        .unwrap();
    assert!(svc.delete_clipboard(old.id).unwrap());
    assert_eq!(latest().as_deref(), Some("fine to share"));
    assert_eq!(fine.text.as_deref(), Some("fine to share"));

    // The history listing goes as far as the setting allows, beyond 100 entries.
    let mut cfg = svc.config();
    cfg.clipboard.max_history = 500;
    svc.update_config(cfg).unwrap();
    for i in 0..150 {
        svc.record_local_clipboard_text(format!("copy {i}"))
            .unwrap()
            .unwrap();
    }
    assert_eq!(svc.clipboard_history().unwrap().len(), 154);
    svc.shutdown().await;
}

/// The watcher's view of a detached clipboard, the way another program would see it.
struct DetachedClipboard(Weak<CoreState>);

impl ClipboardSource for DetachedClipboard {
    fn change_count(&mut self) -> Option<u64> {
        None
    }

    fn read(&mut self) -> Snapshot {
        match self.0.upgrade() {
            Some(state) => state
                .clipboard
                .system
                .detached_text()
                .map_or(Snapshot::Empty, Snapshot::Text),
            None => Snapshot::Unavailable,
        }
    }
}

fn watch_detached(svc: &Arc<LightningService>) {
    let state = Arc::downgrade(&svc.state);
    svc.spawn_watcher(move || DetachedClipboard(state), Duration::from_millis(5));
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The whole loop with two watchers: a copy goes across once, the copy written on the other
/// side does not come back, and a token copied for the user goes nowhere. FL-17, BC-13.
#[tokio::test(flavor = "multi_thread")]
async fn watched_copies_sync_once_and_text_for_the_user_never() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, d1.path(), "Mac").await;
    let pc = start_desktop(&lookup, d2.path(), "PC").await;
    let (pc_on_mac, mac_on_pc) = pair_devices(&mac, &pc).await;
    mac.update_device_options(pc_on_mac.id, false, true)
        .unwrap();
    pc.update_device_options(mac_on_pc.id, false, true).unwrap();
    watch_detached(&mac);
    watch_detached(&pc);
    // Both watchers have had their first look at an empty clipboard.
    until("the first look", || {
        mac.state
            .clipboard
            .unrecorded
            .load(std::sync::atomic::Ordering::SeqCst)
            && pc
                .state
                .clipboard
                .unrecorded
                .load(std::sync::atomic::Ordering::SeqCst)
    })
    .await;

    // The first copy after an empty clipboard is recorded and sent.
    mac.state.clipboard.system.copy_from_another_app("hello");
    until("the copy on the PC", || history(&pc) == ["hello"]).await;
    until("the PC's clipboard", || {
        pc.state.clipboard.system.detached_text().as_deref() == Some("hello")
    })
    .await;
    let hello = lightning_crypto::blake3_hex(b"hello");
    until("the PC's watcher to see it", || {
        !pc.state.clipboard.system.own_write_pending(&hello)
    })
    .await;

    // A token copied for the user on the Mac.
    mac.copy_for_user("bearer-token");
    let token = lightning_crypto::blake3_hex(b"bearer-token");
    until("the Mac's watcher to see the token", || {
        !mac.state.clipboard.system.own_write_pending(&token)
    })
    .await;

    // A later copy arrives normally: everything before it has been handled.
    mac.state.clipboard.system.copy_from_another_app("later");
    until("the later copy on the PC", || history(&pc).len() == 2).await;
    assert_eq!(history(&pc), ["later", "hello"]);
    assert_eq!(history(&mac), ["later", "hello"]);
    // The PC never sent "hello" back as its own copy.
    let pc_items = pc.list_clipboard(10).unwrap();
    assert!(pc_items.iter().all(|i| i.source_device_name == "Mac"));
    for svc in [mac, pc] {
        svc.shutdown().await;
    }
}

/// BC-27: no service a test can start is attached to the OS clipboard, so the suite never
/// reads or replaces the developer's clipboard. `SystemClipboard::attached()` is only reached
/// from `start_configured` with `system_clipboard: true`, which tests do not call (it would
/// also use the real network).
#[tokio::test]
async fn test_services_are_never_attached_to_the_os_clipboard() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    assert!(!svc.state.clipboard.system.is_os());
    // Asking for the watcher on such a service starts nothing.
    svc.spawn_clipboard_watcher();
    assert!(!svc
        .state
        .clipboard
        .watching
        .load(std::sync::atomic::Ordering::SeqCst));
    svc.shutdown().await;
}

/// BC-26: lowering the history setting removes the extra entries at the next housekeeping
/// round, not only at the next copy; the listing follows the setting at once.
#[tokio::test]
async fn a_lowered_history_setting_is_applied_by_housekeeping() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let svc = start_desktop(&lookup, dir.path(), "Desk").await;
    for i in 0..5 {
        svc.record_local_clipboard_text(format!("copy {i}"))
            .unwrap()
            .unwrap();
    }
    let mut cfg = svc.config();
    cfg.clipboard.max_history = 2;
    svc.update_config(cfg).unwrap();
    assert_eq!(history_listing(&svc), ["copy 4", "copy 3"]);
    assert_eq!(svc.list_clipboard(100).unwrap().len(), 5);
    assert_eq!(svc.run_housekeeping_once(Utc::now()).clipboard, 3);
    assert_eq!(history(&svc), ["copy 4", "copy 3"]);
    svc.shutdown().await;
}

fn history_listing(svc: &LightningService) -> Vec<String> {
    svc.clipboard_history()
        .unwrap()
        .into_iter()
        .filter_map(|i| i.text)
        .collect()
}

/// A copied link to one of this device's own shares (to paste into a chat) is neither kept
/// in the history nor sent on; somebody else's link is an ordinary copy.
#[tokio::test]
async fn a_copied_link_to_an_own_share_is_not_recorded() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let mac = start_desktop(&lookup, d1.path(), "Mac").await;
    let pc = start_desktop(&lookup, d2.path(), "PC").await;
    let file = d1.path().join("notes.txt");
    std::fs::write(&file, b"notes").unwrap();
    let own = mac
        .create_p2p_share(
            vec![file.clone()],
            lightning_proto::ShareMode::P2pSeeding,
            lightning_proto::SharePolicy::default(),
        )
        .await
        .unwrap();
    let theirs = pc
        .create_p2p_share(
            vec![file],
            lightning_proto::ShareMode::P2pSeeding,
            lightning_proto::SharePolicy::default(),
        )
        .await
        .unwrap();

    assert!(mac
        .record_local_clipboard_text(format!("here you go: {} (until Friday)", own.share_uri))
        .unwrap()
        .is_none());
    assert!(history(&mac).is_empty());
    assert!(
        mac.state.latest_clipboard().is_none(),
        "not handed to a phone either"
    );

    let recorded = mac
        .record_local_clipboard_text(theirs.share_uri.clone())
        .unwrap()
        .expect("another device's link is a normal copy");
    assert_eq!(recorded.text.as_deref(), Some(theirs.share_uri.as_str()));
    mac.shutdown().await;
    pc.shutdown().await;
}

/// Two paired desktops with clipboard sync on for each other, and a share made on the Mac.
async fn desktops_with_a_share(
    lookup: &MemoryLookup,
    d1: &std::path::Path,
    d2: &std::path::Path,
) -> (Arc<LightningService>, Arc<LightningService>, String) {
    let mac = start_desktop(lookup, d1, "Mac").await;
    let pc = start_desktop(lookup, d2, "PC").await;
    let (pc_on_mac, mac_on_pc) = pair_devices(&mac, &pc).await;
    mac.update_device_options(pc_on_mac.id, false, true)
        .unwrap();
    pc.update_device_options(mac_on_pc.id, false, true).unwrap();
    let link = own_share_link(&mac, d1, "notes.txt").await;
    (mac, pc, link)
}

/// The link to a new share of `svc`'s, as the user would paste it into a chat.
async fn own_share_link(svc: &LightningService, dir: &std::path::Path, name: &str) -> String {
    let file = dir.join(name);
    std::fs::write(&file, name.as_bytes()).unwrap();
    let share = svc
        .create_p2p_share(
            vec![file],
            lightning_proto::ShareMode::P2pSeeding,
            lightning_proto::SharePolicy::default(),
        )
        .await
        .unwrap();
    format!("here you go: {}", share.share_uri)
}

/// A copied link to one of this device's own shares stays out of every history, but lands on
/// the clipboards of the user's other desktops: on the local network only, only on those that
/// keep it out of their history, and it does not come back.
#[tokio::test]
async fn an_own_share_link_reaches_the_other_desktops_clipboard_only() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let (mac, pc, link) = desktops_with_a_share(&lookup, d1.path(), d2.path()).await;
    let on_clipboard = |svc: &LightningService| svc.state.clipboard.system.detached_text();

    assert!(mac
        .share_local_clipboard_text(link.clone())
        .await
        .unwrap()
        .is_none());
    assert!(history(&mac).is_empty());
    // On the PC's clipboard (a stand-in, never the real one), and nowhere else there.
    assert_eq!(on_clipboard(&pc).as_deref(), Some(link.as_str()));
    assert!(history(&pc).is_empty());
    assert!(
        pc.state.latest_clipboard().is_none(),
        "nor handed to a phone"
    );
    // Written as the PC's own, so its watcher will not take it for a copy of the user's.
    let hash = lightning_crypto::blake3_hex(link.as_bytes());
    assert!(pc.state.clipboard.system.own_write_pending(&hash));
    // Seen again on the PC right away (a watcher that missed the mark): not sent back.
    assert!(pc
        .share_local_clipboard_text(link.clone())
        .await
        .unwrap()
        .is_none());
    assert_eq!(on_clipboard(&mac), None);
    assert!(history(&mac).is_empty() && history(&pc).is_empty());

    // Not on the local network: nothing is sent.
    let second = own_share_link(&mac, d1.path(), "second.txt").await;
    mac.p2p().treat_paths_as_off_lan(true);
    mac.share_local_clipboard_text(second.clone())
        .await
        .unwrap();
    assert_eq!(on_clipboard(&pc).as_deref(), Some(link.as_str()));
    mac.p2p().treat_paths_as_off_lan(false);

    // A desktop whose answer to a ping does not say it keeps such items out of its history
    // (one that would record it) gets no ephemeral item, but still ordinary copies.
    let pc_node = pc.node_id();
    let old_pong = lightning_net::PingReply {
        channel: lightning_proto::ChannelKind::LanDirect,
        rtt_ms: Some(1),
        as_device: true,
        ephemeral_clipboard: false,
        on_lan: true,
    };
    mac.state
        .devices
        .note_ping_reply(&pc_node, &old_pong, Instant::now());
    mac.share_local_clipboard_text(second.clone())
        .await
        .unwrap();
    assert_eq!(on_clipboard(&pc).as_deref(), Some(link.as_str()));
    assert!(mac
        .share_local_clipboard_text("an ordinary copy".into())
        .await
        .unwrap()
        .is_some());
    assert_eq!(on_clipboard(&pc).as_deref(), Some("an ordinary copy"));
    assert_eq!(history(&pc), ["an ordinary copy"]);

    // Told again that it does: the link goes.
    let new_pong = lightning_net::PingReply {
        ephemeral_clipboard: true,
        ..old_pong
    };
    mac.state
        .devices
        .note_ping_reply(&pc_node, &new_pong, Instant::now());
    mac.share_local_clipboard_text(second.clone())
        .await
        .unwrap();
    assert_eq!(on_clipboard(&pc).as_deref(), Some(second.as_str()));
    assert_eq!(history(&pc), ["an ordinary copy"]);

    // The sender's switches apply as to any copy: sync with computers off, nothing goes.
    let third = own_share_link(&mac, d1.path(), "third.txt").await;
    set_clipboard_switches(&mac, true, false);
    mac.share_local_clipboard_text(third.clone()).await.unwrap();
    assert_eq!(on_clipboard(&pc).as_deref(), Some(second.as_str()));
    // A link Lightning copies for the user goes nowhere either.
    set_clipboard_switches(&mac, true, true);
    mac.copy_for_user(&third);
    assert_eq!(on_clipboard(&pc).as_deref(), Some(second.as_str()));
    assert_eq!(history(&mac), ["an ordinary copy"]);

    for svc in [mac, pc] {
        svc.shutdown().await;
    }
}

/// An ephemeral item from another desktop goes through the same switches and limits as any,
/// and when taken changes the clipboard and nothing else.
#[tokio::test]
async fn an_ephemeral_item_obeys_the_switches_and_skips_the_history() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let (svc, peer, _phone) = desktop_with_peer_and_phone(&lookup, dir.path()).await;
    let state = &svc.state;
    let mut events = svc.subscribe();
    let ephemeral =
        |item: ClipboardItem| state.accept_peer_clipboard("peer-node", item, true, true);
    svc.record_local_clipboard_text("mine".into())
        .unwrap()
        .unwrap();

    // Not over the local network: refused.
    assert!(!state.accept_peer_clipboard("peer-node", remote_item("relayed"), true, false));
    // From a node that is not a device.
    assert!(!state.accept_peer_clipboard("stranger-node", remote_item("stranger"), true, true));
    // Switches.
    set_clipboard_switches(&svc, false, true);
    assert!(!ephemeral(remote_item("history off")));
    set_clipboard_switches(&svc, true, false);
    assert!(!ephemeral(remote_item("sync off")));
    set_clipboard_switches(&svc, true, true);
    state
        .db
        .update_device(peer.id, |d| d.sync_clipboard = false)
        .unwrap();
    assert!(!ephemeral(remote_item("device off")));
    state
        .db
        .update_device(peer.id, |d| d.sync_clipboard = true)
        .unwrap();
    // Size and kind.
    assert!(!ephemeral(remote_item(
        &"x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1)
    )));
    assert!(!ephemeral(remote_item(" ")));
    assert!(!ephemeral(ClipboardItem {
        kind: ClipboardKind::ImagePng,
        ..remote_item("image")
    }));
    assert_eq!(state.clipboard.system.detached_text(), None);
    assert_eq!(
        state.latest_clipboard().and_then(|i| i.text).as_deref(),
        Some("mine")
    );

    // Taken: on the clipboard, not in the history, no event, and the phone is not handed
    // the older entry as the latest copy.
    let link = remote_item("lightning://v3/link");
    assert!(ephemeral(link.clone()));
    assert_eq!(
        state.clipboard.system.detached_text().as_deref(),
        Some("lightning://v3/link")
    );
    assert_eq!(history(&svc), ["mine"]);
    assert!(state.latest_clipboard().is_none());
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(event, AppEvent::ClipboardReceived(_)),
            "no history event"
        );
    }
    // Delivered twice: taken once (acknowledged, but not written again).
    state.clipboard.system.copy_from_another_app("copied since");
    assert_eq!(
        state.accept_ephemeral_clipboard(ClipboardSender::Desktop(&peer), link),
        Ok(false)
    );
    assert_eq!(
        state.clipboard.system.detached_text().as_deref(),
        Some("copied since")
    );
    svc.shutdown().await;
}

/// The whole loop with two watchers: an own-share link copied on the Mac lands on the PC's
/// clipboard, neither watcher records it, and the PC does not send it back.
#[tokio::test(flavor = "multi_thread")]
async fn watched_own_share_links_reach_the_other_clipboard_once() {
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let (mac, pc, link) = desktops_with_a_share(&lookup, d1.path(), d2.path()).await;
    watch_detached(&mac);
    watch_detached(&pc);
    let unrecorded = |svc: &LightningService| {
        svc.state
            .clipboard
            .unrecorded
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    until("the first look", || unrecorded(&mac) && unrecorded(&pc)).await;

    mac.state.clipboard.system.copy_from_another_app(&link);
    until("the link on the PC's clipboard", || {
        pc.state.clipboard.system.detached_text().as_deref() == Some(link.as_str())
    })
    .await;
    let hash = lightning_crypto::blake3_hex(link.as_bytes());
    until("the PC's watcher to see it", || {
        !pc.state.clipboard.system.own_write_pending(&hash)
    })
    .await;

    // A later copy arrives normally: everything before it has been handled.
    mac.state.clipboard.system.copy_from_another_app("later");
    until("the later copy on the PC", || history(&pc) == ["later"]).await;
    assert_eq!(history(&mac), ["later"]);
    // The link never went back to the Mac.
    assert!(pc
        .list_clipboard(10)
        .unwrap()
        .iter()
        .all(|i| i.source_device_name == "Mac"));
    for svc in [mac, pc] {
        svc.shutdown().await;
    }
}

/// Lightning's own "copy link" for one of this device's shares reaches the other desktops'
/// clipboards, never a history; everything else Lightning copies for the user (tokens,
/// invites, a link to somebody else's share, a link with text around it) goes nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_share_link_copied_for_the_user_reaches_the_other_desktops_only_if_it_is_one() {
    use crate::clipboard::CopyKind;
    let lookup = MemoryLookup::new();
    let (d1, d2) = (tempdir().unwrap(), tempdir().unwrap());
    let (mac, pc, _) = desktops_with_a_share(&lookup, d1.path(), d2.path()).await;
    let on_clipboard = |svc: &LightningService| svc.state.clipboard.system.detached_text();
    let file = d1.path().join("copied.txt");
    std::fs::write(&file, b"copied").unwrap();
    let share = mac
        .create_p2p_share(
            vec![file],
            lightning_proto::ShareMode::P2pSeeding,
            lightning_proto::SharePolicy::default(),
        )
        .await
        .unwrap();
    let link = share.share_uri.clone();

    // Copied as a share link: on the Mac's clipboard and, in the background, on the PC's.
    mac.copy_for_user_as(&link, CopyKind::OwnShareLink);
    assert_eq!(on_clipboard(&mac).as_deref(), Some(link.as_str()));
    until("the link on the PC's clipboard", || {
        on_clipboard(&pc).as_deref() == Some(link.as_str())
    })
    .await;
    assert!(history(&mac).is_empty() && history(&pc).is_empty());
    assert!(mac.state.latest_clipboard().is_none() && pc.state.latest_clipboard().is_none());

    // Nothing else goes, whatever kind it is copied as.
    pc.state.clipboard.system.copy_from_another_app("untouched");
    let invite = mac
        .create_invite(lightning_proto::PairKind::Device)
        .unwrap()
        .uri;
    let theirs = own_share_link(&pc, d2.path(), "theirs.txt").await;
    let theirs = theirs.trim_start_matches("here you go: ").to_owned();
    for (text, kind) in [
        (link.as_str(), CopyKind::Private),
        ("bearer-token", CopyKind::Private),
        ("bearer-token", CopyKind::OwnShareLink),
        (invite.as_str(), CopyKind::OwnShareLink),
        (theirs.as_str(), CopyKind::OwnShareLink),
        (&format!("{link} my password"), CopyKind::OwnShareLink),
        (
            &format!("password: hunter2\n{link}"),
            CopyKind::OwnShareLink,
        ),
    ] {
        assert_eq!(mac.sync_copied_for_user(text, kind).await, 0, "{kind:?}");
        mac.copy_for_user_as(text, kind);
    }
    // The real link once more, after the others: when it has arrived, so would they have.
    let second = mac
        .create_p2p_share(
            vec![d1.path().join("notes.txt")],
            lightning_proto::ShareMode::P2pSeeding,
            lightning_proto::SharePolicy::default(),
        )
        .await
        .unwrap()
        .share_uri;
    assert_eq!(
        mac.sync_copied_for_user(&second, CopyKind::OwnShareLink)
            .await,
        1
    );
    assert_eq!(on_clipboard(&pc).as_deref(), Some(second.as_str()));
    assert!(history(&mac).is_empty() && history(&pc).is_empty());

    // The switches apply as to any copy.
    set_clipboard_switches(&mac, true, false);
    assert_eq!(
        mac.sync_copied_for_user(&link, CopyKind::OwnShareLink)
            .await,
        0
    );
    set_clipboard_switches(&mac, false, true);
    assert_eq!(
        mac.sync_copied_for_user(&link, CopyKind::OwnShareLink)
            .await,
        0
    );
    for svc in [mac, pc] {
        svc.shutdown().await;
    }
}
/// Clearing the history deletes what is not pinned and leaves the system clipboard alone; the
/// text that was the latest copy is recorded again when it is copied again.
#[tokio::test]
async fn clearing_the_history_keeps_pinned_entries_and_records_the_same_copy_again() {
    let lookup = MemoryLookup::new();
    let dir = tempdir().unwrap();
    let (svc, _peer, _phone) = desktop_with_peer_and_phone(&lookup, dir.path()).await;
    let state = &svc.state;
    let latest = || state.latest_clipboard().and_then(|i| i.text);

    let pinned = svc
        .record_local_clipboard_text("pinned snippet".into())
        .unwrap()
        .unwrap();
    svc.set_clipboard_pinned(pinned.id, true).unwrap();
    let older = svc
        .record_local_clipboard_text("older copy".into())
        .unwrap()
        .unwrap();
    let newest = svc
        .record_local_clipboard_text("same text".into())
        .unwrap()
        .unwrap();
    state.clipboard.system.set_text("on the clipboard");

    let mut cleared = svc.clear_clipboard_history().unwrap();
    cleared.sort();
    let mut expected = vec![older.id, newest.id];
    expected.sort();
    assert_eq!(cleared, expected);
    assert_eq!(history(&svc), ["pinned snippet"]);
    // The system clipboard is not the history's to clear.
    assert_eq!(
        state.clipboard.system.detached_text().as_deref(),
        Some("on the clipboard")
    );
    // The latest copy was cleared: the pinned entry is not handed out in its place.
    assert_eq!(latest(), None);
    assert!(svc.clear_clipboard_history().unwrap().is_empty());

    // The same text copied again is a new entry, and the latest copy again.
    let again = svc
        .record_local_clipboard_text("same text".into())
        .unwrap()
        .expect("a copy of cleared text is recorded again");
    assert_ne!(again.id, newest.id);
    assert_eq!(history(&svc), ["pinned snippet", "same text"]);
    assert_eq!(latest().as_deref(), Some("same text"));
    svc.shutdown().await;
}
