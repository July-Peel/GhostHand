//! 服务端节点心跳周期协商与状态校验的数据模型定义。

use std::time::Duration;

/// 服务端为单条节点连接协商出的心跳与失联超时策略模型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeartbeatNegotiation {
    /// 当前生效的心跳间隔（秒）。
    pub heartbeat_sec: i32,
    /// 允许节点动态调节的最大心跳上限（秒）。
    pub heartbeat_max_sec: i32,
    /// 超过该时间未收到帧时将设备标记为 `unstable`。
    pub unstable_after: Duration,
    /// 超过该时间未收到帧时判定心跳超时并断开连接。
    pub offline_after: Duration,
}
