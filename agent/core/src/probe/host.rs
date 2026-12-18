//! Optional host resource sampling task decoupled from TCPing (Stage 4 C03.4).
//!
//! First snapshot records baseline ticks/bytes only; subsequent snapshots compute CPU% and bps
//! using monotonic clock deltas and reset cleanly on `counter_epoch` change or counter wrap.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gh_probe::{
    cpu_pct_delta, AndroidHostCollector, HostCollector, LinuxHostCollector, NetRateTracker,
    WindowsHostCollector,
};
use gh_protocol::{now_unix_ms, ProbeFactsPayload, ProbeHostSamplePayload};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{interval, MissedTickBehavior};

use crate::probe::reporter::ProbeReporter;

/// 正在运行的主机指标采样器句柄（支持无重启同步最新 revision 与周期对比，T2 修复）。
pub struct HostSamplerHandle {
    pub period_ms: u32,
    pub revision: Arc<AtomicU64>,
    cancel_tx: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

impl HostSamplerHandle {
    /// 立即停止主机指标采样任务。
    pub fn stop(self) {
        let _ = self.cancel_tx.send(true);
        self.handle.abort();
    }
}

/// 返回当前平台默认的主机指标采集器。
pub fn default_platform_host_collector() -> Arc<dyn HostCollector> {
    if cfg!(target_os = "windows") {
        Arc::new(WindowsHostCollector)
    } else if cfg!(target_os = "android") {
        Arc::new(AndroidHostCollector)
    } else {
        Arc::new(LinuxHostCollector)
    }
}

/// 启动与 TCPing 解耦的可选主机资源采样任务，复用连接级单调 `sample_counter`（T2 修复）。
pub fn spawn_host_sampler(
    collector: Arc<dyn HostCollector>,
    initial_revision: u64,
    period_ms: u32,
    sample_counter: Arc<AtomicU64>,
    reporter: ProbeReporter,
) -> HostSamplerHandle {
    let revision = Arc::new(AtomicU64::new(initial_revision));
    let rev_worker = Arc::clone(&revision);
    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let clamped_period = period_ms.clamp(1_000, 3_600_000);

    let handle = tokio::spawn(async move {
        if let Ok(facts) = collector.facts() {
            let payload = ProbeFactsPayload {
                revision: rev_worker.load(Ordering::Acquire),
                counter_epoch: facts.counter_epoch,
                hostname: facts.hostname,
                os: facts.os,
                arch: facts.arch,
                cpu_cores: facts.cpu_cores,
                mem_total_bytes: facts.mem_total_bytes,
                disk_total_bytes: facts.disk_total_bytes,
            };
            let _ = reporter.send_host_facts(&payload).await;
        }

        let mut ticker = interval(Duration::from_millis(clamped_period as u64));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let started_mono = Instant::now();
        let mut net_tracker = NetRateTracker::default();
        let mut prev_cpu: Option<(u64, u64)> = None;

        loop {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    if *cancel_rx.borrow() {
                        break;
                    }
                    let c = Arc::clone(&collector);
                    let reading = match tokio::task::spawn_blocking(move || c.sample()).await {
                        Ok(Ok(r)) => r,
                        _ => continue,
                    };

                    let mono_ms = started_mono.elapsed().as_millis() as u64;
                    let cpu_pct = match (reading.cpu_busy_ticks, reading.cpu_total_ticks) {
                        (Some(b), Some(t)) => {
                            let pct = prev_cpu.and_then(|(pb, pt)| cpu_pct_delta(pb, pt, b, t));
                            prev_cpu = Some((b, t));
                            pct
                        }
                        _ => None,
                    };

                    let (rx_bps, tx_bps) = match (reading.rx_total_bytes, reading.tx_total_bytes) {
                        (Some(rx), Some(tx)) => match net_tracker.update(&reading.counter_epoch, mono_ms, rx, tx) {
                            Some((r, t)) => (Some(r), Some(t)),
                            None => (None, None),
                        },
                        _ => (None, None),
                    };

                    let sample_no = sample_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let payload = ProbeHostSamplePayload {
                        revision: rev_worker.load(Ordering::Acquire),
                        sample_no,
                        sampled_at: now_unix_ms(),
                        period_ms: clamped_period,
                        counter_epoch: reading.counter_epoch,
                        cpu_pct,
                        mem_used_bytes: reading.mem_used_bytes,
                        mem_total_bytes: reading.mem_total_bytes,
                        disk_used_bytes: reading.disk_used_bytes,
                        disk_total_bytes: reading.disk_total_bytes,
                        rx_total_bytes: reading.rx_total_bytes,
                        tx_total_bytes: reading.tx_total_bytes,
                        rx_bps,
                        tx_bps,
                        uptime_s: reading.uptime_s,
                    };
                    let _ = reporter.send_host_sample(&payload).await;
                }
            }
        }
        collector.stop();
    });

    HostSamplerHandle {
        period_ms: clamped_period,
        revision,
        cancel_tx,
        handle,
    }
}
