use crate::config::ConfigRecovery;
use lightning_proto::{
    ChannelKind, ClipboardItem, Contact, ContactPresence, DevicePresence, IncomingOffer,
    OutboxItem, OutgoingOffer, PairedPeer, ShareRecord, TransferProgressEvent,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

/// Something that was wrong at startup and was worked around instead of stopping the app.
///
/// Not an [`AppEvent`]: it happens before any frontend is listening. The shell asks for the
/// list once the UI is up (`LightningService::startup_notices`) and tells the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StartupNotice {
    /// `config.toml` was damaged. Settings may have changed, and privacy switches that could
    /// not be read are off.
    ConfigRecovered(ConfigRecovery),
    /// The custom relay URL in the settings cannot be used. This run uses the default
    /// relays; the stored value is untouched so the user can correct it.
    RelayUrlIgnored,
    /// The blob store (the app's working copy of what it is sharing) could not be opened and
    /// was replaced by an empty one. Active shares were seeded again from their source
    /// files; a share whose files are gone is marked failed. `backup_path` is the old store:
    /// nothing in it is needed any more and it can be deleted.
    BlobStoreReset { backup_path: PathBuf },
    /// The file with this device's identity was damaged, so the device has a new identity.
    /// Devices that trusted it have to be paired again and links it handed out no longer
    /// work. `backup_path` is the damaged file.
    IdentityReset { backup_path: PathBuf },
    /// The state database was damaged and could not be opened. It was moved to
    /// `backup_path` and the app started with an empty one: history, shares and paired
    /// devices are gone from the app (phones and desktops need pairing again).
    StateDbRecovered { backup_path: PathBuf },
    /// The LAN bridge's root certificate changed (this computer was renamed, the root's key
    /// was damaged, or the root neared its end) after an iPhone setup profile with the old
    /// one was handed out: that iPhone has to install the profile again (and the Shortcuts
    /// scan their setup code again after a rename). Shown on every start until a new
    /// profile is handed out.
    IosProfileOutdated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AppEvent {
    TransferProgress(TransferProgressEvent),
    ShareUpdated(ShareRecord),
    ClipboardReceived(ClipboardItem),
    ChannelAdvice {
        task_id: Uuid,
        channel: ChannelKind,
        rtt_ms: Option<u32>,
        /// Sent as `suggest_openlist`, the name the frontend has known it by.
        #[serde(rename = "suggest_openlist")]
        suggest_cloud: bool,
    },
    UpdateReady {
        version: String,
    },
    DevicePresence {
        devices: Vec<DevicePresence>,
    },
    /// The queue of files waiting for phones changed (queued, downloaded or removed).
    OutboxUpdated {
        items: Vec<OutboxItem>,
    },
    /// The user's People changed: a contact was suggested, added, renamed, blocked, removed,
    /// or became a trusted device. The whole list, as `list_contacts` returns it.
    ContactsUpdated {
        contacts: Vec<Contact>,
    },
    /// Someone used an invite this device made; `peer` is how they are now stored here.
    InviteAccepted {
        invite_id: Uuid,
        peer: PairedPeer,
    },
    /// A direct send or a request changed. Both whole lists, as `list_incoming_offers` and
    /// `list_outgoing_offers` return them.
    OffersUpdated {
        incoming: Vec<IncomingOffer>,
        outgoing: Vec<OutgoingOffer>,
    },
    /// The LAN bridge started, stopped or failed to start.
    BridgeStatus {
        status: crate::service::BridgeStatus,
    },
    /// A pairing code the desktop showed has ended: a phone claimed it, it expired, it was
    /// withdrawn or replaced.
    PhonePairing {
        pairing_id: Uuid,
        outcome: crate::service::PhonePairingOutcome,
    },
    /// The proxy situation changed: Lightning's settings, the system's proxy settings, or
    /// what the relay connection found when it used the proxy. As `network_status` returns it.
    NetworkStatus {
        status: lightning_netenv::NetworkStatus,
    },
    /// A presence round for the user's People ended: whether each accepted contact is
    /// online, as `contact_presence` returns it. Empty while this device does not share its
    /// presence (`privacy.share_presence` off). At most about once a minute.
    ContactPresence {
        contacts: Vec<ContactPresence>,
    },
    /// A phone used its bearer token for the first time (made by
    /// `create_shortcut_credentials`, so never seen before): the iPhone setup guide shows it
    /// as connected.
    PhoneFirstSeen {
        device_id: Uuid,
    },
    /// The LAN bridge's root certificate changed while the app runs (this computer was
    /// renamed) after an iPhone setup profile with the old one was handed out: the same as
    /// [`StartupNotice::IosProfileOutdated`], which says so at every start after this.
    IosProfileOutdated,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn device_presence_event_serializes_for_the_frontend() {
        let ev = AppEvent::DevicePresence {
            devices: vec![DevicePresence {
                device_id: Uuid::nil(),
                online: true,
                channel: ChannelKind::LanDirect,
                rtt_ms: Some(2),
                checked_at: Utc::now(),
                not_trusted_back: false,
                on_lan: true,
            }],
        };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["event"], "device_presence");
        assert_eq!(json["devices"][0]["channel"], "lan_direct");
        assert_eq!(json["devices"][0]["on_lan"], true);
        assert!(json["devices"][0].get("not_trusted_back").is_none());
    }

    #[test]
    fn contact_presence_event_serializes_for_the_frontend() {
        let ev = AppEvent::ContactPresence {
            contacts: vec![ContactPresence {
                contact_id: Uuid::nil(),
                online: true,
                channel: ChannelKind::Relay,
                rtt_ms: Some(140),
                checked_at: Utc::now(),
            }],
        };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["event"], "contact_presence");
        let row = &json["contacts"][0];
        assert_eq!(row["contact_id"], Uuid::nil().to_string());
        assert_eq!(row["online"], true);
        assert_eq!(row["channel"], "relay");
        assert_eq!(row["rtt_ms"], 140);
        assert!(row["checked_at"].is_string());
        let back: AppEvent = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), json);
    }

    #[test]
    fn store_and_identity_notices_serialize_for_the_frontend() {
        let notice = StartupNotice::BlobStoreReset {
            backup_path: PathBuf::from("/data/blobs.bad-20260101-000000"),
        };
        assert_eq!(
            serde_json::to_value(&notice).unwrap(),
            serde_json::json!({
                "kind": "blob_store_reset",
                "backup_path": "/data/blobs.bad-20260101-000000"
            })
        );
        let notice = StartupNotice::IdentityReset {
            backup_path: PathBuf::from("/data/node.key.bad-20260101-000000"),
        };
        assert_eq!(
            serde_json::to_value(&notice).unwrap()["kind"],
            "identity_reset"
        );
    }

    /// One of each event exactly as 0.1.0 emitted it. `tauri.ts` mirrors these by hand, so a
    /// field may be added (optional, left out when absent) but nothing may change shape.
    #[test]
    fn events_keep_the_shape_the_frontend_mirrors() {
        let frozen: Vec<serde_json::Value> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../lightning-proto/tests/fixtures/baseline/app_events.json"
        )))
        .unwrap();
        let names: Vec<_> = frozen
            .iter()
            .map(|e| e["event"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "transfer_progress",
                "share_updated",
                "clipboard_received",
                "channel_advice",
                "update_ready",
                "device_presence",
                "outbox_updated"
            ]
        );
        for value in frozen {
            let event: AppEvent = serde_json::from_value(value.clone()).expect("decodes");
            assert_eq!(serde_json::to_value(&event).unwrap(), value);
        }
    }
}
