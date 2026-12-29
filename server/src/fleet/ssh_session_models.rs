//! SSH 受管会话状态机、传输模式（直连 / 宿主节点代理）与重连结果的数据模型定义（对齐 Doc 08 §3）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use gh_protocol::SshSessionPhase;
use serde::Serialize;

/// SSH 受管设备的底层连接承载模式枚举。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshTransportMode {
    /// 控制器直接通过 OpenSSH 客户端建立已认证会话。
    Direct,
    /// 通过已在线的 GhostHand 宿主节点转发 SSH 会话。
    HostAgent {
        /// 托管宿主设备的 26 位 ULID。
        host_agent_id: String,
        host_conn_gen: u64,
        attempt_id: String,
    },
}

/// 控制器内存中维护的单个活跃 SSH 会话记录模型（按 `generation` 严格隔离旧代结果）。
#[derive(Debug, Clone)]
pub struct SshSessionRecord {
    /// SSH 受管设备 ID。
    pub device_id: String,
    /// 单调递增的连接代号，用于隔离迟到回调与重连会话。
    pub generation: u64,
    /// 当前 SSH 会话状态阶段。
    pub phase: SshSessionPhase,
    /// 目标主机地址。
    pub host: String,
    /// 目标端口。
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// 认证方式（`password` / `private_key`）。
    pub auth_kind: String,
    /// 已校验通过的标准 OpenSSH `known_hosts` 公钥行（直连模式使用）。
    pub known_host_line: String,
    /// 连接承载模式（直连或宿主节点代理）。
    pub mode: SshTransportMode,
    /// 已校验的规范化 `SHA256:...` 主机公钥指纹。
    pub host_key_fp: String,
    /// 探测到的远端操作系统版本。
    pub os_version: String,
    /// 探测到的远端 CPU 架构。
    pub arch: String,
    /// 建立连接的 Unix 毫秒时间戳。
    pub connected_at: i64,
    /// 空闲时间使用单调时钟，只统计本代连接的实际操作。
    pub(crate) last_activity: Instant,
    pub(crate) in_flight: usize,
    pub(crate) cancelled: tokio_util::sync::CancellationToken,
}

/// SSH 重连 API 与 MCP `ssh_connect` 工具返回的结果模型。
#[derive(Debug, Clone, Serialize)]
pub struct SshReconnectOutcome {
    /// 目标 SSH 受管设备 ID。
    pub device_id: String,
    /// 本次建立的连接代号。
    pub generation: u64,
    /// 实际使用的连接模式（`direct` 或 `host_agent`）。
    pub mode: String,
    /// 连接后状态（`online` 或 `offline`）。
    pub conn_state: String,
    /// 细粒度 SSH 会话阶段（`ready` / `awaiting_host_key` / `connecting`）。
    pub phase: String,
    /// 已验证的主机指纹。
    pub host_key_fp: String,
    /// 远端系统版本摘要。
    pub os_version: String,
    /// 远端 CPU 架构。
    pub arch: String,
    /// 人类可读的结果描述。
    pub message: String,
}

/// 直连 SSH 复用的持久 SFTP 子系统会话条目。
pub(crate) struct DirectSftpEntry {
    pub(crate) generation: u64,
    pub(crate) session: gh_files::RemoteSession,
    pub(crate) last_used: Instant,
}

/// 控制器全局 SSH 会话表管理器模型。
#[derive(Default)]
pub struct SshSessionManager {
    /// 按 `device_id` 索引的活跃 SSH 会话集合。
    pub(crate) sessions: RwLock<HashMap<String, SshSessionRecord>>,
    /// 单调递增的连接代号计数器。
    pub(crate) next_gen: AtomicU64,
    pub(crate) operations:std::sync::Mutex<HashMap<String,std::sync::Weak<tokio::sync::Mutex<()>>>>,
    /// 直连模式复用的持久 SFTP 会话池（按 `device_id` 隔离，连接变更或断连时立即回收）。
    pub(crate) sftp_sessions: RwLock<HashMap<String, Arc<tokio::sync::Mutex<Option<DirectSftpEntry>>>>>,
}

/// Only the uniquely created directory belongs to this attempt.
pub struct ServerSshTempDir {
    pub dir: PathBuf,
}

/// 控制器直连 SSH 执行远程工具或交互终端时所需的已校验运行上下文模型（随 `Drop` 自动销毁临时凭据目录）。
pub struct DirectSshLaunchContext {
    /// 目标 SSH 主机地址。
    pub host: String,
    /// 目标 SSH 端口。
    pub port: u16,
    /// 目标登录用户名。
    pub username: String,
    /// 认证方式（`password` / `private_key`）。
    pub auth_kind: String,
    /// 已验证的远端系统版本摘要。
    pub os_version: String,
    /// 已验证的远端架构名称。
    pub arch: String,
    /// 已校验的规范化主机指纹。
    pub host_key_fp: String,
    /// 独立隔离的临时凭据目录守卫。
    pub temp_dir: ServerSshTempDir,
    /// 临时 `known_hosts` 文件路径。
    pub known_hosts: PathBuf,
    /// 临时私钥文件路径（仅私钥认证模式存在）。
    pub key_file: Option<PathBuf>,
    /// 临时 `SSH_ASKPASS` 脚本路径（仅密码认证模式存在）。
    pub askpass_file: Option<PathBuf>,
    /// 仅存于内存、通过 `GH_SSH_ASKPASS_SECRET` 传递给子进程的密码（私钥模式为空）。
    pub askpass_secret: String,
}

/// SSH 凭据表的单行读取结果：host、port、username、auth_kind、密文、宿主节点 ID 与已登记主机指纹。
pub type SshCredentialRow = (String, i64, String, String, Vec<u8>, String, String);
