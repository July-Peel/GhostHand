//! Core SSH 代理中转会话表与已认证远程目标状态的数据模型定义（对齐 Doc 08 第 3 节）。

use std::collections::HashMap;
use std::sync::RwLock;

use gh_protocol::SshSessionPhase;

/// Core 内存中维护的单台受管 SSH 远程目标会话状态模型（按 `generation` 严格隔离旧代调用）。
#[derive(Clone)]
pub struct CoreSshTargetSession {
    /// 目标 SSH 受管设备 ID。
    pub ssh_device_id: String,
    /// 当前会话代号（每次重连单调递增，防止迟到结果污染新连接）。
    pub generation: u64,
    /// 目标主机名或 IP。
    pub host: String,
    /// 目标 SSH 端口。
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// 认证方式（`password` / `private_key`）。
    pub auth_kind: String,
    /// 内存持有的解密凭据（绝不序列化、绝不输出到日志或错误文本）。
    pub secret: String,
    /// 已校验通过并写入临时 `known_hosts` 的标准 OpenSSH 密钥行。
    pub known_host_line: String,
    /// 规范化后的 `SHA256:...` 主机公钥指纹。
    pub host_key_fp: String,
    /// 探测到的远端操作系统版本。
    pub os_version: String,
    /// 探测到的远端 CPU 架构。
    pub arch: String,
    /// 当前会话生命周期阶段。
    pub phase: SshSessionPhase,
}

/// Core 侧多目标 SSH 代理中转管理器模型（严禁代理任何 TCPing 或主机资源探针）。
#[derive(Default)]
pub struct CoreSshRelayManager {
    /// 按 `ssh_device_id` 索引的活跃远程 SSH 目标会话表。
    pub(crate) sessions: RwLock<HashMap<String, CoreSshTargetSession>>,
    /// 单调递增的会话代号生成器。
    pub(crate) next_gen: std::sync::atomic::AtomicU64,
}
