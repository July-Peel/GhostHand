//! 节点配对失败限流逻辑实现（对齐 Go `agents/service.go::isPairBlocked / recordPairFailure`）。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::agents::pair_limit_models::{PairRateLimiter, PairRateLimiterWindow};

/// 配对失败限流窗口长度（60 秒）。
pub const PAIR_LIMIT_WINDOW: Duration = Duration::from_secs(60);

/// 单个来源在单窗口内允许的最大配对失败次数。
pub const PAIR_MAX_PER_SOURCE: u32 = 10;

/// 全部来源在单窗口内允许的最大配对失败总次数。
pub const PAIR_MAX_GLOBAL: u32 = 60;

/// 单窗口内最多跟踪的不同来源条目数，防止内存无界增长。
const PAIR_MAX_TRACKED_SOURCES: usize = 4096;

impl Default for PairRateLimiter {
    /// 创建默认配对失败限流器实例。
    fn default() -> Self {
        Self::new()
    }
}

impl PairRateLimiter {
    /// 初始化一个新的配对失败限流器。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(PairRateLimiterWindow {
                started_at: Instant::now(),
                total_failures: 0,
                per_source: HashMap::new(),
            }),
        }
    }

    /// Count in-flight requests against both limits before starting asynchronous verification.
    pub(crate) fn reserve<'a>(&'a self, source: &'a str) -> Option<PairReservation<'a>> {
        let mut window = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        reset_if_expired(&mut window, Instant::now());
        if window.total_failures >= PAIR_MAX_GLOBAL
            || window.per_source.get(source).copied().unwrap_or(0) >= PAIR_MAX_PER_SOURCE
        {
            return None;
        }
        window.total_failures += 1;
        *window.per_source.entry(source.to_owned()).or_default() += 1;
        Some(PairReservation {
            limiter: self,
            source,
            start: window.started_at,
        })
    }

    /// 检查指定来源当前是否被配对限流策略拦截。
    pub fn is_blocked(&self, source: &str) -> bool {
        self.is_blocked_at(source, Instant::now())
    }

    /// 按指定时间点检查来源是否超限，超过窗口时间自动重置计数。
    pub fn is_blocked_at(&self, source: &str, now: Instant) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        reset_if_expired(&mut guard, now);
        if guard.total_failures >= PAIR_MAX_GLOBAL {
            return true;
        }
        guard.per_source.get(source).copied().unwrap_or(0) >= PAIR_MAX_PER_SOURCE
    }

    /// 记录一次配对鉴权失败事件，增加全局和来源维度计数。
    pub fn record_failure(&self, source: &str) {
        self.record_failure_at(source, Instant::now());
    }

    /// 按指定时间点记录一次配对失败，超过容量上限时仅累加全局计数避免 OOM。
    pub fn record_failure_at(&self, source: &str, now: Instant) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        reset_if_expired(&mut guard, now);
        guard.total_failures = guard.total_failures.saturating_add(1);
        if let Some(count) = guard.per_source.get_mut(source) {
            *count = count.saturating_add(1);
        } else if guard.per_source.len() < PAIR_MAX_TRACKED_SOURCES {
            guard.per_source.insert(source.to_owned(), 1);
        }
    }
}

/// Invalid keys and cancelled requests consume their reservation for this window.
pub(crate) struct PairReservation<'a> {
    limiter: &'a PairRateLimiter,
    source: &'a str,
    start: Instant,
}

impl PairReservation<'_> {
    pub(crate) fn refund(self) {
        let mut window = self.limiter.inner.lock().unwrap_or_else(|e| e.into_inner());
        if window.started_at != self.start {
            return;
        }
        window.total_failures = window.total_failures.saturating_sub(1);
        if let Some(count) = window.per_source.get_mut(self.source) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                window.per_source.remove(self.source);
            }
        }
    }
}

/// 判断限流窗口是否过期，过期时清空历史计数。
fn reset_if_expired(window: &mut PairRateLimiterWindow, now: Instant) {
    if now.saturating_duration_since(window.started_at) >= PAIR_LIMIT_WINDOW {
        window.started_at = now;
        window.total_failures = 0;
        window.per_source.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证单来源 10 次拦截、全局 60 次拦截以及 60 秒窗口自动复位。
    #[test]
    fn limiter_enforces_per_source_global_and_window_reset() {
        let limiter = PairRateLimiter::new();
        let start = Instant::now();
        for _ in 0..PAIR_MAX_PER_SOURCE {
            assert!(!limiter.is_blocked_at("10.0.0.1", start));
            limiter.record_failure_at("10.0.0.1", start);
        }
        assert!(limiter.is_blocked_at("10.0.0.1", start));
        assert!(!limiter.is_blocked_at("10.0.0.2", start));

        for idx in 2..=7 {
            let ip = format!("10.0.0.{idx}");
            for _ in 0..9 {
                limiter.record_failure_at(&ip, start);
            }
        }
        assert!(limiter.is_blocked_at("10.0.0.99", start));

        let after = start + PAIR_LIMIT_WINDOW;
        assert!(!limiter.is_blocked_at("10.0.0.1", after));
        assert!(!limiter.is_blocked_at("10.0.0.99", after));
    }
}
