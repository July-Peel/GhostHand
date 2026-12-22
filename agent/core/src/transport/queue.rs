//! Single-writer prioritized outbound queue (Stage 4 C01 & C03.2):
//! 1. High priority: handshake / control / ACK / probe.applied
//! 2. Normal priority: tasks / terminal / music events
//! 3. Bounded per-target TCPing result queue (drops oldest on overflow without blocking control)
//! 4. Coalesced latest host snapshot (keeps only the newest pending snapshot)

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{mpsc, Mutex, Notify};

const MAX_TCP_PER_TARGET_QUEUE: usize = 16;

pub struct PriorityOutboundQueue {
    high_tx: mpsc::Sender<String>,
    high_rx: Mutex<mpsc::Receiver<String>>,
    normal_tx: mpsc::Sender<String>,
    normal_rx: Mutex<mpsc::Receiver<String>>,
    tcp_queues: Mutex<HashMap<String, VecDeque<String>>>,
    latest_host: Mutex<Option<String>>,
    notify: Notify,
    /// 待单写者实际刷出到 WebSocket 通道的控制与常规消息计数（用于可靠 ACK 排空）。
    pending_reliable_frames: AtomicUsize,
    /// 当 `pending_reliable_frames` 归零时唤醒所有等待排空的调用方。
    drained_notify: Notify,
    failure: Notify,
}

impl PriorityOutboundQueue {
    pub fn new() -> Self {
        // The complete 256-frame journal may be queued before the writer starts.
        let (high_tx, high_rx) = mpsc::channel(256);
        let (normal_tx, normal_rx) = mpsc::channel(256);
        Self {
            high_tx,
            high_rx: Mutex::new(high_rx),
            normal_tx,
            normal_rx: Mutex::new(normal_rx),
            tcp_queues: Mutex::new(HashMap::new()),
            latest_host: Mutex::new(None),
            notify: Notify::new(),
            pending_reliable_frames: AtomicUsize::new(0),
            drained_notify: Notify::new(),
            failure: Notify::new(),
        }
    }

    pub(crate) fn signal_failure(&self) {
        self.failure.notify_one();
    }

    pub(crate) async fn failed(&self) {
        self.failure.notified().await;
    }

    pub async fn send_control(&self, frame: String) -> Result<(), String> {
        let slot = tokio::time::timeout(Duration::from_secs(5), self.high_tx.reserve())
            .await
            .map_err(|_| {
                self.signal_failure();
                "outbound control queue full".to_owned()
            })?
            .map_err(|_| {
                self.signal_failure();
                "outbound control channel closed".to_owned()
            })?;
        self.pending_reliable_frames.fetch_add(1, Ordering::SeqCst);
        slot.send(frame);
        self.notify.notify_one();
        Ok(())
    }

    /// Progress snapshots may be coalesced or dropped under backpressure.
    pub(crate) fn try_normal(&self, frame: String) -> bool {
        if self.normal_tx.try_send(frame).is_err() {
            return false;
        }
        self.notify.notify_one();
        true
    }

    pub async fn send_normal(&self, frame: String) -> Result<(), String> {
        tokio::time::timeout(Duration::from_secs(5), self.normal_tx.send(frame))
            .await
            .map_err(|_| {
                self.signal_failure();
                "outbound normal queue full".to_owned()
            })?
            .map_err(|_| {
                self.signal_failure();
                "outbound normal channel closed".to_owned()
            })?;
        self.notify.notify_one();
        Ok(())
    }

