//! Running task inventory tracked in memory per connection (Stage 4 C01).

use std::collections::HashMap;
use std::sync::RwLock;

use gh_protocol::{RunningTask, TaskState};

#[derive(Default)]
pub struct TaskInventory {
    active: RwLock<HashMap<String, RunningTask>>,
}

impl TaskInventory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert(&self, task: RunningTask) {
        self.active
            .write()
            .expect("task inventory lock")
            .insert(task.task_id.clone(), task);
    }

    pub fn update_state(&self, task_id: &str, state: TaskState, step_index: i32) {
        let mut map = self.active.write().expect("task inventory lock");
        if let Some(t) = map.get_mut(task_id) {
            t.state = state;
            t.step_index = step_index;
        }
    }

    pub fn remove(&self, task_id: &str) {
        self.active.write().expect("task inventory lock").remove(task_id);
    }

    pub fn list(&self) -> Vec<RunningTask> {
        self.active
            .read()
            .expect("task inventory lock")
            .values()
            .cloned()
            .collect()
    }

    pub fn clear(&self) {
        self.active.write().expect("task inventory lock").clear();
    }
}
