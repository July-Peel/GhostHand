//! Launcher version layout (`runtime/versions.json`) and trial/rollback state machine
//! compatible with Go `frontend/launcher/state/state.go` (Stage 4 C02: supports mixed Go/Rust
//! Launcher + Core combinations and safe rollback).

use std::fs;
use std::path::{Path, PathBuf};

use gh_protocol::is_valid_ulid;
use serde::{Deserialize, Serialize};
use thiserror::Error;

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
    pub failures: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionsState {
    pub active: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub previous: String,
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
            if !is_valid_ulid(&trial.id) || !valid(&trial.fallback) {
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

    /// Roll back an unstable trial version to its recorded `fallback` version.
    pub fn rollback_trial(&mut self, reason: &str) -> bool {
        let Some(trial) = self.trial.take() else {
            return false;
        };
        self.active = trial.fallback;
        self.record_outcome(UpdateOutcome {
            id: trial.id,
            success: false,
            detail: reason.to_owned(),
        });
        true
    }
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
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)?;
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
            failures: 2,
        });
        write_versions(&layout, &st).unwrap();

        let mut loaded = read_versions(&layout).unwrap();
        assert_eq!(loaded.active, trial_id);
        assert!(loaded.rollback_trial("exceeded crash threshold"));
        assert_eq!(loaded.active, BASE_VERSION);
        assert_eq!(loaded.outcomes.len(), 1);
    }
}
