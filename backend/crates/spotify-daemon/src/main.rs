mod activation;
mod app;
mod ipc;
mod mock;

use anyhow::Result;
use clap::{Parser, Subcommand};
use spotify_core::protocol::{PROTOCOL_VERSION, SuspendingReason};
use spotify_providers::lan::HelperLanController;
use spotify_providers::vault::CredentialVault;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::watch;

#[derive(Debug, Parser)]
#[command(version, about = "Omarchy Spotify v2 daemon and isolated audio worker")]
struct Cli {
    /// Print notices for locally maintained third-party code.
    #[arg(long, global = true)]
    licenses: bool,
    /// Override Unix socket path (disables systemd socket activation).
    #[arg(long, global = true)]
    socket_path: Option<PathBuf>,
    /// Override durable XDG state directory.
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    /// Override disposable XDG cache directory.
    #[arg(long, global = true)]
    cache_dir: Option<PathBuf>,
    /// Override path to the LAN Connect/Sonos helper script.
    #[arg(long, global = true)]
    helper_path: Option<PathBuf>,
    /// Run with an in-memory mock Spotify provider for UI development and tests.
    #[arg(long, global = true)]
    mock: bool,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Internal isolated local audio worker child process.
    #[command(hide = true)]
    AudioWorker,
    /// Internal isolated Premium entitlement probe child process.
    #[command(hide = true)]
    AuthProbe,
    /// Validate configuration and print runtime metadata JSON (strictly read-only).
    Check,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    if cli.licenses {
        println!("{}", spotify_providers::LICENSE_NOTICE);
        return std::process::ExitCode::SUCCESS;
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        // Prevent RUST_LOG=trace from dumping Spotify login5 access tokens (H18).
        .filter_module("librespot_core::login5", log::LevelFilter::Warn)
        .filter_module("librespot_core::authentication", log::LevelFilter::Warn)
        .init();

    match run(cli).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("omarchy-spotify-backend failed: {err:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn wait_termination_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.action {
        Some(Action::AudioWorker) => {
            return spotify_providers::audio_engine::run_audio_worker().await;
        }
        Some(Action::AuthProbe) => {
            return spotify_providers::spotify::session::run_auth_probe().await;
        }
        Some(Action::Check) => {
            // Strictly read-only: never creates files or migrates state.
            let vault = resolve_vault(cli.state_dir, cli.cache_dir);
            let cfg = vault.load_config();
            let device_id = vault.peek_device_id().unwrap_or_default();
            println!(
                "{}",
                serde_json::json!({
                    "backend_version": env!("CARGO_PKG_VERSION"),
                    "protocol_version": PROTOCOL_VERSION,
                    "device_id": device_id,
                    "device_name": cfg.device_name,
                    "bitrate_kbps": cfg.bitrate_kbps,
                    "observation_mode": cfg.observation_mode,
                    "has_credentials": vault.inspect_has_credentials(),
                })
            );
            return Ok(());
        }
        None => {}
    }

    let bound = activation::acquire_listener(cli.socket_path)?;
    let _socket_guard = bound.guard;
    let bus = ipc::EventBus::new();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    if cli.mock {
        let handler: Arc<dyn ipc::Handler> = Arc::new(mock::MockController::new(bus.clone()));
        let mut ipc_task = tokio::spawn(ipc::serve(
            bound.listener,
            handler,
            bus.clone(),
            shutdown_rx.clone(),
        ));
        let mut ipc_finished = false;
        tokio::select! {
            _ = wait_termination_signal() => {
                bus.emit_suspending(SuspendingReason::Shutdown);
                let _ = shutdown_tx.send(true);
            }
            res = &mut ipc_task => {
                ipc_finished = true;
                res??;
            }
        }
        if !ipc_finished {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), ipc_task).await;
        }
        return Ok(());
    }

    let vault = resolve_vault(cli.state_dir, cli.cache_dir);
    let _ = vault.cleanup_abandoned_staging_dirs();
    let helper_path = cli.helper_path.unwrap_or_else(default_helper_path);
    let lan = HelperLanController::new(helper_path);

    let (controller, mpris_state_rx, mpris_actions_tx) =
        app::AppController::new(vault, lan, bus.clone(), shutdown_tx.clone())?;

    let mpris_shutdown = shutdown_rx.clone();
    let mpris_task = tokio::spawn(async move {
        if let Err(err) =
            spotify_providers::mpris::serve(mpris_state_rx, mpris_actions_tx, mpris_shutdown).await
        {
            log::warn!("MPRIS server unavailable (continuing without D-Bus MPRIS): {err}");
        }
    });

    let handler: Arc<dyn ipc::Handler> = Arc::new(Arc::clone(&controller));
    let mut ipc_task = tokio::spawn(ipc::serve(
        bound.listener,
        handler,
        bus.clone(),
        shutdown_rx.clone(),
    ));

    let mut wait_shutdown = shutdown_rx.clone();
    let mut ipc_finished = false;
    tokio::select! {
        _ = wait_termination_signal() => {
            bus.emit_suspending(SuspendingReason::Shutdown);
            let _ = shutdown_tx.send(true);
        }
        _ = wait_shutdown.changed() => {}
        res = &mut ipc_task => {
            ipc_finished = true;
            res??;
        }
    }

    let _ = shutdown_tx.send(true);
    if !ipc_finished {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), ipc_task).await;
    }
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), mpris_task).await;
    controller.shutdown().await;
    Ok(())
}

fn resolve_vault(state_dir: Option<PathBuf>, cache_dir: Option<PathBuf>) -> CredentialVault {
    let defaults = CredentialVault::default_paths();
    CredentialVault::new(
        state_dir.unwrap_or_else(|| defaults.state_dir().to_path_buf()),
        cache_dir.unwrap_or_else(|| defaults.cache_dir().to_path_buf()),
    )
}

fn default_helper_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let installed = home.join(".local/lib/omarchy-spotify/spotify-connect-device.py");
    if installed.is_file() {
        return installed;
    }
    home.join(
        ".config/omarchy/plugins/quickshell.spotify/packaging/helpers/spotify-connect-device.py",
    )
}
