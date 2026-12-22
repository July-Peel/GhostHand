//! Core 活跃工作计数器的 RAII 守卫与空闲状态检测实现。

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::tasks::work_guard_models::{ActiveWorkCounter, PowerState, WorkGuard};

impl ActiveWorkCounter {
    /// 创建新的活跃工作计数器。
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 获取一个 RAII 工作守卫，递增活跃计数；守卫离开作用域时无论正常返回、报错还是取消均自动递减。
    pub fn acquire(self: &Arc<Self>) -> WorkGuard {
        let mut state = self.inner.lock().expect("work counter");
        state.active += 1;
        state.idle_since = None;
        if state.power != PowerState::Stopping {
            state.power = PowerState::Active;
        }
        WorkGuard {
            counter: Arc::clone(self),
        }
    }

    pub fn count(&self) -> usize {
        self.inner.lock().expect("work counter").active
    }

    pub fn is_idle(&self) -> bool {
        self.count() == 0
    }

    pub fn state(&self) -> PowerState {
        self.inner.lock().expect("work counter").power
    }

    pub fn set_cooldown_ms(&self, ms: i64) {
        self.inner.lock().expect("work counter").cooldown =
            Duration::from_millis(ms.clamp(0, 300_000) as u64);
    }

    /// The last release and the next acquire must be serialized with the transition to idle.
    pub fn tick(&self) -> bool {
        let mut state = self.inner.lock().expect("work counter");
        if state.active == 0
            && state.power == PowerState::Cooldown
            && state
                .idle_since
                .is_some_and(|at| at.elapsed() >= state.cooldown)
        {
            state.power = PowerState::Idle;
            state.idle_since = None;
            return true;
        }
        false
    }

    pub fn stop(&self) {
        self.inner.lock().expect("work counter").power = PowerState::Stopping;
    }
}

impl Drop for WorkGuard {
    fn drop(&mut self) {
        let mut state = self.counter.inner.lock().expect("work counter");
        state.active -= 1;
        if state.active == 0 && state.power != PowerState::Stopping {
            state.idle_since = Some(Instant::now());
            state.power = PowerState::Cooldown;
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
