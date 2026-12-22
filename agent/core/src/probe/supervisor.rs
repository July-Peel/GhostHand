//! Per-connection Probe Supervisor managing `probe.configure` reconciliation, revision CAS,
//! monotonic lease self-expiry, Android power-saving interval updates, and clean teardown
//! (Stage 4 C03.1 & C04).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gh_probe::{
    normalize_host, HostCollector, MAX_INTERVAL_MS, MAX_TIMEOUT_MS, MIN_INTERVAL_MS, MIN_TIMEOUT_MS,
};
use gh_protocol::{
    ProbeAppliedPayload, ProbeConfigurePayload, ProbeTargetApplied, ProbeTargetSpec,
};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinHandle;

use crate::probe::host::{default_platform_host_collector, spawn_host_sampler, HostSamplerHandle};
use crate::probe::reporter::ProbeReporter;
use crate::probe::scheduler::{
    compute_stagger, spawn_target_scheduler, TargetTaskHandle, MAX_CONCURRENT_TCPING,
};
use crate::transport::heartbeat::HeartbeatPolicy;

pub const MAX_TARGETS_PER_DEVICE: usize = 8;

struct SupervisorInner {
    negotiated_v1: bool,
    enabled: bool,
    last_revision: u64,
    last_config: Option<ProbeConfigurePayload>,
    lease_deadline: Option<Instant>,
    lease_watchdog: Option<JoinHandle<()>>,
    targets: HashMap<String, TargetTaskHandle>,
    /// 连接级逐目标单调 `sample_no` 计数器（跨周期变化、停开与功耗降频持续递增，T2 修复）。
    target_counters: HashMap<String, Arc<AtomicU64>>,
    host_sampler: Option<HostSamplerHandle>,
    /// 连接级主机采样单调 `sample_no` 计数器（T2 修复）。
    host_sample_counter: Arc<AtomicU64>,
    heartbeat_policy: HeartbeatPolicy,
}

#[derive(Clone)]
pub struct ProbeSupervisor {
    inner: Arc<Mutex<SupervisorInner>>,
    reporter: ProbeReporter,
    concurrency: Arc<Semaphore>,
    host_collector: Arc<dyn HostCollector>,
    allow_private: bool,
    is_android: bool,
}

