//! Optional host resource sampling task decoupled from TCPing (Stage 4 C03.4).
//!
//! First snapshot records baseline ticks/bytes only; subsequent snapshots compute CPU% and bps
//! using monotonic clock deltas and reset cleanly on `counter_epoch` change or counter wrap.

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

pub struct HostSamplerHandle {
    cancel_tx: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

impl HostSamplerHandle {
    pub fn stop(self) {
        let _ = self.cancel_tx.send(true);
        self.handle.abort();
    }
}

pub fn default_platform_host_collector() -> Arc<dyn HostCollector> {
    if cfg!(target_os = "windows") {
        Arc::new(WindowsHostCollector)
    } else if cfg!(target_os = "android") {
        Arc::new(AndroidHostCollector)
    } else {
        Arc::new(LinuxHostCollector)
    }
}

pub fn spawn_host_sampler(
    collector: Arc<dyn HostCollector>,
    revision: u64,
    period_ms: u32,
    reporter: ProbeReporter,
) -> HostSamplerHandle {
    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let clamped_period = period_ms.clamp(1_000, 3_600_000);

    let handle = tokio::spawn(async move {
        if let Ok(facts) = collector.facts() {
            let payload = ProbeFactsPayload {
                revision,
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
        let mut sample_no: u64 = 0;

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

                    sample_no = sample_no.saturating_add(1);
                    let payload = ProbeHostSamplePayload {
                        revision,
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

    HostSamplerHandle { cancel_tx, handle }
}
