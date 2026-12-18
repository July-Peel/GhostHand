//! GhostHand 2.0 Rust Launcher entrypoint (`ghosthand-launcher`).

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use ghosthand_launcher::service::LauncherLayout;
use ghosthand_launcher::supervisor::{run_supervisor, SupervisorConfig};
use tokio::sync::{mpsc, watch};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .json()
        .init();

    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let root = env::var("GH_LAUNCHER_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| exe_dir.clone());
    let core_args: Vec<String> = env::args().skip(1).collect();

    let cfg = SupervisorConfig {
        layout: LauncherLayout {
            root,
            bootstrap: exe_dir,
        },
        core_args,
    };

    let (_events_tx, events_rx) = mpsc::channel(64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = shutdown_tx.send(true);
    });

    run_supervisor(cfg, events_rx, shutdown_rx).await;
    ExitCode::SUCCESS
}
