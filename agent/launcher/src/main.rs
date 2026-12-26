//! GhostHand 2.0 Rust Launcher entrypoint (`ghosthand-launcher`).

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use ghosthand_launcher::service::LauncherLayout;
use ghosthand_launcher::supervisor::{run_supervisor, SupervisorConfig};
use tokio::sync::{mpsc, watch};
use tracing_subscriber::EnvFilter;

#[cfg(windows)]
mod windows_service;

fn main() -> ExitCode {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let layout = LauncherLayout::default_for_exe(exe_dir);
    let raw_args: Vec<String> = env::args().skip(1).collect();

    if let Some(sub) = raw_args.first().map(String::as_str) {
        if sub == "install" || sub == "uninstall" {
            return handle_service_cli(sub, &layout);
        }
    }

    let cfg = SupervisorConfig {
        layout,
        core_args: raw_args,
    };

    // Windows 服务模式下必须在创建任何异步运行时或后台线程前立即调用 StartServiceCtrlDispatcherW，
    // 否则易触发 SCM 30 秒连接超时（错误 1053 / 事件 7009）。
    #[cfg(windows)]
    match windows_service::dispatch(&cfg) {
        Ok(true) => return ExitCode::SUCCESS,
        Ok(false) => {} // Started interactively.
        Err(e) => {
            eprintln!("GhostHandSvc dispatcher failed: {e}");
            return ExitCode::FAILURE;
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .json()
        .init();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("failed to build tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    runtime.block_on(async move {
        let (events_tx, events_rx) = mpsc::channel(64);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = events_tx
                .send(ghosthand_launcher::events::ServiceEvent {
                    kind: "service_stop".into(),
                    code: 0,
                })
                .await;
            let _ = shutdown_tx.send(true);
        });

        run_supervisor(cfg, events_rx, shutdown_rx).await;
    });
    ExitCode::SUCCESS
}

/// 处理 `ghosthand-launcher install` / `uninstall` 服务管理子命令（Windows 使用 `sc.exe` 管理 `GhostHandSvc`）。
fn handle_service_cli(action: &str, layout: &LauncherLayout) -> ExitCode {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        if action == "install" {
            let exe = match env::current_exe() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("locate launcher exe: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let _ = std::fs::create_dir_all(layout.root.join("runtime"));
            let _ = std::fs::create_dir_all(layout.root.join("versions"));
            let bin_path = format!("\"{}\"", exe.display());
            let create = Command::new("sc.exe")
                .args([
                    "create",
                    "GhostHandSvc",
                    "binPath=",
                    &bin_path,
                    "start=",
                    "delayed-auto",
                    "DisplayName=",
                    "GhostHand Agent Service",
                ])
                .status();
            if !create.is_ok_and(|s| s.success()) {
                eprintln!("failed to create GhostHandSvc");
                return ExitCode::FAILURE;
            }
            let start = Command::new("sc.exe")
                .args(["start", "GhostHandSvc"])
                .status();
            if start.is_ok_and(|s| s.success()) {
                println!("GhostHandSvc installed and started.");
                return ExitCode::SUCCESS;
            }
            eprintln!("failed to install or start GhostHandSvc via sc.exe (Administrator required)");
            return ExitCode::FAILURE;
        }
        let _ = Command::new("sc.exe")
            .args(["stop", "GhostHandSvc"])
            .status();
        let del = Command::new("sc.exe")
            .args(["delete", "GhostHandSvc"])
            .status();
        if del.is_ok_and(|s| s.success()) {
            windows_service::remove_config(layout);
            println!("GhostHandSvc uninstalled.");
            ExitCode::SUCCESS
        } else {
            eprintln!("failed to delete GhostHandSvc via sc.exe");
            ExitCode::FAILURE
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (action, layout);
        eprintln!("ghosthand-launcher install/uninstall is only supported on Windows; use ghosthand-core --install on Linux");
        ExitCode::FAILURE
    }
}
