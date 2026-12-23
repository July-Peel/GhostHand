//! Windows 浏览器扩展状态与本地扩展包解包结果的数据模型定义。

use std::path::PathBuf;

use serde::Serialize;

/// 浏览器扩展桥接状态摘要模型（仅 Windows 桌面端使用）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct BrowserExtensionStatus {
    /// 浏览器扩展桥接是否已连接。
    pub connected: bool,
    /// 当前活跃标签页数量。
    pub active_tabs: usize,
}

/// Windows 本地 Chrome/Edge 扩展解包落盘后的路径信息模型。
#[derive(Debug, Clone)]
pub struct UnpackedBrowserBundle {
    /// 解包后的扩展目录绝对路径（如 `C:\ProgramData\GhostHand\chrome-extension\1.0.0`）。
    pub extension_dir: PathBuf,
    /// Native Messaging Host 清单文件绝对路径（如 `C:\ProgramData\GhostHand\chrome-extension\com.ghosthand.nativemessage.json`）。
    pub manifest_path: PathBuf,
}
