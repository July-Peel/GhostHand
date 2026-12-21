//! Child process supervisor launching `ghosthand-core run ... --helper ... --service` with
//! stdin `ServiceEvent` forwarding, exponential restart backoff (1s..15s), and graceful shutdown
//! matching Go `frontend/launcher/cmd/launcher/supervisor_windows.go` (Stage 4 C02).

use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use crate::events::ServiceEvent;
use crate::service::{
    clear_health_confirm, clear_op_intent, matches_trial_health_confirm, read_health_confirm,
    read_versions, recover_op_intent, write_versions, LauncherLayout,
};
use crate::service_models::VersionLifecycleState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildOutcome {
    Exited,
    Stopped,
}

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
        // 严格区分首次不存在与状态文件损坏：损坏时绝不静默覆盖 `versions.json`，仅安全以 `base` 只读降级启动。
        let (mut versions, state_corrupted) = match read_versions(&cfg.layout) {
            Ok(v) => (v, false),
            Err(err) => {
                tracing::error!(
                    error = %err,
                    "versions.json is corrupted or unreadable; falling back to base version without overwriting state file"
                );
                (crate::service::VersionsState::default(), true)
            }
        };
        if !state_corrupted {
            // Only clear the durable intent after the recovered lifecycle has
            // been written back successfully; otherwise it must survive a
            // crash/restart and be retried on the next supervisor loop.
            let pending_stage = match recover_op_intent(&cfg.layout, &mut versions) {
                Ok(stage) => stage,
                Err(err) => {
                    tracing::error!(
                        error = %err,
                        "failed to recover op_intent.json; retaining intent for retry"
                    );
                    None
                }
            };
            if pending_stage.as_deref() == Some("uninstall_accepted") {
                tracing::warn!("launcher recovered uninstall_accepted intent; stopping supervisor");
                clear_op_intent(&cfg.layout);
                crate::service::remove_windows_service();
                break;
            }
            if pending_stage.as_deref() == Some("rollback_requested") {
                tracing::warn!(
                    "launcher recovered rollback_requested intent; starting the selected version for health confirmation"
                );
            }
            if pending_stage.is_some() {
                // 意图已转写到 versions.json 生命周期，避免后续普通重启重复恢复。
                clear_op_intent(&cfg.layout);
            }
            let now = gh_protocol::now_unix_ms();
            if versions
                .trial
                .as_ref()
                .is_some_and(|t| t.deadline > 0 && now > t.deadline)
            {
                versions.rollback_trial("stage=rolled_back: trial version confirmation deadline expired");
                if let Err(err) = write_versions(&cfg.layout, &versions) {
                    tracing::error!(error = %err, "failed to persist expired trial rollback");
                }
            } else if versions.trial.is_some() {
                // 启动候选版本前清理旧健康确认文件，并标记进入 trial_running 阶段。
                clear_health_confirm(&cfg.layout);
                versions.lifecycle_state = VersionLifecycleState::TrialRunning;
                if let Err(err) = write_versions(&cfg.layout, &versions) {
                    tracing::error!(error = %err, "failed to persist trial_running state");
                }
            }
        }
        let is_trial = !state_corrupted && versions.trial.is_some();
        let started = Instant::now();
        let res = run_single_child(
            &cfg,
            &versions.active,
            is_trial,
            &mut events_rx,
            shutdown_rx.clone(),
        )
        .await;
        if *shutdown_rx.borrow() {
            break;
        }

        match res {
            Ok(ChildOutcome::Stopped) => break,
            Ok(ChildOutcome::Exited) => {
                delay = Duration::from_secs(1);
                continue;
            }
            Err(err) => {
                tracing::warn!(active = %versions.active, error = %err, "core child exited unexpectedly");
                if started.elapsed() >= Duration::from_secs(60) {
                    delay = Duration::from_secs(1);
                } else if !state_corrupted {
                    if let Some(ref mut trial) = versions.trial {
                        trial.failures = trial.failures.saturating_add(1);
                        if trial.failures >= 3 {
                            versions.rollback_trial("trial core crashed 3 times within 60s");
                        }
                        if let Err(werr) = write_versions(&cfg.layout, &versions) {
                            tracing::error!(error = %werr, "failed to persist trial failure count");
                        }
                    }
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

/// 读取试用版本健康确认稳定观察期时长（默认 15 秒，可通过 `GH_TRIAL_CONFIRM_SECS` 配置）。
fn trial_confirm_window() -> Duration {
    let secs = std::env::var("GH_TRIAL_CONFIRM_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(15)
        .clamp(1, 300);
    Duration::from_secs(secs)
}

async fn run_single_child(
    cfg: &SupervisorConfig,
    active_version: &str,
    is_trial: bool,
    events_rx: &mut mpsc::Receiver<ServiceEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<ChildOutcome, String> {
    let exe = cfg.layout.core_binary_path(active_version);
    let mut cmd = Command::new(&exe);
    cmd.arg("run");
    cmd.args(&cfg.core_args);
    if cfg!(target_os = "windows") {
        cmd.arg("--helper").arg(cfg.layout.helper_binary_path());
    }
    cmd.arg("--service");
    cmd.env("GH_ACTIVE_VERSION", active_version);
    cmd.env("GH_LAUNCHER_ROOT", &cfg.layout.root);
    cmd.current_dir(&cfg.layout.bootstrap);
    cmd.stdin(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", exe.display()))?;
    let child_pid = child.id().unwrap_or(0);
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "child stdin pipe unavailable".to_owned())?;

    let spawned_at = Instant::now();
    let confirm_window = trial_confirm_window();
    let mut trial_pending = is_trial;
    let mut confirm_tick = tokio::time::interval(Duration::from_secs(2));
    confirm_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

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
                    return Ok(ChildOutcome::Stopped);
                }
            }
            status = child.wait() => {
                return match status {
                    Ok(st) if st.success() => Ok(ChildOutcome::Exited),
                    Ok(st) => Err(format!("child exited with status {st}")),
                    Err(e) => Err(format!("child wait failed: {e}")),
                };
            }
            _ = confirm_tick.tick(), if trial_pending => {
                if spawned_at.elapsed() >= confirm_window && child_pid != 0 {
                    if let Some(sig) = read_health_confirm(&cfg.layout) {
                        if matches_trial_health_confirm(&sig, active_version, child_pid) {
                            match read_versions(&cfg.layout) {
                                Ok(mut latest) => {
                                    if latest.confirm_trial(
                                        active_version,
                                        "stage=confirmed: core health signal verified after stability window",
                                    ) {
                                        if let Err(err) = write_versions(&cfg.layout, &latest) {
                                            tracing::error!(error = %err, "failed to persist confirmed trial state");
                                        } else {
                                            tracing::info!(version = %active_version, pid = child_pid, "trial version confirmed");
                                            trial_pending = false;
                                        }
                                    } else {
                                        trial_pending = false;
                                    }
                                }
                                Err(err) => {
                                    tracing::error!(error = %err, "failed to read versions.json during trial confirm");
                                }
                            }
                        }
                    }
                }
            }
            maybe_ev = events_rx.recv() => {
                if let Some(ev) = maybe_ev {
                    if ev.kind == "service_stop" {
                        drop(stdin);
                        let wait_res = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
                        if wait_res.is_err() {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                        }
                        return Ok(ChildOutcome::Stopped);
                    }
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
