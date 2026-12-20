//! Running task inventory tracked in memory per connection (Stage 4 C01).

use std::collections::HashMap;
use std::sync::RwLock;

use gh_protocol::{RunningTask, TaskState};

#[derive(Default)]
pub struct TaskInventory {
    active: RwLock<HashMap<String, RunningTask>>,
    deadlines: RwLock<HashMap<String, i64>>,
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

    pub(crate) fn begin(&self, id: &str, expires: i64) {
        self.deadlines
            .write()
            .expect("deadline lock")
            .insert(id.into(), expires);
        self.upsert(RunningTask {
            task_id: id.into(),
            state: TaskState::Running,
            step_index: 0,
        });
    }

    pub(crate) fn deadline(&self, id: &str) -> Option<i64> {
        self.deadlines.read().ok()?.get(id).copied()
    }

    pub(crate) fn running(&self, id: &str) -> bool {
        self.deadline(id)
            .is_some_and(|t| t > gh_protocol::now_unix_ms())
            && self
                .active
                .read()
                .is_ok_and(|map| map.get(id).is_some_and(|t| t.state == TaskState::Running))
    }

    pub fn remove(&self, task_id: &str) {
        self.deadlines
            .write()
            .expect("deadline lock")
            .remove(task_id);
        self.active
            .write()
            .expect("task inventory lock")
            .remove(task_id);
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
        self.deadlines.write().expect("deadline lock").clear();
        self.active.write().expect("task inventory lock").clear();
    }
}
