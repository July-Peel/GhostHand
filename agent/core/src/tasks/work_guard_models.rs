//! Core 活跃工作计数与空闲资源释放守卫的数据模型定义（对齐 Go `power_governor.go`）。

use std::sync::atomic::{AtomicI64, AtomicU8, AtomicUsize};
use std::sync::Arc;

/// 跟踪当前节点上正在执行的长时工作数量的线程安全计数器模型。
#[derive(Debug)]
pub struct ActiveWorkCounter {
    /// 当前活跃工作计数。
    pub(crate) active: AtomicUsize,
    /// Active/cooldown/idle/stopping state encoded for lock-free reads.
    pub(crate) power_state: AtomicU8,
    /// Unix milliseconds at which the last active guard was released.
    pub(crate) idle_since_ms: AtomicI64,
    /// Cooldown duration before idle resource pruning.
    pub(crate) cooldown_ms: AtomicI64,
}

impl Default for ActiveWorkCounter {
    fn default() -> Self {
        Self { active: AtomicUsize::new(0), power_state: AtomicU8::new(2), idle_since_ms: AtomicI64::new(0), cooldown_ms: AtomicI64::new(20_000) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerState { Active, Cooldown, Idle, Stopping }

/// 基于 RAII 自动释放活跃工作计数的守卫句柄模型。
#[derive(Debug)]
pub struct WorkGuard {
    /// 指向所属活跃工作计数器的共享引用。
    pub(crate) counter: Arc<ActiveWorkCounter>,
}
