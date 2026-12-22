//! Launcher version layout (`runtime/versions.json`) and trial/rollback state machine
//! compatible with Go `frontend/launcher/state/state.go` (Stage 4 C02: supports mixed Go/Rust
//! Launcher + Core combinations and safe rollback).

use std::fs;
use std::path::{Path, PathBuf};

use gh_protocol::is_valid_ulid;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::service_models::{DurableOpIntent, HealthConfirmSignal, VersionLifecycleState};

pub const BASE_VERSION: &str = "base";
pub const CORE_EXE_WINDOWS: &str = "ghosthand-core.exe";
pub const CORE_EXE_UNIX: &str = "ghosthand-core";
pub const HELPER_EXE_WINDOWS: &str = "GhostHand.Helper.exe";

#[derive(Debug, Error)]
pub enum LauncherStateError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid launcher version state")]
    InvalidState,
}

#[derive(Debug, Clone)]
pub struct LauncherLayout {
    pub root: PathBuf,
    pub bootstrap: PathBuf,
}

impl LauncherLayout {
    /// 按平台约定推导默认 Launcher 数据根目录（Windows 优先 `%ProgramData%\GhostHand`）。
    pub fn default_for_exe(exe_dir: PathBuf) -> Self {
        let root = std::env::var("GH_LAUNCHER_ROOT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                if cfg!(target_os = "windows") {
                    std::env::var("ProgramData")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .map(|pd| PathBuf::from(pd).join("GhostHand"))
                        .unwrap_or_else(|| exe_dir.clone())
                } else {
                    exe_dir.clone()
                }
            });
        Self {
            root,
            bootstrap: exe_dir,
        }
    }

    pub fn runtime_file(&self, name: &str) -> PathBuf {
        self.root.join("runtime").join(name)
    }

    pub fn version_dir(&self, version: &str) -> PathBuf {
        if version == BASE_VERSION {
            self.bootstrap.clone()
        } else {
            self.root.join("versions").join(version)
        }
    }

    pub fn core_binary_path(&self, version: &str) -> PathBuf {
        let name = if cfg!(target_os = "windows") {
            CORE_EXE_WINDOWS
        } else {
            CORE_EXE_UNIX
        };
        self.version_dir(version).join(name)
    }

    pub fn helper_binary_path(&self) -> PathBuf {
        self.bootstrap.join(HELPER_EXE_WINDOWS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateOutcome {
    pub id: String,
    pub success: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialState {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub candidate: String,
    #[serde(default)]
    pub rollback: bool,
    pub fallback: String,
    #[serde(default)]
    pub deadline: i64,
    pub failures: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionsState {
    pub active: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub previous: String,
    #[serde(default)]
    pub lifecycle_state: VersionLifecycleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<TrialState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outcomes: Vec<UpdateOutcome>,
}

impl Default for VersionsState {
    fn default() -> Self {
        Self {
            active: BASE_VERSION.to_owned(),
            previous: String::new(),
            lifecycle_state: VersionLifecycleState::Confirmed,
            trial: None,
            outcomes: Vec::new(),
        }
    }
}

impl VersionsState {
    pub fn validate(&self) -> Result<(), LauncherStateError> {
        let valid = |v: &str| v == BASE_VERSION || is_valid_ulid(v);
        if !valid(&self.active) {
            return Err(LauncherStateError::InvalidState);
        }
        if !self.previous.is_empty() && !valid(&self.previous) {
            return Err(LauncherStateError::InvalidState);
        }
        if let Some(ref trial) = self.trial {
            if !is_valid_ulid(&trial.id) || !valid(&trial.fallback)
                || (!trial.candidate.is_empty() && trial.candidate != self.active)
                || trial.fallback == self.active || trial.deadline < 0
            {
                return Err(LauncherStateError::InvalidState);
            }
        }
        Ok(())
    }

    pub fn record_outcome(&mut self, outcome: UpdateOutcome) {
        self.outcomes.push(outcome);
        if self.outcomes.len() > 32 {
            let drop_n = self.outcomes.len() - 32;
            self.outcomes.drain(..drop_n);
        }
    }

    /// 将健康运行且通过稳定观察期的试用版本正式确认为稳定活跃版本（清除 `trial` 字段并写入 `confirmed`）。
    pub fn confirm_trial(&mut self, active_version: &str, detail: &str) -> bool {
        let Some(trial) = self.trial.as_ref() else {
            return false;
        };
        if active_version != self.active || (trial.deadline > 0 && gh_protocol::now_unix_ms() >= trial.deadline) {
            return false;
        }
        let trial_id = trial.id.clone();
        self.trial = None;
        self.lifecycle_state = VersionLifecycleState::Confirmed;
        self.record_outcome(UpdateOutcome {
            id: trial_id,
            success: true,
            detail: detail.to_owned(),
        });
        true
    }

    /// Roll back an unstable trial version to its recorded `fallback` version.
    pub fn rollback_trial(&mut self, reason: &str) -> bool {
        let Some(trial) = self.trial.take() else {
            return false;
        };
        self.active = trial.fallback;
        self.lifecycle_state = VersionLifecycleState::RolledBack;
        self.record_outcome(UpdateOutcome {
            id: trial.id,
            success: false,
            detail: reason.to_owned(),
        });
        true
    }
}

/// 读取 Core 原子写入的健康确认信号文件 `runtime/health_confirm.json`。
pub fn read_health_confirm(layout: &LauncherLayout) -> Option<HealthConfirmSignal> {
    let path = layout.runtime_file("health_confirm.json");
    let bytes = fs::read(&path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 在启动新候选 Core 进程前清理上一次运行遗留的健康确认信号文件，杜绝旧进程代确认。
pub fn clear_health_confirm(layout: &LauncherLayout) {
    let path = layout.runtime_file("health_confirm.json");
    let _ = fs::remove_file(&path);
}

/// 读取 Core 在进程切换前落盘的 `runtime/op_intent.json`。
pub fn read_op_intent(layout: &LauncherLayout) -> Option<DurableOpIntent> {
    let path = layout.runtime_file("op_intent.json");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(error = %err, path = %path.display(), "failed to read op_intent.json");
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(intent) => Some(intent),
        Err(err) => {
            tracing::warn!(
                error = %err,
                path = %path.display(),
                "discarding corrupted op_intent.json"
            );
            let _ = fs::remove_file(&path);
            None
        }
    }
}

/// 清除已完成恢复的运维意图；损坏文件也一并移除，避免永久阻塞启动。
pub fn clear_op_intent(layout: &LauncherLayout) {
    let _ = fs::remove_file(layout.runtime_file("op_intent.json"));
}

/// 根据 Core 落盘意图推进 Launcher 生命周期并原子持久化；返回恢复的阶段。
pub fn recover_op_intent(
    layout: &LauncherLayout,
    state: &mut VersionsState,
) -> Result<Option<String>, LauncherStateError> {
    let Some(intent) = read_op_intent(layout) else {
        return Ok(None);
    };
    let stage = intent.stage.trim().to_ascii_lowercase();
    match stage.as_str() {
        "restarting" => {
            state.lifecycle_state = VersionLifecycleState::Restarting;
        }
        "staged" => {
            state.lifecycle_state = VersionLifecycleState::Staged;
        }
        "rollback_requested" => {
            state.lifecycle_state = VersionLifecycleState::RollbackRequested;
        }
        "uninstall_accepted" => {
            state.lifecycle_state = VersionLifecycleState::Unknown;
        }
        _ => {
            state.lifecycle_state = VersionLifecycleState::Unknown;
        }
    }
    write_versions(layout, state)?;
    Ok(Some(stage))
}

/// 在收到卸载 ACK 或重启恢复发现 `uninstall_accepted` 时删除 Windows Launcher 服务。
pub fn remove_windows_service() {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("sc.exe")
            .args(["stop", "GhostHandSvc"])
            .status();
        let _ = std::process::Command::new("sc.exe")
            .args(["delete", "GhostHandSvc"])
            .status();
    }
}

/// 校验健康确认信号是否严格匹配当前试用子进程 PID、活跃版本且所有就绪项均通过。
pub fn matches_trial_health_confirm(
    signal: &HealthConfirmSignal,
    expected_version: &str,
    expected_pid: u32,
) -> bool {
    signal.ws_welcomed
        && signal.storage_ok
        && signal.config_ok
        && signal.pid == expected_pid
        && signal.active_version == expected_version
}

pub fn read_versions(layout: &LauncherLayout) -> Result<VersionsState, LauncherStateError> {
    let path = layout.runtime_file("versions.json");
    match fs::read(&path) {
        Ok(bytes) => {
            let state: VersionsState = serde_json::from_slice(&bytes)?;
            state.validate()?;
            Ok(state)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(VersionsState::default()),
        Err(err) => Err(LauncherStateError::Io(err)),
    }
}

pub fn write_versions(layout: &LauncherLayout, state: &VersionsState) -> Result<(), LauncherStateError> {
    state.validate()?;
    let path = layout.runtime_file("versions.json");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(&path, &serde_json::to_vec_pretty(state)?)?;
    Ok(())
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), std::io::Error> {
    use std::io::Write;
    let tmp = path.with_extension(format!("json.{}.tmp", gh_protocol::new_id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    #[cfg(unix)]
    if let Some(parent) = path.parent() { fs::File::open(parent)?.sync_all()?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn reads_writes_and_rolls_back_trial_versions_atomically() {
        let dir = TempDir::new().unwrap();
        let layout = LauncherLayout {
            root: dir.path().to_path_buf(),
            bootstrap: dir.path().join("bin"),
        };
        let mut st = read_versions(&layout).unwrap();
        assert_eq!(st.active, BASE_VERSION);

        let trial_id = gh_protocol::new_id();
        st.active = trial_id.clone();
        st.trial = Some(TrialState {
            id: trial_id.clone(),
            candidate: trial_id.clone(),
            rollback: false,
            fallback: BASE_VERSION.into(),
            deadline: gh_protocol::now_unix_ms() + 60_000,
            failures: 2,
        });
        write_versions(&layout, &st).unwrap();

        let mut loaded = read_versions(&layout).unwrap();
        assert_eq!(loaded.active, trial_id);
        assert!(loaded.rollback_trial("exceeded crash threshold"));
        assert_eq!(loaded.active, BASE_VERSION);
        assert_eq!(loaded.outcomes.len(), 1);
    }

    /// 校验损坏的 `versions.json` 返回错误且绝不被静默覆盖，便于现场排障与安全降级启动。
    #[test]
    fn corrupted_versions_json_is_preserved_and_reported() {
        let dir = TempDir::new().unwrap();
        let layout = LauncherLayout {
            root: dir.path().to_path_buf(),
            bootstrap: dir.path().join("bin"),
        };
        let path = layout.runtime_file("versions.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let corrupt = b"{ broken json !!!";
        fs::write(&path, corrupt).unwrap();

        assert!(read_versions(&layout).is_err());
        assert_eq!(fs::read(&path).unwrap(), corrupt);
    }

    /// 验证试用版本在收到匹配 PID 与版本的健康信号后转为 `confirmed` 且清除 `trial`，重启后保持活跃；错 PID 信号被拒绝。
    #[test]
    fn trial_health_confirmation_transitions_to_confirmed_and_rejects_stale_pid() {
        let dir = TempDir::new().unwrap();
        let layout = LauncherLayout {
            root: dir.path().to_path_buf(),
            bootstrap: dir.path().join("bin"),
        };
        let trial_id = gh_protocol::new_id();
        let mut st = VersionsState {
            active: trial_id.clone(),
            previous: BASE_VERSION.into(),
            lifecycle_state: VersionLifecycleState::TrialRunning,
            trial: Some(TrialState {
                id: trial_id.clone(),
                candidate: trial_id.clone(),
                rollback: false,
                fallback: BASE_VERSION.into(),
                deadline: gh_protocol::now_unix_ms() + 180_000,
                failures: 0,
            }),
            outcomes: Vec::new(),
        };
        write_versions(&layout, &st).unwrap();

        // 模拟旧进程 PID 信号不应通过校验。
        let stale = HealthConfirmSignal {
            active_version: trial_id.clone(),
            core_version: "2.0.0".into(),
            core_sha256: "abc".into(),
            pid: 1111,
            confirmed_at: gh_protocol::now_unix_ms(),
            ws_welcomed: true,
            storage_ok: true,
            config_ok: true,
        };
        assert!(!matches_trial_health_confirm(&stale, &trial_id, 2222));

        // 写入匹配当前子进程 PID 的健康确认信号并执行确认。
        let valid = HealthConfirmSignal {
            pid: 2222,
            ..stale
        };
        let sig_path = layout.runtime_file("health_confirm.json");
        fs::write(&sig_path, serde_json::to_vec(&valid).unwrap()).unwrap();
        let loaded_sig = read_health_confirm(&layout).expect("health signal readable");
        assert!(matches_trial_health_confirm(&loaded_sig, &trial_id, 2222));

        assert!(st.confirm_trial(&trial_id, "stage=confirmed: verified after stability window"));
        assert_eq!(st.trial, None);
        assert_eq!(st.lifecycle_state, VersionLifecycleState::Confirmed);
        write_versions(&layout, &st).unwrap();

        // 重启后重新加载状态，确认仍保持新版本且不再处于试用期。
        let reloaded = read_versions(&layout).unwrap();
        assert_eq!(reloaded.active, trial_id);
        assert_eq!(reloaded.trial, None);
        assert_eq!(reloaded.lifecycle_state, VersionLifecycleState::Confirmed);
        assert_eq!(reloaded.outcomes.last().map(|o| o.success), Some(true));
    }
}