impl ProbeSupervisor {
    pub fn new(
        reporter: ProbeReporter,
        allow_private: bool,
        is_android: bool,
        host_collector: Option<Arc<dyn HostCollector>>,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(SupervisorInner {
                negotiated_v1: false,
                enabled: false,
                last_revision: 0,
                last_config: None,
                lease_deadline: None,
                lease_watchdog: None,
                targets: HashMap::new(),
                target_counters: HashMap::new(),
                host_sampler: None,
                host_sample_counter: Arc::new(AtomicU64::new(0)),
                heartbeat_policy: HeartbeatPolicy::default(),
            })),
            reporter,
            concurrency: Arc::new(Semaphore::new(MAX_CONCURRENT_TCPING)),
            host_collector: host_collector.unwrap_or_else(default_platform_host_collector),
            allow_private,
            is_android,
        }
    }

    /// Mark whether the current `welcome` negotiated `probe_version == 1`.
    pub async fn set_negotiated(&self, negotiated: bool) {
        let mut st = self.inner.lock().await;
        st.negotiated_v1 = negotiated;
        if !negotiated {
            self.stop_locked(&mut st).await;
        }
    }

    /// Reconcile an incoming `probe.configure` snapshot and send `probe.applied` acknowledgement.
    pub async fn apply_configure(&self, cfg: ProbeConfigurePayload) -> ProbeAppliedPayload {
        let mut st = self.inner.lock().await;
        if !st.negotiated_v1 {
            let reply = ProbeAppliedPayload {
                revision: cfg.revision,
                running: false,
                host_running: false,
                targets: Vec::new(),
                error_code: Some("E_PROBE_UNSUPPORTED".into()),
            };
            let _ = self.reporter.send_applied(&reply).await;
            return reply;
        }

        // Ignore older revision (Stage 4 C04).
        if st.last_config.is_some() && cfg.revision < st.last_revision {
            return ProbeAppliedPayload {
                revision: st.last_revision,
                running: st.enabled && (!st.targets.is_empty() || st.host_sampler.is_some()),
                host_running: st.host_sampler.is_some(),
                targets: Self::collect_applied_targets(&st),
                error_code: None,
            };
        }

        // Validate target count ceiling and lease bounds.
        if cfg.enabled
            && (cfg.targets.len() > MAX_TARGETS_PER_DEVICE
                || !(15_000..=810_000).contains(&cfg.lease_ms)
                || cfg
                    .targets
                    .iter()
                    .map(|t| &t.target_id)
                    .collect::<HashSet<_>>()
                    .len()
                    != cfg.targets.len())
        {
            let reply = ProbeAppliedPayload {
                revision: cfg.revision,
                running: st.enabled && (!st.targets.is_empty() || st.host_sampler.is_some()),
                host_running: st.host_sampler.is_some(),
                targets: Self::collect_applied_targets(&st),
                error_code: Some("E_PROBE_INVALID_CONFIG".into()),
            };
            let _ = self.reporter.send_applied(&reply).await;
            return reply;
        }

        // Same revision: identical params => renew lease only; different params => reject (Stage 4 C04).
        if let Some(ref prev) = st.last_config {
            if cfg.revision == st.last_revision {
                if prev.enabled == cfg.enabled
                    && prev.host_enabled == cfg.host_enabled
                    && prev.period_ms == cfg.period_ms
                    && prev.targets == cfg.targets
                {
                    if cfg.enabled {
                        self.arm_lease_locked(&mut st, cfg.lease_ms);
                    }
                    let reply = ProbeAppliedPayload {
                        revision: cfg.revision,
                        running: st.enabled
                            && (!st.targets.is_empty() || st.host_sampler.is_some()),
                        host_running: st.host_sampler.is_some(),
                        targets: Self::collect_applied_targets(&st),
                        error_code: None,
                    };
                    let _ = self.reporter.send_applied(&reply).await;
                    return reply;
                } else {
                    let reply = ProbeAppliedPayload {
                        revision: cfg.revision,
                        running: st.enabled
                            && (!st.targets.is_empty() || st.host_sampler.is_some()),
                        host_running: st.host_sampler.is_some(),
                        targets: Self::collect_applied_targets(&st),
                        error_code: Some("E_PROBE_REVISION_CONFLICT".into()),
                    };
                    let _ = self.reporter.send_applied(&reply).await;
                    return reply;
                }
            }
        }

        // Master switch disabled => cancel all tasks, clear queues, ack running=false (Stage 4 C03.1 #3).
        if !cfg.enabled {
            self.stop_locked(&mut st).await;
            st.last_revision = cfg.revision;
            st.last_config = Some(cfg.clone());
            let reply = ProbeAppliedPayload {
                revision: cfg.revision,
                running: false,
                host_running: false,
                targets: Vec::new(),
                error_code: None,
            };
            let _ = self.reporter.send_applied(&reply).await;
            return reply;
        }

        st.enabled = true;
        st.last_revision = cfg.revision;
        st.last_config = Some(cfg.clone());
        self.arm_lease_locked(&mut st, cfg.lease_ms);

        // Reconcile targets by `target_id` (Stage 4 C03.1 #3).
        let incoming_ids: HashSet<String> =
            cfg.targets.iter().map(|t| t.target_id.clone()).collect();
        let removed_ids: Vec<String> = st
            .targets
            .keys()
            .filter(|id| !incoming_ids.contains(*id))
            .cloned()
            .collect();
        for id in removed_ids {
            if let Some(handle) = st.targets.remove(&id) {
                handle.cancel();
            }
        }

        let mut applied_targets = Vec::with_capacity(cfg.targets.len());
        let policy = st.heartbeat_policy;

        for spec in &cfg.targets {
            if let Err(err_code) = validate_wire_target(spec) {
                if let Some(old) = st.targets.remove(&spec.target_id) {
                    old.cancel();
                }
                applied_targets.push(ProbeTargetApplied {
                    target_id: spec.target_id.clone(),
                    effective_interval_ms: spec.interval_ms,
                    error_code: Some(err_code.to_owned()),
                });
                continue;
            }

            let eff_ms = policy.effective_tcping_interval_ms(spec.interval_ms, self.is_android);
            let unchanged = st.targets.get(&spec.target_id).is_some_and(|existing| {
                existing.spec == *spec && existing.effective_interval_ms == eff_ms
            });

            if unchanged {
                // Keep existing scheduler & monotonic sample_no, only bump revision marker.
                if let Some(existing) = st.targets.get(&spec.target_id) {
                    existing.revision.store(cfg.revision, Ordering::Release);
                }
            } else {
                if let Some(old) = st.targets.remove(&spec.target_id) {
                    old.cancel();
                }
                let counter = Arc::clone(
                    st.target_counters
                        .entry(spec.target_id.clone())
                        .or_insert_with(|| Arc::new(AtomicU64::new(0))),
                );
                let stagger = compute_stagger(&spec.target_id, eff_ms);
                let handle = spawn_target_scheduler(
                    spec.clone(),
                    cfg.revision,
                    eff_ms,
                    stagger,
                    self.allow_private,
                    counter,
                    Arc::clone(&self.concurrency),
                    self.reporter.clone(),
                );
                st.targets.insert(spec.target_id.clone(), handle);
            }

            applied_targets.push(ProbeTargetApplied {
                target_id: spec.target_id.clone(),
                effective_interval_ms: eff_ms,
                error_code: None,
            });
        }

        // 按需对账可选主机采样器：不相关的 TCP 目标修改不重启主机采样器，且保留单调序号（T2 修复）。
        if cfg.host_enabled {
            let clamped = cfg.period_ms.clamp(1_000, 3_600_000);
            let keep_existing = st
                .host_sampler
                .as_ref()
                .is_some_and(|h| h.period_ms == clamped);
            if keep_existing {
                if let Some(ref h) = st.host_sampler {
                    h.revision.store(cfg.revision, Ordering::Release);
                }
            } else {
                if let Some(old_host) = st.host_sampler.take() {
                    old_host.stop();
                }
                st.host_sampler = Some(spawn_host_sampler(
                    Arc::clone(&self.host_collector),
                    cfg.revision,
                    clamped,
                    Arc::clone(&st.host_sample_counter),
                    self.reporter.clone(),
                ));
            }
        } else if let Some(old_host) = st.host_sampler.take() {
            old_host.stop();
        }

        let running = !st.targets.is_empty() || st.host_sampler.is_some();
        let reply = ProbeAppliedPayload {
            revision: cfg.revision,
            running,
            host_running: st.host_sampler.is_some(),
            targets: applied_targets,
            error_code: None,
        };
        let _ = self.reporter.send_applied(&reply).await;
        reply
    }

    /// Update screen-off / charging power state (Android C04): adjusts `effective_interval_ms`
    /// and re-emits `probe.applied` whenever effective intervals change.
    pub async fn update_power_state(&self, screen_off: bool, charging: bool) {
        let mut st = self.inner.lock().await;
        st.heartbeat_policy.screen_off = screen_off;
        st.heartbeat_policy.charging = charging;
        if !st.enabled || !self.is_android {
            return;
        }
        let policy = st.heartbeat_policy;
        let revision = st.last_revision;
        let mut changed = false;
        let specs: Vec<ProbeTargetSpec> = st.targets.values().map(|h| h.spec.clone()).collect();
        for spec in specs {
            let new_eff = policy.effective_tcping_interval_ms(spec.interval_ms, true);
            let needs_respawn = st
                .targets
                .get(&spec.target_id)
                .is_some_and(|h| h.effective_interval_ms != new_eff);
            if needs_respawn {
                if let Some(old) = st.targets.remove(&spec.target_id) {
                    old.cancel();
                }
                let counter = Arc::clone(
                    st.target_counters
                        .entry(spec.target_id.clone())
                        .or_insert_with(|| Arc::new(AtomicU64::new(0))),
                );
                let handle = spawn_target_scheduler(
                    spec.clone(),
                    revision,
                    new_eff,
                    compute_stagger(&spec.target_id, new_eff),
                    self.allow_private,
                    counter,
                    Arc::clone(&self.concurrency),
                    self.reporter.clone(),
                );
                st.targets.insert(spec.target_id.clone(), handle);
                changed = true;
            }
        }
        if changed {
            let reply = ProbeAppliedPayload {
                revision,
                running: !st.targets.is_empty() || st.host_sampler.is_some(),
                host_running: st.host_sampler.is_some(),
                targets: Self::collect_applied_targets(&st),
                error_code: None,
            };
            let _ = self.reporter.send_applied(&reply).await;
        }
    }

    /// Immediately stop all active TCPing tasks, host sampler, lease timer, and clear queues.
    pub async fn stop_all(&self) {
        let mut st = self.inner.lock().await;
        self.stop_locked(&mut st).await;
    }

    pub async fn active_target_count(&self) -> usize {
        self.inner.lock().await.targets.len()
    }

    pub async fn is_running(&self) -> bool {
        let st = self.inner.lock().await;
        st.enabled && (!st.targets.is_empty() || st.host_sampler.is_some())
    }

    fn arm_lease_locked(&self, st: &mut SupervisorInner, lease_ms: u64) {
        if let Some(w) = st.lease_watchdog.take() {
            w.abort();
        }
        let duration = Duration::from_millis(lease_ms.max(15_000));
        let deadline = Instant::now() + duration;
        st.lease_deadline = Some(deadline);

        let sup = self.clone();
        st.lease_watchdog = Some(tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            let mut inner = sup.inner.lock().await;
            if inner.lease_deadline.is_some_and(|d| Instant::now() >= d) {
                tracing::warn!("probe lease expired on monotonic clock; stopping all probe tasks");
                // Detach our own handle before stop_locked cancels outstanding timers.
                inner.lease_watchdog.take();
                sup.stop_locked(&mut inner).await;
            }
        }));
    }

    async fn stop_locked(&self, st: &mut SupervisorInner) {
        st.enabled = false;
        // 停止或租约到期时清除 last_config，保证后续收到有效全量快照可完整重启，而不会误入同版本续租空转（T1 修复）。
        st.last_config = None;
        st.lease_deadline = None;
        if let Some(w) = st.lease_watchdog.take() {
            w.abort();
        }
        for (_, handle) in st.targets.drain() {
            handle.cancel();
        }
        if let Some(host) = st.host_sampler.take() {
            host.stop();
        }
        self.reporter.clear_queues().await;
    }

    fn collect_applied_targets(st: &SupervisorInner) -> Vec<ProbeTargetApplied> {
        let mut list: Vec<ProbeTargetApplied> = st
            .targets
            .values()
            .map(|h| ProbeTargetApplied {
                target_id: h.spec.target_id.clone(),
                effective_interval_ms: h.effective_interval_ms,
                error_code: None,
            })
            .collect();
        list.sort_by(|a, b| a.target_id.cmp(&b.target_id));
        list
    }
}

fn validate_wire_target(spec: &ProbeTargetSpec) -> Result<(), &'static str> {
    if spec.target_id.trim().is_empty() || spec.port == 0 {
        return Err("E_PROBE_INVALID_CONFIG");
    }
    if normalize_host(&spec.host).is_err() {
        return Err("E_PROBE_INVALID_CONFIG");
    }
    if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&spec.interval_ms) {
        return Err("E_PROBE_INVALID_CONFIG");
    }
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&spec.timeout_ms)
        || spec.timeout_ms >= spec.interval_ms
    {
        return Err("E_PROBE_INVALID_CONFIG");
    }
    Ok(())
}
