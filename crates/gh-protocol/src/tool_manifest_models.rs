//! 外部 MCP 规范工具清单（36 项）与设备资源模板（6 类）的数据模型定义。

use serde_json::Value;

/// 规范工具的执行归属分类模型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalToolOrigin {
    /// 控制器服务端直接处理的全局或 SSH 管理工具（3 项）。
    Server,
    /// 基础受管设备工具（21 项）。
    Device,
    /// 浏览器扩展受管工具（5 项）。
    Browser,
    /// 音乐与语音媒体工具（7 项）。
    Audio,
}

/// 单条外部 MCP 规范工具定义模型（内部点分名与外部下划线名一一对应）。
#[derive(Debug, Clone)]
pub struct CanonicalToolSpec {
    /// 内部协议点分名称（如 `device.get_status`、`music.search`）。
    pub internal_name: &'static str,
    /// 对外 MCP 暴露的下划线名称（如 `device_get_status`、`music_search`）。
    pub external_name: &'static str,
    /// 工具执行归属分类。
    pub origin: CanonicalToolOrigin,
    /// 中文功能描述。
    pub description: &'static str,
    /// 服务端风险分级（`read_only` / `interactive` / `system`）。
    pub risk_level: &'static str,
    /// 是否为只读工具（用于 `annotations.readOnlyHint`）。
    pub read_only: bool,
    /// 是否需要设备寻址字段 `device_id`（仅 `devices_list` 为 `false`）。
    pub addressed: bool,
    /// 基础参数 JSON Schema（未注入 `device_id` 前）。
    pub base_schema: Value,
}

/// 单类外部 MCP 设备资源定义模型（共 6 类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanonicalResourceSpec {
    /// 资源 URI 尾段（`status` / `audio` / `desktop` / `windows` / `processes` / `clipboard`）。
    pub suffix: &'static str,
    /// 中文资源名称。
    pub name: &'static str,
    /// 标准响应 MIME 类型（`application/json` / `image/jpeg` / `text/plain`）。
    pub mime_type: &'static str,
    /// 读取该资源所依赖的内部工具名称（`audio` 由音乐与朗读状态聚合）。
    pub backing_tool: &'static str,
}
