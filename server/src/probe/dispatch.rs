//! Probe snapshot dispatch (`probe.configure`) and runtime application state tracking (`probe.applied`).

use std::collections::HashMap;
use std::sync::RwLock;

use gh_protocol::{
    now_unix_ms, ProbeAppliedPayload, ProbeConfigurePayload, ProbeTargetSpec,
};

use crate::db::{DbError, SqliteStore};
use crate::probe::targets::{list_device_targets, StoredProbeTarget};

/// Runtime per-device probe execution state (never assumed running across restarts, Stage 3 §3.2).
#[derive(Debug, Clone)]
pub struct RuntimeProbeState {
    pub conn_gen: u64,
    pub revision: u64,
    pub lease_expires_at: i64,
    pub running: bool,
    pub host_running: bool,
    pub error_code: Option<String>,
    pub target_effective_intervals: HashMap<String, u32>,
    pub target_errors: HashMap<String, String>,
    pub allowed_targets: HashMap<String, StoredProbeTarget>,
}

#[derive(Default)]
pub struct ProbeRuntimeRegistry {
    states: RwLock<HashMap<String, RuntimeProbeState>>,
}

impl ProbeRuntimeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, device_id: &str) -> Option<RuntimeProbeState> {
        self.states.read().expect("probe runtime lock").get(device_id).cloned()
    }

    pub fn invalidate(&self, device_id: &str) {
        self.states.write().expect("probe runtime lock").remove(device_id);
    }

    /// Build a full `probe.configure` snapshot from main DB and update the in-memory hot-path cache.
    pub async fn build_configure_snapshot(
        &self,
        main: &SqliteStore,
        device_id: &str,
        conn_gen: u64,
        heartbeat_sec: i32,
    ) -> Result<ProbeConfigurePayload, DbError> {
        let dev = device_id.to_owned();
        let cfg = main
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT enabled, host_enabled, period_ms, revision
                     FROM device_probe_config WHERE device_id = ?1",
                )?;
                let mut rows = stmt.query([dev])?;
                if let Some(r) = rows.next()? {
                    Ok((
                        r.get::<_, i64>(0)? != 0,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? as u32,
                        r.get::<_, i64>(3)? as u64,
                    ))
                } else {
                    Ok((false, false, 15_000u32, 0u64))
                }
            })
            .await?;

        let (enabled, host_enabled, period_ms, revision) = cfg;
        let active_targets = list_device_targets(main, device_id, false).await?;

        // Lease must be at least 3x negotiated heartbeat (minimum 90s, Stage 1 §4.2).
        let lease_ms = ((heartbeat_sec.max(30) as u64) * 3 * 1000).max(90_000);

        let wire_targets: Vec<ProbeTargetSpec> = if enabled {
            active_targets
                .iter()
                .filter(|t| t.enabled && t.retired_at.is_none())
                .map(StoredProbeTarget::to_wire_spec)
                .collect()
        } else {
            Vec::new()
        };

        let allowed_map: HashMap<String, StoredProbeTarget> = if enabled {
            active_targets
                .into_iter()
                .filter(|t| t.enabled && t.retired_at.is_none())
                .map(|t| (t.target_id.clone(), t))
                .collect()
        } else {
            HashMap::new()
        };

        let mut map = self.states.write().expect("probe runtime lock");
        let prev = map.get(device_id).cloned();
        map.insert(
            device_id.to_owned(),
            RuntimeProbeState {
                conn_gen,
                revision,
                lease_expires_at: if enabled {
                    now_unix_ms() + lease_ms as i64
                } else {
                    0
                },
                running: enabled
                    && prev
                        .as_ref()
                        .map(|p| p.running && p.conn_gen == conn_gen)
                        .unwrap_or(false),
                host_running: enabled
                    && host_enabled
                    && prev
                        .as_ref()
                        .map(|p| p.host_running && p.conn_gen == conn_gen)
                        .unwrap_or(false),
                error_code: None,
                target_effective_intervals: if enabled {
                    prev.as_ref()
                        .map(|p| p.target_effective_intervals.clone())
                        .unwrap_or_default()
                } else {
                    HashMap::new()
                },
                target_errors: HashMap::new(),
                allowed_targets: allowed_map,
            },
        );

        Ok(ProbeConfigurePayload {
            revision,
            enabled,
            lease_ms,
            host_enabled: enabled && host_enabled,
            period_ms,
            targets: wire_targets,
        })
    }

    /// Process `probe.applied` from Core, rejecting stale `conn_gen` or stale `revision` (Stage 3 D06.2).
    pub fn apply_ack(
        &self,
        device_id: &str,
        conn_gen: u64,
        ack: &ProbeAppliedPayload,
    ) -> bool {
        let mut map = self.states.write().expect("probe runtime lock");
        let Some(state) = map.get_mut(device_id) else {
            return false;
        };
        if state.conn_gen != conn_gen || ack.revision < state.revision {
            return false;
        }
        state.running = ack.running;
        state.host_running = ack.host_running;
        state.error_code = ack.error_code.clone();
        state.target_errors.clear();
        for t in &ack.targets {
            state
                .target_effective_intervals
                .insert(t.target_id.clone(), t.effective_interval_ms);
            if let Some(err) = &t.error_code {
                state.target_errors.insert(t.target_id.clone(), err.clone());
            }
        }
        true
    }
}