    /// 标记一条高优先级控制/ACK 帧已由单写者实际刷新到 WebSocket 底层传输流。
    pub fn mark_reliable_frame_flushed(&self) {
        let mut cur = self.pending_reliable_frames.load(Ordering::SeqCst);
        loop {
            if cur == 0 {
                self.drained_notify.notify_waiters();
                return;
            }
            match self.pending_reliable_frames.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(prev) => {
                    if prev <= 1 {
                        self.drained_notify.notify_waiters();
                    }
                    return;
                }
                Err(actual) => cur = actual,
            }
        }
    }

    /// 在连接关闭或重启/卸载前等待所有高优先级控制与 ACK 帧真实排空（替代固定 sleep）。
    pub async fn wait_control_drained(&self, timeout: Duration) -> bool {
        if self.pending_reliable_frames.load(Ordering::SeqCst) == 0 {
            return true;
        }
        let fut = async {
            loop {
                let notified = self.drained_notify.notified();
                if self.pending_reliable_frames.load(Ordering::SeqCst) == 0 {
                    return;
                }
                notified.await;
            }
        };
        tokio::time::timeout(timeout, fut).await.is_ok()
    }

    /// Enqueue a TCPing sample frame in a bounded per-target FIFO; returns true if an older
    /// queued sample for that target had to be dropped due to backpressure.
    pub async fn enqueue_tcp_result(&self, target_id: &str, frame: String) -> bool {
        let mut map = self.tcp_queues.lock().await;
        let q = map.entry(target_id.to_owned()).or_default();
        let mut dropped = false;
        if q.len() >= MAX_TCP_PER_TARGET_QUEUE {
            q.pop_front();
            dropped = true;
        }
        q.push_back(frame);
        drop(map);
        self.notify.notify_one();
        dropped
    }

    /// Coalesce host resource snapshot (latest replaces previous unsent snapshot).
    pub async fn set_host_snapshot(&self, frame: String) {
        *self.latest_host.lock().await = Some(frame);
        self.notify.notify_one();
    }

    /// Clear all pending probe telemetry (called on probe disable / disconnect / lease expiry).
    pub async fn clear_probe_queues(&self) {
        self.tcp_queues.lock().await.clear();
        *self.latest_host.lock().await = None;
    }

    /// Pop the next highest-priority frame for the single WebSocket writer task.
    /// 返回 `(frame, is_control)`，单写者在刷出控制帧后需调用 `mark_reliable_frame_flushed()`。
    pub async fn next_frame_tagged(&self) -> (String, bool) {
        loop {
            if let Ok(frame) = self.high_rx.lock().await.try_recv() {
                return (frame, true);
            }
            if let Ok(frame) = self.normal_rx.lock().await.try_recv() {
                return (frame, false);
            }
            {
                let mut map = self.tcp_queues.lock().await;
                let next_key = map
                    .iter()
                    .find(|(_, q)| !q.is_empty())
                    .map(|(k, _)| k.clone());
                if let Some(key) = next_key {
                    if let Some(frame) = map.get_mut(&key).and_then(VecDeque::pop_front) {
                        return (frame, false);
                    }
                }
            }
            if let Some(host_frame) = self.latest_host.lock().await.take() {
                return (host_frame, false);
            }
            self.notify.notified().await;
        }
    }

    /// Pop the next highest-priority frame for the single WebSocket writer task.
    pub async fn next_frame(&self) -> String {
        self.next_frame_tagged().await.0
    }
}

impl Default for PriorityOutboundQueue {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn control_preempts_normal_and_tcp_results_and_host_coalesces() {
        let q = PriorityOutboundQueue::new();
        q.set_host_snapshot("host-1".into()).await;
        q.set_host_snapshot("host-2".into()).await;
        q.enqueue_tcp_result("t1", "tcp-1".into()).await;
        q.send_normal("task-1".into()).await.unwrap();
        q.send_control("ctrl-1".into()).await.unwrap();

        assert_eq!(q.next_frame().await, "ctrl-1");
        q.mark_reliable_frame_flushed();
        assert!(q.wait_control_drained(Duration::from_millis(50)).await);
        assert_eq!(q.next_frame().await, "task-1");
        assert_eq!(q.next_frame().await, "tcp-1");
        assert_eq!(q.next_frame().await, "host-2");
    }

    /// 校验 `wait_control_drained` 在控制帧尚未刷出前会超时返回 `false`，刷出后立即唤醒返回 `true`。
    #[tokio::test]
    async fn wait_control_drained_tracks_actual_flush_without_fixed_sleep() {
        let q = std::sync::Arc::new(PriorityOutboundQueue::new());
        q.send_control("ack-frame".into()).await.unwrap();
        assert!(!q.wait_control_drained(Duration::from_millis(20)).await);

        let q_writer = std::sync::Arc::clone(&q);
        let writer = tokio::spawn(async move {
            let (frame, is_ctrl) = q_writer.next_frame_tagged().await;
            assert_eq!(frame, "ack-frame");
            assert!(is_ctrl);
            q_writer.mark_reliable_frame_flushed();
        });
        assert!(q.wait_control_drained(Duration::from_secs(1)).await);
        writer.await.unwrap();
    }
}
