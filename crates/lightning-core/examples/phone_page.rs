//! A throwaway desktop for working on the phone page (`crates/lightning-bridge/src/web`).
//!
//! Runs a real service with its LAN bridge on loopback, in a data directory of its own (never
//! the app's), and takes commands on stdin so a browser test can play the desktop's part:
//!
//! ```text
//! cargo run -p lightning-core --example phone_page -- <empty scratch dir> [desktop name]
//! pair                -> "PAIR https://127.0.0.1:<port>/#pair=..."   (a one-time pairing link)
//! queue <path>        -> "QUEUED <n>"     queue a file or folder for every paired phone
//! clip <text>         -> "CLIP"           copy text on the "desktop"
//! revoke              -> "REVOKED <n>"    unpair every phone
//! quit
//! ```
//!
//! It prints `PAIRED`, `TRANSFER <json>`, `OUTBOX <n>` and `CLIPBOARD <json text>` as the
//! service reports them.

use lightning_core::{AppConfig, AppEvent, LightningService};
use lightning_net::{DiscoveryConfig, MemoryLookup, SecretKey, StoreConfig};
use lightning_proto::DevicePlatform;
use lightning_storage::StateDb;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, BufReader};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let dir = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or_else(|| anyhow::anyhow!("usage: phone_page <empty scratch dir>"))?,
    );
    std::fs::create_dir_all(&dir)?;
    anyhow::ensure!(
        std::fs::read_dir(&dir)?.next().is_none(),
        "{} is not empty; give the harness a directory of its own",
        dir.display()
    );

    let mut config = AppConfig {
        // A second argument names the "desktop", to see how the page copes with long names.
        device_name: std::env::args()
            .nth(2)
            .unwrap_or_else(|| "Studio-Mac".into()),
        download_dir: dir.join("received"),
        ..AppConfig::default()
    };
    config.bridge.port = 0;
    config.bridge.enable_mdns = false;
    let service = LightningService::start_with_options(
        dir.clone(),
        config,
        StateDb::open(dir.join("state.db"))?,
        SecretKey::generate(),
        StoreConfig::InMemory,
        DiscoveryConfig::LocalLoopback(MemoryLookup::new()),
        true,
    )
    .await?;

    let mut events = service.subscribe();
    tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            match event {
                AppEvent::PhonePairing { .. } => println!("PAIRED"),
                AppEvent::ClipboardReceived(item) => println!(
                    "CLIPBOARD {}",
                    serde_json::to_string(&item.text).unwrap_or_default()
                ),
                AppEvent::OutboxUpdated { items } => println!("OUTBOX {}", items.len()),
                AppEvent::TransferProgress(progress) => {
                    println!(
                        "TRANSFER {}",
                        serde_json::to_string(&progress).unwrap_or_default()
                    )
                }
                _ => {}
            }
        }
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    println!("READY");
    while let Some(line) = lines.next_line().await? {
        let (command, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        let phones = || {
            service
                .list_devices()
                .unwrap_or_default()
                .into_iter()
                .filter(|d| d.bridge_token_hash.is_some())
                .collect::<Vec<_>>()
        };
        match command {
            "pair" => {
                let pairing = service
                    .start_phone_pairing(String::new(), DevicePlatform::Unknown)
                    .await?;
                // The links name this machine's LAN addresses; the bridge of a service
                // started this way listens on loopback.
                let fragment = pairing.pair_links[0].url.split_once('#').unwrap().1;
                println!("PAIR https://127.0.0.1:{}/#{fragment}", pairing.bridge_port);
            }
            "queue" => {
                let mut queued = 0;
                for device in phones() {
                    queued += service
                        .queue_for_phone(device.id, vec![PathBuf::from(rest)])
                        .await?
                        .len();
                }
                println!("QUEUED {queued}");
            }
            "clip" => {
                service.share_local_clipboard_text(rest.to_owned()).await?;
                println!("CLIP");
            }
            "revoke" => {
                let devices = phones();
                for device in &devices {
                    service.remove_device(device.id)?;
                }
                println!("REVOKED {}", devices.len());
            }
            "quit" => break,
            other => println!("ERROR unknown command {other}"),
        }
    }
    service.shutdown().await;
    Ok(())
}
