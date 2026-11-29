//! Remembering where trusted desktops were reached.
//!
//! Trusted desktops are dialled by node id. Without help, iroh finds a node id through n0's
//! lookup service on the internet, so two paired machines on a network without internet (or
//! one that blocks n0) could not find each other even when they had talked an hour before.
//! The addresses each trusted desktop was last reached at are saved here and handed back to
//! the node at the next start, next to what LAN discovery hears (`lightning_net::lan`).
//! They are hints: a connection is authenticated by the node id whatever address it uses.
//! Addresses of a device that is no longer trusted are forgotten at the next save.

use super::LightningService;
use chrono::Utc;
use lightning_net::PeerAddr;
use lightning_storage::PeerAddress;
use tracing::{debug, warn};

impl LightningService {
    /// Save where every trusted desktop that this node was in touch with lately can be
    /// reached, and forget the addresses of devices that are no longer trusted.
    pub(crate) async fn remember_peer_addresses(&self) {
        let trusted = match self.state.db.list_devices() {
            Ok(devices) => devices
                .into_iter()
                .filter_map(|device| device.iroh_node_id)
                .collect::<Vec<_>>(),
            Err(err) => {
                warn!(%err, "could not list trusted devices to remember their addresses");
                return;
            }
        };
        for node_id in &trusted {
            let Some(known) = self.p2p.known_address(node_id).await else {
                continue;
            };
            let stored = PeerAddress {
                relay_url: known.relay_url,
                direct: known.direct.iter().map(ToString::to_string).collect(),
                seen_at: Utc::now(),
            };
            if let Err(err) = self.state.db.upsert_peer_address(node_id, &stored) {
                warn!(%err, "could not remember where a trusted device was reached");
            }
        }
        if let Err(err) = self.state.db.retain_peer_addresses(&trusted) {
            warn!(%err, "could not forget the addresses of removed devices");
        }
    }

    /// Hand the saved addresses of the trusted desktops to the node. At startup.
    pub(super) fn restore_peer_addresses(&self) {
        let (Ok(devices), Ok(saved)) = (
            self.state.db.list_devices(),
            self.state.db.list_peer_addresses(),
        ) else {
            return;
        };
        let mut restored = 0usize;
        for (node_id, address) in saved {
            let trusted = devices
                .iter()
                .any(|device| device.iroh_node_id.as_deref() == Some(node_id.as_str()));
            if !trusted {
                continue;
            }
            let hint = PeerAddr {
                relay_url: address.relay_url,
                direct: address
                    .direct
                    .iter()
                    .filter_map(|socket| socket.parse().ok())
                    .collect(),
            };
            restored += usize::from(self.p2p.remember_address(&node_id, &hint));
        }
        if restored > 0 {
            debug!(
                restored,
                "remembered addresses of trusted devices handed to the node"
            );
        }
    }
}
