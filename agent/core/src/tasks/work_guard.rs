//! Core 活跃工作计数器的 RAII 守卫与空闲状态检测实现。

use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};
use std::sync::Arc;

use crate::tasks::work_guard_models::{ActiveWorkCounter, PowerState, WorkGuard};

impl ActiveWorkCounter {
    /// 创建新的活跃工作计数器。
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 获取一个 RAII 工作守卫，递增活跃计数；守卫离开作用域时无论正常返回、报错还是取消均自动递减。
    pub fn acquire(self: &Arc<Self>) -> WorkGuard {
        self.active.fetch_add(1, Ordering::AcqRel);
        self.power_state.store(0, Ordering::Release);
        WorkGuard {
            counter: Arc::clone(self),
        }
    }

    /// 读取当前活跃任务数量。
    pub fn count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    /// 判断节点当前是否处于完全空闲状态。
    pub fn is_idle(&self) -> bool {
        self.count() == 0
    }

    pub fn state(&self) -> PowerState {
        match self.power_state.load(Ordering::Acquire) { 0 => PowerState::Active, 1 => PowerState::Cooldown, 2 => PowerState::Idle, _ => PowerState::Stopping }
    }

    pub fn set_cooldown_ms(&self, ms: i64) { self.cooldown_ms.store(ms.clamp(0, 300_000), Ordering::Release); }

    /// Advance cooldown/idle state. Callers can use the returned boolean to run
    /// idempotent resource pruning once per cooldown transition.
    pub fn tick(&self) -> bool {
        if self.count() != 0 || self.state() == PowerState::Stopping { return false; }
        let since = self.idle_since_ms.load(Ordering::Acquire);
        if self.state() == PowerState::Cooldown && since > 0 {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default();
            if now.saturating_sub(since) >= self.cooldown_ms.load(Ordering::Acquire) {
                self.power_state.store(2, Ordering::Release);
                return true;
            }
        }
        false
    }

    pub fn stop(&self) { self.power_state.store(3, Ordering::Release); }
}

impl Drop for WorkGuard {
    /// 离开作用域时安全递减活跃工作计数，避免异常或取消导致永久占用。
    fn drop(&mut self) {
        let previous = self.counter.active.fetch_sub(1, Ordering::AcqRel);
        if previous == 1 {
            self.counter.idle_since_ms.store(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default(), Ordering::Release);
            self.counter.power_state.store(1, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验工作守卫在嵌套与释放后准确归零。
    #[test]
    fn work_guard_tracks_active_and_returns_to_idle() {
        let counter = ActiveWorkCounter::new();
        assert!(counter.is_idle());
        {
            let _g1 = counter.acquire();
            assert_eq!(counter.count(), 1);
            let _g2 = counter.acquire();
            assert_eq!(counter.count(), 2);
        }
        assert!(counter.is_idle());
    }
}
