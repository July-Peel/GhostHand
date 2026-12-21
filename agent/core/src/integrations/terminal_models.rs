//! 交互式终端会话状态与运行时进程句柄的数据模型定义（对齐 H02.4）。

use std::collections::HashMap;
use std::sync::RwLock;

use tokio::sync::mpsc;

use crate::integrations::terminal_pty::PtyControl;

/// 单个活跃终端会话的窗口尺寸元数据模型。
#[derive(Debug, Clone)]
pub struct TerminalSessionMeta {
    /// 终端会话唯一标识。
    pub session_id: String,
    /// 当前终端列数。
    pub cols: u16,
    /// 当前终端行数。
    pub rows: u16,
}

/// 终端进程运行句柄：用于向子进程标准输入写入数据并驱动优雅退出。
pub(crate) struct ActiveTerminalHandle {
    /// 会话窗口尺寸元数据。
    pub meta: TerminalSessionMeta,
    /// 指向子进程 stdin 写任务的异步通道（仅实际拉起子进程时为 `Some`）。
    pub stdin_tx: Option<mpsc::Sender<Vec<u8>>>,
    /// 关闭信号（丢弃或发送以立即终止子进程与读写任务）。
    pub kill_tx: Option<tokio::sync::oneshot::Sender<()>>,
    /// Process-group leader used for PTY resize and complete tree cleanup.
    pub pid: Option<u32>,
    /// Real pseudo-terminal control (absent when the session fell back to pipes).
    pub(crate) pty: Option<PtyControl>,
    /// 远端 SSH 终端所属连接代号（本地终端为空）。
    pub(crate) ssh_generation: Option<u64>,
    /// 远端 SSH 目标设备 ID（本地终端为空）。
    pub(crate) target_device_id: String,
    /// 远端终端复用通道（本地终端为空）。
    pub(crate) ssh_channel: Option<std::sync::Arc<crate::integrations::ssh_relay_models::PersistentSshChannel>>,
    /// 远端终端本地 `ssh` 客户端子进程句柄（用于取消时强制终止）。
    pub(crate) ssh_child: Option<std::sync::Arc<tokio::sync::Mutex<crate::integrations::terminal_pty::TerminalChild>>>,
}

/// Core 交互式终端会话生命周期管理器模型。
#[derive(Default)]
pub struct TerminalManager {
    /// 当前活跃终端会话表（按 `session_id` 索引）。
    pub(crate) sessions: RwLock<HashMap<String, ActiveTerminalHandle>>,
}
