use crate::config::AppConfig;
use crate::logfile::{
    prune_logs, DailyLogFile, SanitizedStderr, LOG_FILE_PREFIX, MAX_LOG_AGE, MAX_TOTAL_LOG_BYTES,
};
use crate::redact::Redactor;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{
    filter::{filter_fn, LevelFilter},
    fmt,
    layer::SubscriberExt,
    util::SubscriberInitExt,
    EnvFilter, Layer,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// Where log lines go besides the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogOptions {
    /// The most verbose level shown on stderr; `None` for no console output.
    pub console: Option<tracing::Level>,
}

impl Default for LogOptions {
    fn default() -> Self {
        Self {
            console: Some(tracing::Level::INFO),
        }
    }
}

/// The app crates at info, the networking stack only from warn: iroh's info lines are
/// mostly connection chatter that names node ids and addresses.
const DEFAULT_FILTER: &str = "info,iroh=warn,iroh_relay=warn,iroh_blobs=warn,iroh_dns=warn,noq=warn,noq_proto=warn,noq_udp=warn,quinn=warn,quinn_proto=warn,quinn_udp=warn";

/// Initialize console (stderr) and daily JSON file logging. Keep the returned
/// `WorkerGuard` alive until application shutdown. `RUST_LOG` overrides the levels.
pub fn init_logging(log_dir: &Path) -> anyhow::Result<WorkerGuard> {
    init_logging_with(log_dir, LogOptions::default())
}

/// [`init_logging`] with a choice of console output; the CLI keeps stdout for its results.
pub fn init_logging_with(log_dir: &Path, options: LogOptions) -> anyhow::Result<WorkerGuard> {
    std::fs::create_dir_all(log_dir)?;
    crate::private_files::restrict_dir(log_dir);
    prune_logs(log_dir, SystemTime::now(), MAX_LOG_AGE, MAX_TOTAL_LOG_BYTES);
    let (non_blocking, guard) = tracing_appender::non_blocking(DailyLogFile::new(log_dir));

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));
    let console = options.console.map(|level| {
        fmt::layer()
            .with_target(false)
            .with_ansi(false)
            .with_writer(SanitizedStderr)
            .with_filter(LevelFilter::from_level(level))
    });

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(filter_fn(|meta| !is_benign_shutdown_noise(meta)))
        .with(console)
        .with(fmt::layer().json().with_writer(non_blocking))
        .try_init();

    Ok(guard)
}

