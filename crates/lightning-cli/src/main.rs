mod args;
mod commands;

use anyhow::Result;
use args::Cli;
use clap::Parser;
use commands::Needs;
use lightning_core::{
    init_console_logging, init_logging_with, AppConfig, LightningService, LocalView, LogOptions,
};
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            if let Some(hint) = commands::explain(&err) {
                eprintln!("{hint}");
            }
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let data_dir = cli.data_dir.unwrap_or_else(AppConfig::default_data_dir);
    // Results on stdout, logs on stderr: warnings only unless asked for more.
    let console = Some(match cli.verbose {
        0 => tracing::Level::WARN,
        1 => tracing::Level::INFO,
        _ => tracing::Level::DEBUG,
    });
    let mut stdout = std::io::stdout().lock();

    match commands::needs(&cli.command) {
        Needs::View => {
            // Nothing is written to a data directory that may belong to a running app.
            init_console_logging(console);
            let view = LocalView::open(&data_dir)?;
            commands::run_view(&view, cli.command, &mut stdout)
        }
        Needs::Service(options) => {
            let _log_guard = init_logging_with(&data_dir.join("logs"), LogOptions { console })?;
            let svc = LightningService::start_configured(data_dir, options).await?;
            let mut stdin = std::io::stdin().lock();
            let hangup = !matches!(cli.command, args::Command::Daemon { .. });
            let result = commands::run_service(
                &svc,
                cli.command,
                &mut stdout,
                &mut stdin,
                shutdown_signal(hangup),
            )
            .await;
            svc.shutdown().await;
            result
        }
    }
}

/// Ctrl+C, or (on Unix) the SIGTERM a service manager or logout sends. With `hangup`, also
/// the SIGHUP of a closed terminal window, which would otherwise end `send` without
/// revoking its share. The daemon leaves SIGHUP alone, so `nohup lightning daemon` works.
async fn shutdown_signal(hangup: bool) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let hangup = async {
            match hangup.then(|| signal(SignalKind::hangup())) {
                Some(Ok(mut hangup)) => {
                    hangup.recv().await;
                }
                _ => std::future::pending().await,
            }
        };
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                    () = hangup => {}
                }
            }
            Err(_) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    () = hangup => {}
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = hangup;
        let _ = tokio::signal::ctrl_c().await;
    }
}
