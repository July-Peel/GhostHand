//! 节点配对失败限流器的数据模型定义。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

/// 配对失败限流窗口内的内部计数状态模型。
#[derive(Debug)]
pub(crate) struct PairRateLimiterWindow {
    /// 当前计数窗口的起始时间。
    pub(crate) started_at: Instant,
    /// 当前窗口内全部来源的失败总次数。
    pub(crate) total_failures: u32,
    /// 当前窗口内各来源 IP 的失败次数映射。
    pub(crate) per_source: HashMap<String, u32>,
}

/// 节点配对接口按来源和全局维度限流的线程安全状态模型。
#[derive(Debug)]
pub struct PairRateLimiter {
    /// 受互斥锁保护的窗口计数状态。
    pub(crate) inner: Mutex<PairRateLimiterWindow>,
}