/// Console logging only (stderr, sanitized), for commands that must not write to a data
/// directory another process owns.
pub fn init_console_logging(console: Option<tracing::Level>) {
    let Some(level) = console else {
        return;
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(filter_fn(|meta| !is_benign_shutdown_noise(meta)))
        .with(
            fmt::layer()
                .with_target(false)
                .with_ansi(false)
                .with_writer(SanitizedStderr)
                .with_filter(LevelFilter::from_level(level)),
        )
        .try_init();
}

/// iroh 1.5 logs `ERROR relay_recv_channel closed` from this exact module when the endpoint
/// closes and the relay actor exits before the QUIC socket's final poll. It is a benign
/// shutdown race inside iroh. This is the only `error!` in that module; its `warn!`s and
/// submodules (e.g. `relay::actor`) stay visible.
fn is_benign_shutdown_noise(meta: &tracing::Metadata<'_>) -> bool {
    *meta.level() == tracing::Level::ERROR && meta.target() == "iroh::socket::transports::relay"
}

/// What the bundle says it contains. Shown to whoever opens it, and the basis for what the
/// UI may promise.
const BUNDLE_README: &str = "\
Lightning diagnostics

This bundle contains:
- environment.json: the app version, the operating system and the processor type;
- settings.json: which settings are on or off, ports and limits. Names, folders, server
  addresses and credentials are not included, only whether they are set;
- state.json: counts of shares, transfers, devices and clipboard entries, the error
  codes of recent failed transfers, and whether the data folder is private to you;
- network.json: how Lightning reaches the internet: the proxy mode, where a system proxy
  comes from (a proxy on another computer is shown by its port only), whether a proxy app
  in TUN mode was found, and which routes were measured faster, by kind of service;
- logs/: the app's log files of the last days.

In the logs, device and file names, user names, folders and paths, network addresses,
links, IDs and keys have been replaced by placeholders such as <name>, <path>, <addr>,
<url> and <id>, and fields that hold them are shown as <redacted>. Error messages written
by other software can still say more than intended: look through the files before you
share them publicly.
";

/// How many of the newest log files go into the bundle.
const BUNDLE_LOG_FILES: usize = 7;

/// What the service knows that the bundle summarises (as counts) and must not leak (the
/// names in it are scrubbed from the logs).
#[derive(Debug, Default)]
pub(crate) struct DiagnosticFacts {
    /// This desktop's node id.
    pub(crate) node_id: Option<String>,
    pub(crate) schema_version: Option<u32>,
    pub(crate) startup_notices: Vec<crate::StartupNotice>,
    pub(crate) shares: Vec<lightning_proto::ShareRecord>,
    pub(crate) transfers: Vec<lightning_proto::TransferProgressEvent>,
    pub(crate) devices: Vec<lightning_proto::TrustedDevice>,
    pub(crate) clipboard: Vec<lightning_proto::ClipboardItem>,
    pub(crate) outbox: Vec<lightning_proto::OutboxItem>,
    /// People: their names and node ids are scrubbed from the logs like a device's.
    pub(crate) contacts: Vec<lightning_proto::Contact>,
    /// The network environment (`NetEnv::diagnostics`): proxies on other machines by port
    /// only, the TUN signals, the measured choices by kind of service.
    pub(crate) network: Option<serde_json::Value>,
}

/// Export a diagnostics bundle (.zip) for `config` and the logs in `data_dir`. See
/// `BUNDLE_README` for what is in it. Returns the size of the file.
pub fn export_diagnostic_bundle(
    data_dir: &Path,
    config: &AppConfig,
    dest_zip: &Path,
) -> anyhow::Result<u64> {
    write_bundle(data_dir, config, &DiagnosticFacts::default(), dest_zip)
}

pub(crate) fn write_bundle(
    data_dir: &Path,
    config: &AppConfig,
    facts: &DiagnosticFacts,
    dest_zip: &Path,
) -> anyhow::Result<u64> {
    if let Some(parent) = dest_zip.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let redactor = Redactor::new(known_values(data_dir, config, facts));

    let file = File::create(dest_zip)?;
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let add_json = |writer: &mut ZipWriter<File>, name: &str, value: serde_json::Value| {
        writer.start_file(name, opts)?;
        writer.write_all(serde_json::to_string_pretty(&value)?.as_bytes())?;
        anyhow::Ok(())
    };

    writer.start_file("README.txt", opts)?;
    writer.write_all(BUNDLE_README.as_bytes())?;
    add_json(
        &mut writer,
        "environment.json",
        serde_json::json!({
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "app_version": env!("CARGO_PKG_VERSION"),
        }),
    )?;
    add_json(&mut writer, "settings.json", settings_summary(config))?;
    add_json(&mut writer, "state.json", state_summary(facts))?;
    if let Some(network) = &facts.network {
        add_json(&mut writer, "network.json", network.clone())?;
    }

    for path in newest_log_files(&data_dir.join("logs")) {
        let Ok(log) = File::open(&path) else {
            continue;
        };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        writer.start_file(format!("logs/{name}"), opts)?;
        // Line by line: a day's file can be large, and a line that is not one of ours
        // (an old plain-text log, a cut line) is left out rather than guessed at.
        let mut left_out = 0usize;
        for line in BufReader::new(log).split(b'\n') {
            let line = line?;
            match redactor.log_line(&String::from_utf8_lossy(&line)) {
                Some(clean) => {
                    writer.write_all(clean.as_bytes())?;
                    writer.write_all(b"\n")?;
                }
                None => left_out += 1,
            }
        }
        if left_out > 0 {
            let note = serde_json::json!({
                "fields": { "message": "lines left out: not in the log format", "count": left_out },
            });
            writer.write_all(format!("{note}\n").as_bytes())?;
        }
    }

    let mut finished = writer.finish()?;
    finished.flush()?;
    Ok(std::fs::metadata(dest_zip)?.len())
}

/// The log files, newest first (by the date in the name).
fn newest_log_files(log_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(log_dir) else {
        return Vec::new();
    };
    let mut logs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.starts_with(LOG_FILE_PREFIX).then(|| (name, e.path()))
        })
        .collect();
    logs.sort();
    logs.into_iter()
        .rev()
        .take(BUNDLE_LOG_FILES)
        .map(|(_, path)| path)
        .collect()
}

