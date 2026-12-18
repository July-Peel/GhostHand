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

/// 为单个监测目标启动错峰、非重叠周期 TCPing 调度任务。
/// 使用连接级共享单调递增 `sample_counter`（跨改周期/启停/功耗降频绝不归零，防止主键冲突吞样，T2 修复）。
#[allow(clippy::too_many_arguments)]
pub fn spawn_target_scheduler(
    spec: ProbeTargetSpec,
    initial_revision: u64,
    effective_interval_ms: u32,
    initial_stagger: Duration,
    allow_private: bool,
    sample_counter: Arc<AtomicU64>,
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
        // 休眠或拥塞错过的轮次直接跳过，禁止堆积补发（C03.1 #4）。
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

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
                    // 获取并发槽位；满载时跳过本轮而非排队积压。
                    let Ok(_permit) = Arc::clone(&concurrency).try_acquire_owned() else {
                        tracing::debug!(target_id = %spec_worker.target_id, "skipping tcping round due to concurrency cap");
                        continue;
                    };
                    let snap_rev = rev_worker.load(Ordering::Acquire);
                    let sample_no = sample_counter.fetch_add(1, Ordering::SeqCst) + 1;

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

                    // 若在途期间被取消或版本已切换，立即丢弃旧结果（C03.1 #3）。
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
