use crate::config::AppConfig;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{
    filter::filter_fn, fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// Initialize dual console + daily rolling JSON file logging.
/// Keep the returned `WorkerGuard` alive until application shutdown.
pub fn init_logging(log_dir: &Path) -> anyhow::Result<WorkerGuard> {
    std::fs::create_dir_all(log_dir)?;
    let file_appender = tracing_appender::rolling::daily(log_dir, "lightning.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new("info,lightning_core=debug,lightning_net=debug,lightning_bridge=debug")
    });

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(filter_fn(|meta| !is_benign_shutdown_noise(meta)))
        .with(fmt::layer().with_target(false))
        .with(fmt::layer().json().with_writer(non_blocking))
        .try_init();

    Ok(guard)
}

/// iroh 1.5 logs `ERROR relay_recv_channel closed` from this exact module when the endpoint
/// closes and the relay actor exits before the QUIC socket's final poll. It is a benign
/// shutdown race inside iroh. This is the only `error!` in that module; its `warn!`s and
/// submodules (e.g. `relay::actor`) stay visible.
fn is_benign_shutdown_noise(meta: &tracing::Metadata<'_>) -> bool {
    *meta.level() == tracing::Level::ERROR && meta.target() == "iroh::socket::transports::relay"
}

/// Export a redacted diagnostic bundle (.zip) containing sanitized config, environment summary,
/// and recent rolling log files (up to 7 newest files).
pub fn export_diagnostic_bundle(
    data_dir: &Path,
    config: &AppConfig,
    dest_zip: &Path,
) -> anyhow::Result<u64> {
    if let Some(parent) = dest_zip.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let file = File::create(dest_zip)?;
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    // 1. Redacted configuration
    let safe_cfg = toml::to_string_pretty(&config.sanitized_for_diagnostics())?;
    writer.start_file("config.sanitized.toml", opts)?;
    writer.write_all(safe_cfg.as_bytes())?;

    // 2. Environment summary
    let env_summary = serde_json::json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "app_version": env!("CARGO_PKG_VERSION"),
        "telemetry_enabled": config.telemetry.enabled,
    });
    writer.start_file("environment.json", opts)?;
    writer.write_all(serde_json::to_string_pretty(&env_summary)?.as_bytes())?;

    // 3. Recent rolling logs (up to 7 newest)
    let log_dir = data_dir.join("logs");
    if log_dir.exists() {
        let mut logs: Vec<_> = std::fs::read_dir(&log_dir)?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file())
            .collect();
        logs.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
        for entry in logs.into_iter().rev().take(7) {
            if let Ok(content) = std::fs::read(entry.path()) {
                let name = entry.file_name().to_string_lossy().to_string();
                writer.start_file(format!("logs/{name}"), opts)?;
                writer.write_all(&content)?;
            }
        }
    }

    let mut finished = writer.finish()?;
    finished.flush()?;
    Ok(std::fs::metadata(dest_zip)?.len())
}