/// Every setting that is a switch, a number or one of a few fixed words; for everything
/// else only whether it is set.
fn settings_summary(config: &AppConfig) -> serde_json::Value {
    let set = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
    let storage = &config.storage;
    let kind_word = |kind: crate::config::StorageKind| match kind {
        crate::config::StorageKind::Webdav => "webdav",
        crate::config::StorageKind::Openlist => "openlist",
    };
    serde_json::json!({
        "locale": fixed_word(&config.locale, &["auto", "zh-CN", "en-US"]),
        "theme": fixed_word(&config.theme, &["system", "light", "dark"]),
        "onboarding_completed": config.onboarding_completed,
        "native_vibrancy": config.native_vibrancy,
        "autostart": config.autostart,
        "device_name_set": !config.device_name.trim().is_empty(),
        "download_dir_absolute": config.download_dir.is_absolute(),
        "bridge": {
            "enabled": config.bridge.enabled,
            "port": config.bridge.port,
            "enable_mdns": config.bridge.enable_mdns,
            "enable_tls": config.bridge.enable_tls,
            "allow_insecure_http_bearer": config.bridge.allow_insecure_http_bearer,
        },
        "network": {
            "custom_relay_set": set(&config.network.custom_relay_url),
            "custom_relay_usable": config.network.relay_url().is_ok(),
            "lan_discovery": config.network.lan_discovery,
            "proxy": {
                "mode": config.network.proxy.mode,
                "manual_set": !config.network.proxy.manual_url.trim().is_empty(),
                "manual_kind": config.network.proxy.manual().ok().flatten().map(|m| m.scheme.kind()),
                "username_set": !config.network.proxy.username.trim().is_empty(),
                "relay": config.network.proxy.relay,
                "p2p_direct": config.network.proxy.p2p_direct,
                "no_proxy_entries": config.network.proxy.no_proxy.len(),
                "rules": config.network.proxy.rules.len(),
                "probe": config.network.proxy.probe,
                "cache_ttl_secs": config.network.proxy.cache_ttl_secs,
            },
        },
        "storage": {
            "configured": storage.is_configured(),
            "legacy_openlist_pending": config.legacy_openlist.is_some(),
            "backends": storage.backends.iter().map(|b| serde_json::json!({
                "kind": kind_word(b.kind),
                "is_default": storage.default == Some(b.id),
                "configured": b.is_configured(),
                "valid": b.issue().is_none(),
                "uses_https": b.endpoint_url.trim().starts_with("https://"),
                "site_address_set": set(&b.site_url),
                "proxy_set": set(&b.proxy_url),
                "allow_insecure_http": b.allow_insecure_http,
            })).collect::<Vec<_>>(),
        },
        "telemetry": {
            "enabled": config.telemetry.enabled,
            "server_set": set(&config.telemetry.endpoint_url),
            "do_not_track": crate::telemetry::is_do_not_track_env_set(),
        },
        "updater": {
            "auto_check_and_download": config.updater.auto_check_and_download,
            "custom_endpoint_set": set(&config.updater.custom_endpoint_url),
            "mirror_set": set(&config.updater.mirror_prefix),
            "proxy_set": set(&config.updater.proxy_url),
        },
        "clipboard": {
            "enabled": config.clipboard.enabled,
            "sync_with_trusted_devices": config.clipboard.sync_with_trusted_devices,
            "max_history": config.clipboard.max_history,
        },
    })
}

