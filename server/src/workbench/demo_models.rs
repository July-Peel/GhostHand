//! 演示设备播种与模拟任务推进的数据模型定义。

/// 单个内置演示设备的静态规格模型。
#[derive(Debug, Clone, Copy)]
pub struct DemoDeviceSpec {
    /// 演示设备唯一标识（对齐 Go `demo-*`）。
    pub id: &'static str,
    /// 演示设备展示名称。
    pub name: &'static str,
    /// 平台名称（`windows` / `android` / `linux`）。
    pub platform: &'static str,
    /// 指令集架构（`amd64` / `arm64`）。
    pub arch: &'static str,
    /// 操作系统版本描述。
    pub os_version: &'static str,
    /// 所属分组名称。
    pub group_name: &'static str,
    /// 在线连接状态（`online` / `offline`）。
    pub conn_state: &'static str,
    /// 原生辅助组件状态。
    pub helper_state: &'static str,
    /// 桌面会话状态。
    pub desktop_state: &'static str,
    /// 模拟电量百分比。
    pub battery_pct: Option<i32>,
    /// 模拟充电状态。
    pub charging: Option<bool>,
    /// 最近在线时间偏移毫秒数。
    pub age_ms: i64,
    /// 首次播种时写入的系统欢迎消息。
    pub welcome_text: &'static str,
}

/// 到达调度时间点的演示任务记录模型。
#[derive(Debug, Clone)]
pub(crate) struct DueDemoTask {
    /// 任务唯一标识。
    pub(crate) id: String,
    /// 所属演示设备标识。
    pub(crate) device_id: String,
    /// 当前任务状态（`queued` / `running`）。
    pub(crate) state: String,
    /// 快捷命令能力名。
    pub(crate) capability: String,
    /// 当前步骤序号。
    pub(crate) step_index: i64,
    /// 任务排队有效期毫秒时间戳。
    pub(crate) expires_at: i64,
    /// 演示设备当前连接状态。
    pub(crate) conn_state: String,
    /// 演示设备系统版本。
    pub(crate) os_version: String,
    /// 演示设备架构。
    pub(crate) arch: String,
    /// 演示设备电量。
    pub(crate) battery_pct: Option<i32>,
    /// 演示设备充电状态。
    pub(crate) charging: Option<bool>,
    /// 演示设备桌面状态。
    pub(crate) desktop_state: String,
}
