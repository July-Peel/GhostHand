//! Child process supervisor launching `ghosthand-core run ... --helper ... --service` with
//! stdin `ServiceEvent` forwarding, exponential restart backoff (1s..15s), and graceful shutdown
//! matching Go `frontend/launcher/cmd/launcher/supervisor_windows.go` (Stage 4 C02).

use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use crate::events::ServiceEvent;
use crate::service::{read_versions, write_versions, LauncherLayout};

#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub layout: LauncherLayout,
    pub core_args: Vec<String>,
}

/// Supervise the active `ghosthand-core` binary across restarts and automatic trial rollback.
pub async fn run_supervisor(
    cfg: SupervisorConfig,
    mut events_rx: mpsc::Receiver<ServiceEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut delay = Duration::from_secs(1);

    while !*shutdown_rx.borrow() {
        let mut versions = read_versions(&cfg.layout).unwrap_or_default();
        let started = Instant::now();
        let res = run_single_child(&cfg, &versions.active, &mut events_rx, shutdown_rx.clone()).await;

        if *shutdown_rx.borrow() {
            break;
        }

        match res {
            Ok(()) => {
                delay = Duration::from_secs(1);
                continue;
            }
            Err(err) => {
                tracing::warn!(active = %versions.active, error = %err, "core child exited unexpectedly");
                if started.elapsed() >= Duration::from_secs(60) {
                    delay = Duration::from_secs(1);
                } else if let Some(ref mut trial) = versions.trial {
                    trial.failures = trial.failures.saturating_add(1);
                    if trial.failures >= 3 {
                        versions.rollback_trial("trial core crashed 3 times within 60s");
                    }
                    let _ = write_versions(&cfg.layout, &versions);
                }
            }
        }

        tokio::select! {
            _ = shutdown_rx.changed() => break,
            _ = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(Duration::from_secs(15));
    }
}

async fn run_single_child(
    cfg: &SupervisorConfig,
    active_version: &str,
    events_rx: &mut mpsc::Receiver<ServiceEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let exe = cfg.layout.core_binary_path(active_version);
    let mut cmd = Command::new(&exe);
    cmd.arg("run");
    cmd.args(&cfg.core_args);
    if cfg!(target_os = "windows") {
        cmd.arg("--helper").arg(cfg.layout.helper_binary_path());
    }
    cmd.arg("--service");
    cmd.current_dir(&cfg.layout.bootstrap);
    cmd.stdin(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", exe.display()))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "child stdin pipe unavailable".to_owned())?;

    loop {
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    // Close stdin first to signal graceful exit, wait up to 5s, then kill.
                    drop(stdin);
                    let wait_res = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
                    if wait_res.is_err() {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                    }
                    return Ok(());
                }
            }
            status = child.wait() => {
                return match status {
                    Ok(st) if st.success() => Ok(()),
                    Ok(st) => Err(format!("child exited with status {st}")),
                    Err(e) => Err(format!("child wait failed: {e}")),
                };
            }
            maybe_ev = events_rx.recv() => {
                if let Some(ev) = maybe_ev {
                    if let Ok(line) = ev.encode_json_line() {
                        if stdin.write_all(line.as_bytes()).await.is_err() {
                            break;
                        }
                        let _ = stdin.flush().await;
                    }
                }
            }
        }
    }
    Err("stdin pipe to core closed".into())
}
