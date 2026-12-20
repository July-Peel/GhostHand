//! 浏览器 SSE 事件回放模块的数据模型定义。

/// 数据库 `browser_events` 表的单条事件记录模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserEventRow {
    /// 数据库自增事件游标 ID。
    pub id: i64,
    /// 关联的设备标识。
    pub device_id: String,
    /// 事件类型名称（默认 `device.changed`）。
    pub event_type: String,
    /// JSON 格式的事件载荷字符串。
    pub payload_json: String,
}

/// 数据库 `browser_events` 表的当前保留游标窗口模型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventWindow {
    /// 窗口内最小事件 ID（空表时为 0）。
    pub oldest: i64,
    /// 窗口内最大事件 ID（空表时为 0）。
    pub latest: i64,
}
