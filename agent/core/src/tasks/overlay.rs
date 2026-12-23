use gh_protocol::{
    OverlayControl, RunningTask, TaskAssignment, TaskDisplay, TaskOverlay, TaskState,
};
use tokio::sync::watch;

/// Android has one task bar. Restore the previous task when the latest one ends.
pub(crate) struct TaskBar<'a> {
    active: Vec<TaskDisplay>,
    output: &'a watch::Sender<Option<TaskOverlay>>,
}

impl<'a> TaskBar<'a> {
    pub fn new(output: &'a watch::Sender<Option<TaskOverlay>>) -> Self {
        Self {
            active: Vec::new(),
            output,
        }
    }

    fn publish(&self, display: TaskDisplay, visible: bool) {
        self.output
            .send_replace(Some(TaskOverlay { display, visible }));
    }

    pub fn restore(&mut self, tasks: &[RunningTask]) {
        for task in tasks {
            self.active.push(TaskDisplay {
                task_id: task.task_id.clone(),
                title: "正在执行任务".into(),
                step_index: task.step_index,
                step_total: 0,
                step_name: String::new(),
                state: task.state,
            });
        }
        if let Some(task) = self.active.last() {
            self.publish(task.clone(), true);
        }
    }

    pub fn begin(&mut self, task: &TaskAssignment) {
        if self.active.iter().any(|d| d.task_id == task.task_id) {
            return;
        }
        let display = TaskDisplay {
            task_id: task.task_id.clone(),
            title: if task.title.trim().is_empty() {
                "正在执行任务".into()
            } else {
                task.title.clone()
            },
            step_name: String::new(),
            step_index: 0,
            step_total: 0,
            state: TaskState::Running,
        };
        self.publish(display.clone(), true);
        self.active.push(display);
    }

    pub fn step(&mut self, mut display: TaskDisplay) {
        let Some(index) = self
            .active
            .iter()
            .position(|d| d.task_id == display.task_id)
        else {
            return;
        };
        let previous = self.active.remove(index);
        if display.title.is_empty() {
            display.title = previous.title;
        }
        self.publish(display.clone(), true);
        self.active.push(display);
    }

    pub fn state(&mut self, id: &str, state: TaskState) {
        if let Some(task) = self.active.iter_mut().find(|d| d.task_id == id) {
            task.state = state;
            if let Some(current) = self.active.last().filter(|d| d.task_id == id) {
                self.publish(current.clone(), true);
            }
        }
    }

    pub fn finish(&mut self, id: &str, state: TaskState) {
        let Some(index) = self.active.iter().position(|d| d.task_id == id) else {
            return;
        };
        let mut ended = self.active.remove(index);
        if index != self.active.len() {
            return;
        }
        if let Some(next) = self.active.last() {
            self.publish(next.clone(), true);
        } else {
            ended.state = state;
            self.publish(ended, false);
        }
    }

    pub fn control(&self, control: &OverlayControl) -> Option<TaskState> {
        let task = self.active.last()?;
        if task.task_id != control.task.task_id {
            return None;
        }
        match (control.action.as_str(), task.state) {
            ("pause", TaskState::Running | TaskState::WaitingUser) => Some(TaskState::Paused),
            ("resume", TaskState::Paused) => Some(TaskState::Running),
            ("cancel", _) => Some(TaskState::Cancelled),
            _ => None,
        }
    }
}

impl Drop for TaskBar<'_> {
    fn drop(&mut self) {
        if let Some(mut task) = self.active.pop() {
            task.state = TaskState::Unknown;
            self.publish(task, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gh_protocol::{Lane, TaskRef};

    #[test]
    fn task_switch_controls_and_disconnect() {
        let (output, _) = watch::channel(None);
        let mut bar = TaskBar::new(&output);
        let mut task = TaskAssignment {
            task_id: "one".into(),
            title: "title".into(),
            lane: Lane::Ui,
            capability: gh_protocol::BRAIN_TASK_CAPABILITY.into(),
            expires_at: i64::MAX,
        };
        let control = |action: &str| OverlayControl {
            task: TaskRef {
                task_id: "one".into(),
            },
            action: action.into(),
        };
        bar.begin(&task);
        let mut step = output.borrow().as_ref().unwrap().display.clone();
        step.step_index = 2;
        step.step_name = "second".into();
        bar.step(step);
        bar.begin(&task);
        task.task_id = "two".into();
        bar.begin(&task);
        assert_eq!(bar.control(&control("cancel")), None);
        bar.finish("two", TaskState::Succeeded);
        assert_eq!(output.borrow().as_ref().unwrap().display.step_index, 2);
        assert_eq!(bar.control(&control("pause")), Some(TaskState::Paused));
        bar.state("one", TaskState::Paused);
        assert_eq!(bar.control(&control("resume")), Some(TaskState::Running));
        assert_eq!(bar.control(&control("cancel")), Some(TaskState::Cancelled));
        drop(bar);
        assert!(!output.borrow().as_ref().unwrap().visible);
    }
}
