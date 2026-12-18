//! Dual-isolated IPC request router (`(connection_instance_id, request_id)`) so late replies
//! from a previous Helper/APK connection can never resolve a newer in-flight call (Stage 4 C02).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::{oneshot, Mutex};

pub struct PendingIpcRequests {
    next_id: AtomicU64,
    pending: Mutex<HashMap<(u64, u64), oneshot::Sender<serde_json::Value>>>,
}

impl Default for PendingIpcRequests {
    fn default() -> Self {
        Self::new()
    }
}

impl PendingIpcRequests {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
        }
    }

    pub async fn register(&self, conn_instance: u64) -> (u64, oneshot::Receiver<serde_json::Value>) {
        let req_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert((conn_instance, req_id), tx);
        (req_id, rx)
    }

    pub async fn complete(&self, conn_instance: u64, req_id: u64, value: serde_json::Value) -> bool {
        if let Some(tx) = self.pending.lock().await.remove(&(conn_instance, req_id)) {
            let _ = tx.send(value);
            return true;
        }
        false
    }

    /// Cancel all waiters belonging to a closed Helper/APK connection instance.
    pub async fn drop_instance(&self, conn_instance: u64) {
        self.pending
            .lock()
            .await
            .retain(|(inst, _), _| *inst != conn_instance);
    }
}
