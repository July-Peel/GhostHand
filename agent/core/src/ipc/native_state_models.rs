//! Core 原生客户端（Windows Helper / Android APK）IPC 运行时状态的数据模型定义（对齐 F02）。

use std::sync::{Arc, RwLock};

use gh_protocol::AudioState;
use tokio::sync::{mpsc, Notify};

use crate::ipc::requests::PendingIpcRequests;

/// 原生客户端当前在线状态与已协商能力快照模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeHelperSnapshot {
    /// 当前连接的单调递增实例代号（0 表示尚未连接）。
    pub instance_id: u64,
    /// 当前上报给控制端的 `helper_state`（`none` / `unavailable` / `ready`）。
    pub helper_state: String,
    /// 当前上报给控制端的 `desktop_state`（`headless` / `no_session` / `locked` / `unlocked` / `screen_off`）。
    pub desktop_state: String,
    /// 原生端版本号（如 Android APK 版本或 Windows Helper 版本）。
    pub version: String,
    /// Android 无障碍服务或 Windows 交互会话是否就绪。
    pub accessibility_ready: bool,
    /// 原生端是否声明支持音频播放控制。
    pub audio_ready: bool,
    /// 原生端是否声明支持 MCP 桌面/无障碍调用。
    pub mcp_ready: bool,
    /// 原生端是否声明支持浏览器扩展桥接。
    pub browser_bridge_ready: bool,
    /// 原生端在握手时明确声明支持的 JSON-RPC 运维方法集合（空表示兼容旧版握手）。
    pub supported_methods: Vec<String>,
    /// 原生端在握手时明确声明可执行的 MCP 工具集合（空表示兼容旧版握手，非空时严格按清单过滤能力上报）。
    pub supported_tools: Vec<String>,
    /// 最近一次收到原生心跳的毫秒时间戳。
    pub last_heartbeat_ms: i64,
}

/// Core 进程内长期持有的原生 IPC 连接状态、单写者出站通道与待完成请求回收管理器模型。
pub struct NativeHelperBridge {
    /// 受读写锁保护的原生客户端当前状态快照。
    pub(crate) state: RwLock<NativeHelperSnapshot>,
    /// 当前活跃原生实例的单写者 JSON-RPC 行发送通道（绑定实例 ID 防误发给旧连接）。
    pub(crate) outbound: RwLock<Option<(u64, mpsc::Sender<String>)>>,
    /// 状态变更通知器（供 `exchange.rs` 立即向控制端推送 `state.update` 与 `caps.report`）。
    pub(crate) state_notify: Arc<Notify>,
    /// 按连接实例 ID 隔离的待完成 IPC 请求表（断线时批量回收）。
    pub(crate) pending: PendingIpcRequests,
    pub(crate) music_events: tokio::sync::watch::Sender<Option<(u64, AudioState)>>,
    pub(crate) speech_events: tokio::sync::watch::Sender<Option<(u64, AudioState)>>,
    pub(crate) overlay: tokio::sync::watch::Sender<Option<gh_protocol::TaskOverlay>>,
    pub(crate) online: tokio::sync::watch::Sender<bool>,
    pub(crate) controls: tokio::sync::broadcast::Sender<(u64, gh_protocol::OverlayControl)>,
    /// 唤醒 Windows Helper 监管协程立即重检桌面会话（收到会话切换、电源恢复或 RDP 解锁事件时触发）。
    pub(crate) helper_wake: Arc<Notify>,
    /// 请求 Windows Helper 监管协程立即重启执行器进程。
    pub(crate) helper_restart: Arc<Notify>,
}