fn fixed_word(value: &str, allowed: &[&'static str]) -> &'static str {
    allowed
        .iter()
        .copied()
        .find(|w| *w == value)
        .unwrap_or("other")
}

/// Counts by kind; every key is a fixed enum name or an error code.
fn state_summary(facts: &DiagnosticFacts) -> serde_json::Value {
    fn tally<T, K: serde::Serialize>(
        items: &[T],
        key: impl Fn(&T) -> Option<K>,
    ) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for item in items {
            if let Some(k) = key(item) {
                let k = serde_json::to_value(k)
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_else(|| "other".into());
                *counts.entry(k).or_default() += 1;
            }
        }
        counts
    }
    let notices: Vec<_> = facts
        .startup_notices
        .iter()
        .filter_map(|n| serde_json::to_value(n).ok()?.get("kind").cloned())
        .collect();
    serde_json::json!({
        "schema_version": facts.schema_version,
        "startup_notices": notices,
        "shares": {
            "total": facts.shares.len(),
            "by_status": tally(&facts.shares, |s| Some(s.status)),
            "by_mode": tally(&facts.shares, |s| Some(s.mode)),
            "openlist_cleanup": tally(&facts.shares, |s| {
                s.cloud.as_ref()?.cleanup.as_ref().map(|c| c.state)
            }),
        },
        "transfers": {
            "recent": facts.transfers.len(),
            "by_state": tally(&facts.transfers, |t| Some(t.state)),
            "by_channel": tally(&facts.transfers, |t| Some(t.channel)),
            // Only codes this version knows; anything else counts as `internal`.
            "error_codes": tally(&facts.transfers, |t| {
                t.error_code.as_deref().map(|c| crate::ErrorCode::from_code(c).as_str())
            }),
        },
        "devices": {
            "total": facts.devices.len(),
            "by_platform": tally(&facts.devices, |d| Some(d.platform)),
            "auto_accept_files": facts.devices.iter().filter(|d| d.auto_accept_files).count(),
            "sync_clipboard": facts.devices.iter().filter(|d| d.sync_clipboard).count(),
        },
        "contacts": {
            "total": facts.contacts.len(),
            "by_state": tally(&facts.contacts, |c| Some(c.state)),
        },
        "clipboard_entries": facts.clipboard.len(),
        "outbox_items": facts.outbox.len(),
        // Whether the data directory is private to the user (the Windows ACL, SD-08).
        "data_dir_protection": crate::private_files::protection(),
    })
}

/// Everything known to be personal, to be replaced wherever it shows up in a log.
fn known_values(data_dir: &Path, config: &AppConfig, facts: &DiagnosticFacts) -> Vec<String> {
    let mut values = vec![
        config.device_name.clone(),
        gethostname::gethostname().to_string_lossy().into_owned(),
        config.download_dir.to_string_lossy().into_owned(),
        data_dir.to_string_lossy().into_owned(),
        config.network.proxy.username.clone(),
        config.device_id.to_string(),
        config.telemetry.install_id.to_string(),
    ];
    if let Some(dirs) = directories::BaseDirs::new() {
        values.push(dirs.home_dir().to_string_lossy().into_owned());
        if let Some(user) = dirs.home_dir().file_name() {
            values.push(user.to_string_lossy().into_owned());
        }
    }
    for var in ["USER", "USERNAME", "LOGNAME"] {
        values.extend(std::env::var(var).ok());
    }
    // What identifies the storage accounts. Their passwords are in the secret store, which a
    // log never sees.
    for backend in &config.storage.backends {
        values.extend([
            backend.label.clone(),
            backend.username.clone(),
            backend.base_dir.clone(),
        ]);
    }
    if let Some(legacy) = &config.legacy_openlist {
        values.extend([
            legacy.username.clone(),
            legacy.password.clone(),
            legacy.base_dir.clone(),
        ]);
    }
    // Hosts and whole addresses of the configured servers.
    let storage_addresses = config.storage.backends.iter().flat_map(|b| {
        [
            Some(b.endpoint_url.clone()),
            b.site_url.clone(),
            b.proxy_url.clone(),
        ]
    });
    let legacy_addresses = config.legacy_openlist.iter().flat_map(|l| {
        [
            Some(l.endpoint_url.clone()),
            l.public_base_url.clone(),
            l.proxy_url.clone(),
        ]
    });
    let addresses = storage_addresses.chain(legacy_addresses).chain([
        config.network.custom_relay_url.clone(),
        config.telemetry.endpoint_url.clone(),
        config.updater.custom_endpoint_url.clone(),
        config.updater.mirror_prefix.clone(),
        config.updater.proxy_url.clone(),
        Some(config.network.proxy.manual_url.clone()),
    ]);
    for address in addresses.flatten() {
        if let Some(host) = reqwest::Url::parse(address.trim())
            .ok()
            .and_then(|u| u.host_str().map(String::from))
        {
            values.push(host);
        }
        values.push(address);
    }
    let mut path_values = |path: &str| {
        values.push(path.to_owned());
        if let Some(name) = Path::new(path).file_name() {
            values.push(name.to_string_lossy().into_owned());
        }
    };
    for share in &facts.shares {
        path_values(&share.name);
        for source in &share.source_paths {
            path_values(source);
        }
        if let Some(remote) = &share.remote_path {
            path_values(remote);
        }
    }
    for transfer in &facts.transfers {
        path_values(&transfer.name);
        if let Some(local) = &transfer.local_path {
            path_values(&local.to_string_lossy());
        }
    }
    for item in &facts.outbox {
        path_values(&item.name);
        path_values(&item.path.to_string_lossy());
    }
    // Node ids in full and as iroh prints them short (the first ten hex digits).
    let node_ids = facts
        .devices
        .iter()
        .filter_map(|d| d.iroh_node_id.as_deref())
        .chain(facts.contacts.iter().map(|c| c.node_id.as_str()))
        .chain(facts.node_id.as_deref());
    for id in node_ids {
        values.push(id.to_owned());
        values.extend(id.get(..10).map(str::to_owned));
    }
    for device in &facts.devices {
        values.push(device.name.clone());
    }
    for contact in &facts.contacts {
        values.push(contact.name.clone());
        values.extend(contact.asserted_name.clone());
    }
    for item in &facts.clipboard {
        values.push(item.source_device_name.clone());
        values.extend(item.file_name.clone());
        // Short copied text could turn up in an error message; long text is not worth
        // searching for.
        if let Some(text) = item.text.as_deref().filter(|t| t.len() <= 256) {
            values.push(text.to_owned());
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightning_proto::{
        ClipboardItem, ClipboardKind, DevicePlatform, ShareControlScope, ShareMode, SharePolicy,
        ShareRecord, ShareStatus, TransferDirection, TransferProgressEvent, TrustedDevice,
    };

    /// Every personal value the bundle could leak, seeded into the settings, the state and
    /// the logs; none may appear anywhere in the bundle.
    #[test]
    fn the_bundle_contains_none_of_the_seeded_secrets_and_names() {
        let data = tempfile::tempdir().unwrap();
        let secrets = [
            "Alices-Workstation",
            "/home/alice-secret/Downloads/Lightning",
            "dav-user-7731",
            "hunter2-password",
            "nas.alice-private.example",
            "relay.alice-private.example",
            "telemetry.alice-private.example",
            "updates.alice-private.example",
            "Bobs-Phone-Name",
            "Quarterly Report Q3.pdf",
            "/home/alice-secret/Documents/taxes",
            "copied-clipboard-secret",
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "192.168.77.21",
            "fd12:3456:789a::42",
            "https://nas.alice-private.example/d/x?sign=SIGNATURE123",
            // This desktop's own node id.
            "4c1a7e93b2d05f68a9e1c3b7d2f40a6e8b5c9d1e3f7a2b4c6d8e0f1a3b5c7d9e",
            // Addresses that are in no setting, glued to labels as Debug output does.
            "10.20.30.40:4433",
            // A person in People, by the name the user gave and the one they gave themselves.
            "Carol-Contact-Name",
            "Caroline-Says-So",
        ];
        let mut config = AppConfig {
            device_name: secrets[0].into(),
            download_dir: secrets[1].into(),
            ..Default::default()
        };
        config
            .storage
            .backends
            .push(crate::config::StorageBackendConfig {
                id: uuid::Uuid::new_v4(),
                endpoint_url: format!("https://{}/dav", secrets[4]),
                username: secrets[2].into(),
                ..Default::default()
            });
        // A section 0.1.0 wrote that could not be moved yet still holds a password.
        config.legacy_openlist = Some(lightning_storage::OpenListConfig {
            endpoint_url: format!("https://{}/dav", secrets[4]),
            username: secrets[2].into(),
            password: secrets[3].into(),
            ..Default::default()
        });
        config.network.custom_relay_url = Some(format!("https://{}", secrets[5]));
        config.telemetry.endpoint_url = Some(format!("https://{}/c?key=K", secrets[6]));
        config.updater.custom_endpoint_url = Some(format!("https://{}/latest.json", secrets[7]));

        let now = chrono::Utc::now();
        let facts = DiagnosticFacts {
            node_id: Some(secrets[16].into()),
            schema_version: Some(1),
            devices: vec![TrustedDevice {
                id: uuid::Uuid::new_v4(),
                name: secrets[8].into(),
                platform: DevicePlatform::Android,
                iroh_node_id: Some(secrets[12].into()),
                bridge_token_hash: None,
                bridge_key_hex: None,
                auto_accept_files: true,
                sync_clipboard: false,
                last_seen_at: None,
                created_at: now,
            }],
            shares: vec![ShareRecord {
                id: uuid::Uuid::new_v4(),
                mode: ShareMode::P2pSeeding,
                control_scope: ShareControlScope::LightningEnforced,
                name: secrets[9].into(),
                source_paths: vec![format!("{}/{}", secrets[10], secrets[9])],
                total_bytes: 1,
                file_count: 1,
                policy: SharePolicy::default(),
                downloads: 0,
                status: ShareStatus::Active,
                share_uri: "lightning://v2/x".into(),
                blob_hash: None,
                remote_path: None,
                encryption: None,
                created_at: now,
                storage_id: None,
                cloud: None,
                origin: Default::default(),
                audience_node_id: None,
                skipped_entries: 0,
            }],
            transfers: vec![
                TransferProgressEvent::started(TransferDirection::Receive, secrets[9])
                    .failed("peer_unreachable", "x"),
                TransferProgressEvent::started(TransferDirection::Receive, "y")
                    .failed("free text that is no code", "x"),
            ],
            clipboard: vec![ClipboardItem {
                id: uuid::Uuid::new_v4(),
                kind: ClipboardKind::Text,
                content_hash: "h".into(),
                text: Some(secrets[11].into()),
                image_b64: None,
                file_name: None,
                size_bytes: 10,
                source_device_id: "d".into(),
                source_device_name: secrets[8].into(),
                pinned: false,
                created_at: now,
            }],
            contacts: vec![lightning_proto::Contact {
                id: uuid::Uuid::new_v4(),
                node_id: "b".repeat(64),
                name: secrets[18].into(),
                asserted_name: Some(secrets[19].into()),
                platform: DevicePlatform::MacOs,
                state: lightning_proto::ContactState::Accepted,
                origin: lightning_proto::ContactOrigin::Invite,
                auto_accept: false,
                created_at: now,
                last_transfer_at: None,
                last_seen_at: None,
            }],
            ..Default::default()
        };

        // A log as the app and iroh write it, with every secret in messages and fields,
        // plus a line that is not JSON.
        let logs = data.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let mut log = String::new();
        for secret in secrets {
            for line in [
                serde_json::json!({"timestamp": "2026-11-29T10:00:00Z", "level": "INFO",
                    "fields": {"message": format!("something about {secret} happened")},
                    "target": "lightning_core"}),
                serde_json::json!({"level": "WARN", "fields": {"message": "failed",
                    "err": format!("connect to {secret}: refused"), "node_id": secret,
                    "fullname": format!("{secret}._lightning._tcp.local.")},
                    "target": "iroh::socket"}),
                serde_json::json!({"level": "WARN", "fields": {
                    "message": format!("dial peer={secret}, state=Failed(Some(\"{secret}\"))"),
                    "err": format!("Error {{ addr:{secret} }}")},
                    "target": "iroh::socket"}),
            ] {
                log.push_str(&line.to_string());
                log.push('\n');
            }
            log.push_str(&format!("plain {secret} line\n"));
        }
        // iroh's short form of node ids: the first ten hex digits.
        for id in [secrets[12], secrets[16]] {
            log.push_str(
                &serde_json::json!({"level": "INFO", "fields": {
                    "message": format!("connection to PublicKey({}) closed", &id[..10])},
                    "target": "iroh::endpoint"})
                .to_string(),
            );
            log.push('\n');
        }
        std::fs::write(logs.join("lightning.log.2026-11-29"), log).unwrap();

        let dest = data.path().join("out/diag.zip");
        let size = write_bundle(data.path(), &config, &facts, &dest).unwrap();
        assert!(size > 0);

        let mut archive = zip::ZipArchive::new(File::open(&dest).unwrap()).unwrap();
        let mut names = Vec::new();
        let mut everything = String::new();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).unwrap();
            names.push(entry.name().unwrap().into_owned());
            std::io::Read::read_to_string(&mut entry, &mut everything).unwrap();
        }
        names.sort();
        // No database in it: not the peers' remembered addresses (`peer_addresses`), not
        // tickets, not the clipboard history.
        assert_eq!(
            names,
            [
                "README.txt",
                "environment.json",
                "logs/lightning.log.2026-11-29",
                "settings.json",
                "state.json"
            ]
        );
        let haystack = everything.to_lowercase();
        for secret in secrets {
            assert!(
                !haystack.contains(&secret.to_lowercase()),
                "{secret} leaked into the bundle"
            );
        }
        for id in [config.device_id, config.telemetry.install_id] {
            assert!(!haystack.contains(&id.to_string()));
        }
        assert!(!haystack.contains("alice"), "the user name leaked");
        assert!(!haystack.contains("signature123"));
        for id in [secrets[12], secrets[16]] {
            assert!(!haystack.contains(&id[..10]), "a short node id leaked");
        }
        // What helps is still there.
        assert!(everything.contains("something about <name> happened"));
        assert!(everything.contains("\"peer_unreachable\": 1"));
        assert!(everything.contains("\"internal\": 1"));
        assert!(everything.contains("\"android\": 1"));
        assert!(everything.contains("lines left out"));
    }
}
