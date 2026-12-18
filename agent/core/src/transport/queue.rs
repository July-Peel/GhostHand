//! Single-writer prioritized outbound queue (Stage 4 C01 & C03.2):
//! 1. High priority: handshake / control / ACK / probe.applied
//! 2. Normal priority: tasks / terminal / music events
//! 3. Bounded per-target TCPing result queue (drops oldest on overflow without blocking control)
//! 4. Coalesced latest host snapshot (keeps only the newest pending snapshot)

use std::collections::{HashMap, VecDeque};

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
}

impl PriorityOutboundQueue {
    pub fn new() -> Self {
        let (high_tx, high_rx) = mpsc::channel(128);
        let (normal_tx, normal_rx) = mpsc::channel(256);
        Self {
            high_tx,
            high_rx: Mutex::new(high_rx),
            normal_tx,
            normal_rx: Mutex::new(normal_rx),
            tcp_queues: Mutex::new(HashMap::new()),
            latest_host: Mutex::new(None),
            notify: Notify::new(),
        }
    }

    pub async fn send_control(&self, frame: String) -> Result<(), String> {
        self.high_tx
            .send(frame)
            .await
            .map_err(|_| "outbound control channel closed".to_owned())?;
        self.notify.notify_one();
        Ok(())
    }

    pub async fn send_normal(&self, frame: String) -> Result<(), String> {
        self.normal_tx
            .send(frame)
            .await
            .map_err(|_| "outbound normal channel closed".to_owned())?;
        self.notify.notify_one();
        Ok(())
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
    pub async fn next_frame(&self) -> String {
        loop {
            if let Ok(frame) = self.high_rx.lock().await.try_recv() {
                return frame;
            }
            if let Ok(frame) = self.normal_rx.lock().await.try_recv() {
                return frame;
            }
            {
                let mut map = self.tcp_queues.lock().await;
                let next_key = map
                    .iter()
                    .find(|(_, q)| !q.is_empty())
                    .map(|(k, _)| k.clone());
                if let Some(key) = next_key {
                    if let Some(frame) = map.get_mut(&key).and_then(VecDeque::pop_front) {
                        return frame;
                    }
                }
            }
            if let Some(host_frame) = self.latest_host.lock().await.take() {
                return host_frame;
            }
            self.notify.notified().await;
        }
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
        assert_eq!(q.next_frame().await, "task-1");
        assert_eq!(q.next_frame().await, "tcp-1");
        assert_eq!(q.next_frame().await, "host-2");
    }
}
