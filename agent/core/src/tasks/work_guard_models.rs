//! Core 活跃工作计数与空闲资源释放守卫的数据模型定义（对齐 Go `power_governor.go`）。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct ActiveWorkCounter {
    pub(crate) inner: Mutex<WorkState>,
}

#[derive(Debug)]
pub(crate) struct WorkState {
    pub active: usize,
    pub power: PowerState,
    pub idle_since: Option<Instant>,
    pub cooldown: Duration,
}

impl Default for ActiveWorkCounter {
    fn default() -> Self {
        Self {
            inner: Mutex::new(WorkState {
                active: 0,
                power: PowerState::Idle,
                idle_since: None,
                cooldown: Duration::from_secs(20),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerState {
    Active,
    Cooldown,
    Idle,
    Stopping,
}

/// 基于 RAII 自动释放活跃工作计数的守卫句柄模型。
#[derive(Debug)]
pub struct WorkGuard {
    /// 指向所属活跃工作计数器的共享引用。
    pub(crate) counter: Arc<ActiveWorkCounter>,
}
