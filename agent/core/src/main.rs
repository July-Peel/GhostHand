//! GhostHand 2.0 Rust Core entrypoint (`ghosthand-core`).
//!
//! Preserves Go CLI compatibility:
//! - `ghosthand-core --check-core-update [platform]` -> prints `core-binary`
//! - `ghosthand-core [run|pair|connect] --server URL --key KEY [--config FILE] [--helper PATH] [--service]`

use std::env;
use std::io::BufRead;
use std::process::ExitCode;
use std::sync::Arc;

use ghosthand_core::audio::CoreAudioRuntime;
use ghosthand_core::config::{parse_cli_args, CoreCommand};
use ghosthand_core::identity::{current_platform, read_machine_fingerprint};
use ghosthand_core::integrations::check_core_update_arg;
use ghosthand_core::platform::platform_supports_audio;
use ghosthand_core::tasks::TaskInventory;
use ghosthand_core::transport::{run_core_loop, CoreSessionContext};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    ghosthand_core::tasks::start_runtime_clock();
    let args: Vec<String> = env::args().skip(1).collect();
    if ghosthand_core::integrations::is_native_messaging_host_args(&args) {
        return match ghosthand_core::integrations::run_native_messaging_host().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        };
    }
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
        CoreCommand::PrepareAndroidHelper => {
            match ghosthand_core::platform::android::run_android_helper_setup(false) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        CoreCommand::EnableAndroidAccessibility => {
            match ghosthand_core::platform::android::run_android_helper_setup(true) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        CoreCommand::InstallService(cfg) => {
            match ghosthand_core::platform::linux::install_linux_service(&cfg) {
                Ok(()) => {
                    println!("GhostHand Linux service installed and started.");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        CoreCommand::UninstallService => {
            match ghosthand_core::platform::linux::uninstall_linux_service() {
                Ok(()) => {
                    println!("GhostHand Linux service uninstalled.");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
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
                native_helper: Arc::new(ghosthand_core::ipc::NativeHelperBridge::new(&platform)),
            });

            let (shutdown_tx, shutdown_rx) = watch::channel(false);

            // 启动与当前平台匹配的原生 Helper/APK 生产 IPC 服务（Windows 自动监管拉起 GhostHand.Helper.exe）。
            let _native_ipc_handle = ghosthand_core::ipc::spawn_native_ipc_server_with_helper(
                platform.clone(),
                cfg.helper_path.clone(),
                Arc::clone(&ctx.native_helper),
                shutdown_rx.clone(),
            );

            // Windows 平台同时启动 Chrome/Edge Native Messaging 桥接管道服务端（\\.\pipe\GhostHandChromeBridge）。
            let _browser_bridge_handle = if platform == gh_protocol::Platform::Windows {
                ghosthand_core::integrations::spawn_windows_browser_bridge(
                    Arc::clone(&ctx.native_helper),
                    shutdown_rx.clone(),
                )
            } else {
                None
            };

            // Launcher keeps stdin open until Core exits on update/restart. Tokio
            // waits for blocking stdin reads at shutdown, so use a detached OS
            // thread. EOF still requests graceful shutdown on service stop.
            if cfg.service_mode && platform == gh_protocol::Platform::Windows {
                let tx_stdin = shutdown_tx.clone();
                let helper_bridge = Arc::clone(&ctx.native_helper);
                if let Err(err) = std::thread::Builder::new()
                    .name("launcher-events".into())
                    .spawn(move || {
                        use ghosthand_core::platform::windows::LauncherServiceEvent;
                        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                            if let Ok(ev) = serde_json::from_str::<LauncherServiceEvent>(&line) {
                                tracing::info!(kind = %ev.kind, code = ev.code, "received launcher service event");
                                helper_bridge.on_service_event(&ev);
                            }
                        }
                        let _ = tx_stdin.send(true);
                    })
                {
                    tracing::error!(error = %err, "failed to start launcher event reader");
                    return ExitCode::FAILURE;
                }
            }

            let tx_ctrlc = shutdown_tx.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                let _ = tx_ctrlc.send(true);
            });

            // Handle SIGHUP (sent by Android `action.sh` to restart Core with exit 0)
            // and SIGTERM (sent by `service.sh` / systemd / OTA updater) gracefully.
            #[cfg(unix)]
            {
                let tx_sig = shutdown_tx.clone();
                tokio::spawn(async move {
                    let mut sighup =
                        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
                    let mut sigterm =
                        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                            .ok();
                    tokio::select! {
                        _ = async {
                            if let Some(ref mut s) = sighup {
                                let _ = s.recv().await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {
                            tracing::info!("received SIGHUP; shutting down gracefully for restart");
                        }
                        _ = async {
                            if let Some(ref mut s) = sigterm {
                                let _ = s.recv().await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {
                            tracing::info!("received SIGTERM; shutting down gracefully");
                        }
                    }
                    let _ = tx_sig.send(true);
                });
            }

            run_core_loop(cfg, ctx, shutdown_rx).await;
            ExitCode::SUCCESS
        }
    }
}
