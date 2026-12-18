//! Task pause/resume/cancel signaling and per-task cancellation tokens.

use std::collections::HashMap;
use std::sync::RwLock;

use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlSignal {
    Run,
    Paused,
    Cancelled,
}

#[derive(Default)]
pub struct TaskControlHub {
    signals: RwLock<HashMap<String, watch::Sender<ControlSignal>>>,
}

impl TaskControlHub {
    pub fn register(&self, task_id: &str) -> watch::Receiver<ControlSignal> {
        let (tx, rx) = watch::channel(ControlSignal::Run);
        self.signals
            .write()
            .expect("task control lock")
            .insert(task_id.to_owned(), tx);
        rx
    }

    pub fn set_signal(&self, task_id: &str, signal: ControlSignal) -> bool {
        if let Some(tx) = self.signals.read().expect("task control lock").get(task_id) {
            let _ = tx.send(signal);
            return true;
        }
        false
    }

    pub fn cancel_all(&self) {
        for tx in self.signals.read().expect("task control lock").values() {
            let _ = tx.send(ControlSignal::Cancelled);
        }
    }

    pub fn remove(&self, task_id: &str) {
        self.signals.write().expect("task control lock").remove(task_id);
    }
}
