//! Dual-isolated IPC request router (`(connection_instance_id, request_id)`) so late replies
//! from a previous Helper/APK connection can never resolve a newer in-flight call (Stage 4 C02).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use std::sync::Mutex;
use tokio::sync::oneshot;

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

    pub async fn register(
        &self,
        conn_instance: u64,
    ) -> (u64, oneshot::Receiver<serde_json::Value>) {
        self.register_now(conn_instance)
    }

    pub(crate) fn register_now(
        &self,
        conn_instance: u64,
    ) -> (u64, oneshot::Receiver<serde_json::Value>) {
        let req_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .expect("pending IPC lock")
            .insert((conn_instance, req_id), tx);
        (req_id, rx)
    }

    pub async fn complete(
        &self,
        conn_instance: u64,
        req_id: u64,
        value: serde_json::Value,
    ) -> bool {
        self.resolve(conn_instance, req_id, value)
    }

    pub(crate) fn resolve(&self, instance: u64, id: u64, value: serde_json::Value) -> bool {
        let sender = self
            .pending
            .lock()
            .expect("pending IPC lock")
            .remove(&(instance, id));
        sender.is_some_and(|tx| tx.send(value).is_ok())
    }

    pub(crate) fn guard(&self, instance: u64, id: u64) -> RequestGuard<'_> {
        RequestGuard {
            requests: self,
            key: (instance, id),
        }
    }

    pub(crate) fn clear_instance(&self, instance: u64) {
        self.pending
            .lock()
            .expect("pending IPC lock")
            .retain(|(owner, _), _| *owner != instance);
    }

    /// Cancel all waiters belonging to a closed Helper/APK connection instance.
    pub async fn drop_instance(&self, conn_instance: u64) {
        self.clear_instance(conn_instance);
    }
}

pub(crate) struct RequestGuard<'a> {
    requests: &'a PendingIpcRequests,
    key: (u64, u64),
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        self.requests
            .pending
            .lock()
            .expect("pending IPC lock")
            .remove(&self.key);
    }
}
