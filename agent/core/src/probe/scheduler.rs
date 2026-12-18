//! Per-target staggered non-overlapping TCPing scheduler with device-wide concurrency cap (2)
//! and skip-on-missed-tick semantics (Stage 4 C03.1 #4 & C04).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gh_protocol::ProbeTargetSpec;
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, Instant, MissedTickBehavior};

use crate::probe::reporter::ProbeReporter;
use crate::probe::tcping::measure_tcp_once;

pub const MAX_CONCURRENT_TCPING: usize = 2;

pub struct TargetTaskHandle {
    pub spec: ProbeTargetSpec,
    pub effective_interval_ms: u32,
    pub revision: Arc<AtomicU64>,
    cancel_tx: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

impl TargetTaskHandle {
    pub fn cancel(self) {
        let _ = self.cancel_tx.send(true);
        self.handle.abort();
    }
}

/// Spawn a non-overlapping staggered periodic TCPing task for a single target.
/// Preserves monotonic `sample_no` (starting at 1), respects the shared concurrency semaphore,
/// and drops any in-flight result if cancelled or superseded before reporting.
#[allow(clippy::too_many_arguments)]
pub fn spawn_target_scheduler(
    spec: ProbeTargetSpec,
    initial_revision: u64,
    effective_interval_ms: u32,
    initial_stagger: Duration,
    allow_private: bool,
    concurrency: Arc<Semaphore>,
    reporter: ProbeReporter,
) -> TargetTaskHandle {
    let revision = Arc::new(AtomicU64::new(initial_revision));
    let rev_worker = Arc::clone(&revision);
    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let spec_worker = spec.clone();

    let handle = tokio::spawn(async move {
        let period = Duration::from_millis(effective_interval_ms.max(5_000) as u64);
        let mut ticker = interval_at(Instant::now() + initial_stagger, period);
        // Never burst catch-up missed rounds after sleep or contention (Stage 4 C03.1 #4).
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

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
                    // Acquire concurrency slot; skip this round if saturated rather than queueing up.
                    let Ok(_permit) = Arc::clone(&concurrency).try_acquire_owned() else {
                        tracing::debug!(target_id = %spec_worker.target_id, "skipping tcping round due to concurrency cap");
                        continue;
                    };
                    let snap_rev = rev_worker.load(Ordering::Acquire);
                    sample_no = sample_no.saturating_add(1);

                    let result = tokio::select! {
                        biased;
                        _ = cancel_rx.changed() => {
                            if *cancel_rx.borrow() {
                                break;
                            }
                            continue;
                        }
                        res = measure_tcp_once(
                            &spec_worker,
                            snap_rev,
                            sample_no,
                            effective_interval_ms,
                            allow_private,
                        ) => res,
                    };

                    // Discard in-flight result if cancelled or revision changed mid-flight (Stage 4 C03.1 #3).
                    if *cancel_rx.borrow() || rev_worker.load(Ordering::Acquire) != snap_rev {
                        continue;
                    }
                    let _ = reporter.send_tcp_result(&result).await;
                }
            }
        }
    });

    TargetTaskHandle {
        spec,
        effective_interval_ms,
        revision,
        cancel_tx,
        handle,
    }
}

/// Deterministic small stagger spread inside `[50ms, min(period/2, 2000ms)]` so targets don't
/// spike together while still producing the first sample rapidly.
pub fn compute_stagger(target_id: &str, interval_ms: u32) -> Duration {
    let cap_ms = (interval_ms / 2).min(1_500).max(50) as u64;
    let hash = target_id
        .bytes()
        .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
    Duration::from_millis(50 + (hash % cap_ms))
}
