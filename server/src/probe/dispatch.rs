//! Probe snapshot dispatch (`probe.configure`) and runtime application state tracking (`probe.applied`).

use std::collections::HashMap;
use std::sync::RwLock;

use gh_protocol::{now_unix_ms, ProbeAppliedPayload, ProbeConfigurePayload, ProbeTargetSpec};

use crate::db::{DbError, SqliteStore};
use crate::probe::targets::{read_device_targets, StoredProbeTarget};

/// 运行时每设备探针执行态（严禁跨重启默认运行；精确校验 revision 与 host_enabled，T3 修复）。
#[derive(Debug, Clone)]
pub struct RuntimeProbeState {
    pub conn_gen: u64,
    pub revision: u64,
    pub enabled: bool,
    pub host_enabled: bool,
    pub lease_expires_at: i64,
    pub configured_at: i64,
    pub acknowledged: bool,
    pub degraded: bool,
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
        self.states
            .read()
            .expect("probe runtime lock")
            .get(device_id)
            .cloned()
    }

    pub fn invalidate(&self, device_id: &str) {
        self.states
            .write()
            .expect("probe runtime lock")
            .remove(device_id);
    }

    pub(crate) fn invalidate_generation(&self, device_id: &str, conn_gen: u64) {
        let mut states = self.states.write().expect("probe runtime lock");
        if states
            .get(device_id)
            .is_some_and(|p| p.conn_gen == conn_gen)
        {
            states.remove(device_id);
        }
    }

    /// 构建下发给节点的全量 `probe.configure` 快照，并在 `force_pause_degraded=true`（如指标库降级）时
    /// 保留主库期望配置但向节点下发停采快照（D2/T3 修复）。
    pub async fn build_configure_snapshot(
        &self,
        main: &SqliteStore,
        device_id: &str,
        conn_gen: u64,
        heartbeat_sec: i32,
        force_pause_degraded: bool,
    ) -> Result<ProbeConfigurePayload, DbError> {
        let dev = device_id.to_owned();
        let (cfg, active_targets) = main
            .read(move |conn| {
                // Both queries must observe the same revision, including target retirement.
                let tx = conn.unchecked_transaction()?;
                let mut stmt = tx.prepare(
                    "SELECT enabled, host_enabled AND EXISTS(
                         SELECT 1 FROM json_each(fields_json) WHERE value='host_v1'
                     ), period_ms, revision
                     FROM device_probe_config WHERE device_id = ?1",
                )?;
                let mut rows = stmt.query([&dev])?;
                let cfg = if let Some(r) = rows.next()? {
                    (
                        r.get::<_, i64>(0)? != 0,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? as u32,
                        r.get::<_, i64>(3)? as u64,
                    )
                } else {
                    (false, false, 15_000u32, 0u64)
                };
                let targets = read_device_targets(&tx, &dev, false)?;
                Ok((cfg, targets))
            })
            .await?;

        let (desired_enabled, desired_host_enabled, period_ms, revision) = cfg;
        let enabled = desired_enabled && !force_pause_degraded;
        let host_enabled = enabled && desired_host_enabled;

        // 租期至少为协商心跳的 3 倍且不低于 90 秒（阶段 1 §4.2）。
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
        if prev
            .as_ref()
            .is_some_and(|p| (p.conn_gen, p.revision) > (conn_gen, revision))
        {
            return Err(DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows));
        }
        // 仅同 conn_gen 且同 revision 的续租可保留 running 状态；配置版本变化时必须等待新回执（T3 修复）。
        let same_rev_renewal = prev.as_ref().is_some_and(|p| {
            p.conn_gen == conn_gen
                && p.revision == revision
                && p.enabled == enabled
                && p.host_enabled == host_enabled
        });

        map.insert(
            device_id.to_owned(),
            RuntimeProbeState {
                conn_gen,
                revision,
                enabled,
                host_enabled,
                configured_at: prev
                    .as_ref()
                    .filter(|_| same_rev_renewal)
                    .map(|p| p.configured_at)
                    .unwrap_or_else(now_unix_ms),
                acknowledged: same_rev_renewal && prev.as_ref().is_some_and(|p| p.acknowledged),
                degraded: force_pause_degraded,
                lease_expires_at: if enabled {
                    now_unix_ms() + lease_ms as i64
                } else {
                    0
                },
                running: enabled && same_rev_renewal && prev.as_ref().is_some_and(|p| p.running),
                host_running: host_enabled
                    && same_rev_renewal
                    && prev.as_ref().is_some_and(|p| p.host_running),
                error_code: prev
                    .as_ref()
                    .filter(|_| same_rev_renewal)
                    .and_then(|p| p.error_code.clone()),
                target_effective_intervals: if enabled && same_rev_renewal {
                    prev.as_ref()
                        .map(|p| p.target_effective_intervals.clone())
                        .unwrap_or_default()
                } else {
                    HashMap::new()
                },
                target_errors: prev
                    .as_ref()
                    .filter(|_| same_rev_renewal)
                    .map(|p| p.target_errors.clone())
                    .unwrap_or_default(),
                allowed_targets: allowed_map,
            },
        );

        Ok(ProbeConfigurePayload {
            revision,
            enabled,
            lease_ms,
            host_enabled,
            period_ms,
            targets: wire_targets,
        })
    }

    /// 处理节点 `probe.applied` 回执：严格要求 `conn_gen` 与 `revision` 均与当前下发版本完全一致（T3 修复）。
    /// 返回 `Ok(should_persist_applied)`，当回执含顶层错误时不将 revision 写为已生效。
    pub fn apply_ack(
        &self,
        device_id: &str,
        conn_gen: u64,
        ack: &ProbeAppliedPayload,
    ) -> Option<bool> {
        let mut map = self.states.write().expect("probe runtime lock");
        let state = map.get_mut(device_id)?;
        if state.conn_gen != conn_gen || ack.revision != state.revision {
            return None;
        }
        let mut seen = std::collections::HashSet::new();
        if (ack.running && !state.enabled)
            || (ack.host_running && !state.host_enabled)
            || ack.targets.iter().any(|t| {
                !state.allowed_targets.contains_key(&t.target_id)
                    || !seen.insert(&t.target_id)
                    || (t.error_code.is_none()
                        && !(5000..=3_600_000).contains(&t.effective_interval_ms))
            })
        {
            return None;
        }
        state.acknowledged = ack.error_code.is_none();
        state.target_effective_intervals.clear();
        state.running = ack.running && ack.error_code.is_none();
        state.host_running = ack.host_running && ack.error_code.is_none();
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
        Some(state.acknowledged && !state.degraded && state.target_errors.is_empty())
    }
}
