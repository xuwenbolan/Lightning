use anyhow::Result;
use chrono::{Duration, Utc};
use clap::{Parser, Subcommand};
use lightning_core::{init_logging, AppConfig, LightningService};
use lightning_proto::{ArchiveEncryption, DevicePlatform, ShareMode, SharePolicy};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "lightning",
    version,
    about = "Lightning v2 — Cross-ecosystem P2P & OpenList transfer engine"
)]
struct Cli {
    /// Override data directory (defaults to OS app data directory)
    #[arg(long)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Seed file(s) or folder(s) over P2P (iroh + iroh-blobs) and wait for receivers
    Send {
        /// Paths to files or directories to share
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Optional password protection
        #[arg(short, long)]
        password: Option<String>,
        /// Expire after N hours
        #[arg(long)]
        ttl_hours: Option<i64>,
        /// Maximum number of downloads before auto-closing
        #[arg(long)]
        max_downloads: Option<u32>,
        /// Burn after first successful download
        #[arg(long)]
        burn: bool,
    },
    /// Archive file(s) or folder(s) to configured OpenList WebDAV storage
    Archive {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Upload unencrypted for OpenList direct browser download instead of E2EE
        #[arg(long)]
        plain: bool,
        /// Expire and auto-delete from OpenList after N hours
        #[arg(long)]
        ttl_hours: Option<i64>,
    },
    /// Receive a Lightning share ticket (`lightning://v2/...`)
    Recv {
        ticket: String,
        #[arg(short, long)]
        out: Option<PathBuf>,
        #[arg(short, long)]
        password: Option<String>,
    },
    /// Pair a phone over the LAN bridge and print its pairing link + Bearer Token
    PairIos {
        name: String,
        /// Pair an Android phone (uses the bridge web page) instead of an iPhone
        #[arg(long)]
        android: bool,
    },
    /// Run headless daemon (P2P seeding + LAN Bridge for iOS Shortcuts)
    Daemon,
    /// Show node ID, active shares, and trusted devices
    Status,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let data_dir = cli.data_dir.unwrap_or_else(AppConfig::default_data_dir);
    let _log_guard = init_logging(&data_dir.join("logs"))?;

    let svc = LightningService::start(data_dir).await?;
    let result = run(&svc, cli.command).await;
    svc.shutdown().await;
    result
}

async fn run(svc: &LightningService, command: Commands) -> Result<()> {
    match command {
        Commands::Send {
            paths,
            password,
            ttl_hours,
            max_downloads,
            burn,
        } => {
            let password_hash = match password {
                Some(pw) => Some(lightning_crypto::hash_password(&pw)?),
                None => None,
            };
            let policy = SharePolicy {
                expires_at: ttl_hours.map(|h| Utc::now() + Duration::hours(h)),
                max_downloads,
                password_hash,
                burn_after_read: burn,
            };
            let share = svc
                .create_p2p_share(paths, ShareMode::P2pSeeding, policy)
                .await?;
            println!("⚡ Share ready! Waiting for receivers (Ctrl+C to stop)...");
            println!("Share ID : {}", share.id);
            println!(
                "Files    : {} ({} bytes)",
                share.file_count, share.total_bytes
            );
            println!("Ticket   :\n{}", share.share_uri);
            tokio::signal::ctrl_c().await?;
        }
        Commands::Archive {
            paths,
            plain,
            ttl_hours,
        } => {
            let encryption = if plain {
                ArchiveEncryption::PlainDirect
            } else {
                ArchiveEncryption::E2ee
            };
            let policy = SharePolicy {
                expires_at: ttl_hours.map(|h| Utc::now() + Duration::hours(h)),
                ..Default::default()
            };
            let share = svc
                .create_openlist_archive(paths, encryption, policy)
                .await?;
            println!("☁️  Archived to OpenList!");
            println!("Share ID : {}", share.id);
            println!("Mode     : {:?}", encryption);
            println!("Link/Code:\n{}", share.share_uri);
        }
        Commands::Recv {
            ticket,
            out,
            password,
        } => {
            let files = svc.receive_ticket(&ticket, password, out).await?;
            println!("✅ Download complete ({} files):", files.len());
            for f in files {
                println!("  - {}", f.display());
            }
        }
        Commands::PairIos { name, android } => {
            let platform = if android {
                DevicePlatform::Android
            } else {
                DevicePlatform::Ios
            };
            let info = svc.pair_bridge_device(name, platform).await?;
            let scheme = if info.tls_enabled { "https" } else { "http" };
            println!("📱 Phone Paired: {}", info.device.name);
            println!("Device ID    : {}", info.device.id);
            for link in &info.pair_links {
                println!("Pair link    : {} (open on the phone)", link.url);
            }
            println!(
                "LAN URL      : {scheme}://{}:{}",
                info.local_host_hint, info.bridge_port
            );
            if let Some(fp) = info.tls_fingerprint {
                println!("TLS FP (B3)  : {fp}");
            }
            println!("Bearer Token : {} (TLS only)", info.bearer_token);
            println!(
                "Device Key   : {} (Zero-Trust Signed / E2EE)",
                info.device_key_hex
            );
            println!(
                "⚠️  Save these credentials in your iOS Shortcut; they will not be displayed again."
            );
        }
        Commands::Daemon => {
            let port = svc.bridge_port().await.unwrap_or(0);
            println!("⚡ Lightning daemon running");
            println!("Node ID    : {}", svc.node_id());
            println!("LAN Bridge : http://0.0.0.0:{port}");
            println!("Press Ctrl+C to stop.");
            tokio::signal::ctrl_c().await?;
        }
        Commands::Status => {
            println!("Node ID : {}", svc.node_id());
            println!("Bridge  : {:?}", svc.bridge_port().await);
            let shares = svc.list_shares()?;
            println!("Shares  : {} total", shares.len());
            let devices = svc.list_devices()?;
            println!("Devices : {} trusted", devices.len());
        }
    }

    Ok(())
}
