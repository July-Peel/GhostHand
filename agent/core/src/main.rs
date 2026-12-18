//! GhostHand 2.0 Rust Core entrypoint (`ghosthand-core`).
//!
//! Preserves Go CLI compatibility:
//! - `ghosthand-core --check-core-update [platform]` -> prints `core-binary`
//! - `ghosthand-core [run|pair|connect] --server URL --key KEY [--config FILE] [--helper PATH] [--service]`

use std::env;
use std::process::ExitCode;
use std::sync::Arc;

use ghosthand_core::audio::CoreAudioRuntime;
use ghosthand_core::config::{parse_cli_args, CoreCommand};
use ghosthand_core::identity::{current_platform, read_machine_fingerprint};
use ghosthand_core::integrations::check_core_update_arg;
use ghosthand_core::platform::platform_supports_audio;
use ghosthand_core::tasks::TaskInventory;
use ghosthand_core::transport::{run_core_loop, CoreSessionContext};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = match parse_cli_args(&args) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    match cmd {
        CoreCommand::CheckCoreUpdate(platform_arg) => {
            match check_core_update_arg(platform_arg.as_deref()) {
                Ok(component) => {
                    println!("{component}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("{err}");
                    ExitCode::FAILURE
                }
            }
        }
        CoreCommand::InstallService(_cfg) => {
            eprintln!("error: --install is not yet supported by Rust Core; use the platform service installer script");
            ExitCode::FAILURE
        }
        CoreCommand::UninstallService => {
            eprintln!("error: --uninstall is not yet supported by Rust Core; use the platform service uninstaller");
            ExitCode::FAILURE
        }
        CoreCommand::Run(mut cfg) => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
                )
                .json()
                .init();

            match read_machine_fingerprint() {
                Ok(fp) => cfg.machine_id = fp,
                Err(err) => {
                    tracing::error!(error = %err, "failed to read machine fingerprint");
                    return ExitCode::FAILURE;
                }
            }

            let platform = current_platform();
            let audio = Arc::new(CoreAudioRuntime::open(
                platform.clone(),
                cfg.audio_root.clone(),
                platform_supports_audio(&platform),
            ));
            let ctx = Arc::new(CoreSessionContext {
                audio,
                tasks: Arc::new(TaskInventory::new()),
            });

            let (shutdown_tx, shutdown_rx) = watch::channel(false);

            // In `--service` mode (launched by Go or Rust Launcher), closing stdin signals graceful exit
            // and JSON lines carry Windows SCM `ServiceEvent` notifications (Stage 4 C02).
            if cfg.service_mode {
                let tx_stdin = shutdown_tx.clone();
                tokio::spawn(async move {
                    let stdin = tokio::io::stdin();
                    let mut lines = BufReader::new(stdin).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if let Ok(ev) = serde_json::from_str::<
                            ghosthand_core::platform::windows::LauncherServiceEvent,
                        >(&line)
                        {
                            tracing::info!(kind = %ev.kind, code = ev.code, "received launcher service event");
                        }
                    }
                    let _ = tx_stdin.send(true);
                });
            }

            let tx_ctrlc = shutdown_tx.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                let _ = tx_ctrlc.send(true);
            });

            run_core_loop(cfg, ctx, shutdown_rx).await;
            ExitCode::SUCCESS
        }
    }
}
