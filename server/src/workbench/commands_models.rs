//! 统一快捷指令表的数据模型定义（单一数据源，供设备列表与聊天解析共同引用）。

use gh_protocol::Lane;

/// 单条内置快捷指令的规范定义模型。
#[derive(Debug, Clone, Copy)]
pub struct UnifiedQuickCommand {
    /// 与 Go 1.0 对齐的主斜杠名称（如 `/battery`、`/info`、`/screenshot`）。
    pub slash: &'static str,
    /// 兼容 2.0 新增的斜杠别名列表（如 `/status`、`/screen`）。
    pub slash_aliases: &'static [&'static str],
    /// 与 Go 1.0 对齐的主展示中文标题（如 `查电量`、`查设备信息`、`截图`）。
    pub title: &'static str,
    /// 兼容旧版或前端文案的中文标题别名列表。
    pub title_aliases: &'static [&'static str],
    /// 对应的节点任务能力标识（如 `device.battery`）。
    pub capability: &'static str,
    /// 任务开始步骤说明文本。
    pub step: &'static str,
    /// 执行通道（`Bg` 后台或 `Ui` 前台）。
    pub lane: Lane,
}
