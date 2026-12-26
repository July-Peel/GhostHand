//! Core SSH 代理中转会话表与已认证远程目标状态的数据模型定义（对齐 Doc 08 第 3 节）。

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::Instant;

use gh_protocol::SshSessionPhase;
use tokio::sync::Mutex;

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
    /// 连接建立时写入的强身份标记（主机:端口:用户名:认证方式），用于复用前核对。
    pub fingerprint_key: String,
}

/// Core 侧多目标 SSH 代理中转管理器模型（严禁代理任何 TCPing 或主机资源探针）。
#[derive(Default)]
pub struct CoreSshRelayManager {
    /// 按 `ssh_device_id` 索引的活跃远程 SSH 目标会话表。
    pub(crate) sessions: RwLock<HashMap<String, CoreSshTargetSession>>,
    /// 每个目标独占的持久 `ControlMaster` 多路复用通道。
    pub(crate) multiplex: RwLock<HashMap<String, std::sync::Arc<PersistentSshChannel>>>,
    /// 远端 SSH 交互式终端句柄表（按会话 ID 索引，断线时统一回收）。
    pub(crate) terminals: std::sync::Arc<RwLock<HashMap<String, crate::integrations::terminal_models::ActiveTerminalHandle>>>,
    /// 单调递增的会话代号生成器。
    pub(crate) next_gen: std::sync::atomic::AtomicU64,
}

/// 单个目标复用的持久 SSH 主连接通道。
///
/// 通过 `ssh -N -M`（`ControlMaster`）建立一次真实的长连接，后续命令、PTY 与远程工具全部以
/// `ControlPath` 复用该主连接，避免每次调用都新建子进程与重新认证。
pub struct PersistentSshChannel {
    /// 该通道所属的会话代号，旧代通道不得服务新代请求。
    pub generation: u64,
    /// 与目标会话身份绑定的键，主机/端口/用户名/认证方式变化时必须重建。
    pub fingerprint_key: String,
    /// 主连接子进程（`ssh -N`）。
    pub master: Mutex<Option<tokio::process::Child>>,
    /// 主连接的 `ControlPath` socket 路径。
    pub control_path: std::path::PathBuf,
    /// 隔离的 `known_hosts` 与凭据临时目录守卫，通道销毁时彻底擦除。
    pub auth_dir: Mutex<Option<crate::integrations::ssh_relay::TempSshAuthDir>>,
    /// 最近一次成功复用/活动时间（用于闲置回收）。
    pub last_used: Mutex<Instant>,
    /// 目标登录用户名（复用连接时 OpenSSH 仍需完整目标）。
    pub username: String,
    /// 目标主机名或 IP。
    pub host: String,
    /// 目标 SSH 端口。
    pub port: u16,
    /// Password is retained only in memory for SSH_ASKPASS child environments.
    pub secret: String,
    /// 复用的持久 SFTP 子系统会话及最近活跃时间，随通道销毁同步回收。
    pub sftp: Mutex<Option<(gh_files::RemoteSession, Instant)>>,
}

impl PersistentSshChannel {
    /// 检查 `ControlPath` socket 是否已由主连接创建（Windows 为命名管道）。
    pub fn control_socket_ready(&self) -> bool {
        let path = self.control_path.to_string_lossy();
        #[cfg(windows)]
        {
            // OpenSSH on Windows maps `ControlPath` to a named pipe under `\\.\pipe\`.
            let name = self
                .control_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            !name.is_empty() && std::path::Path::new(&format!(r"\\.\pipe\{name}")).exists()
        }
        #[cfg(not(windows))]
        {
            !path.is_empty() && std::path::Path::new(path.as_ref()).exists()
        }
    }

    /// 记录一次成功活动，重置闲置计时。
    pub async fn touch(&self) {
        *self.last_used.lock().await = Instant::now();
    }

    /// 返回当前闲置时长。
    pub async fn idle(&self) -> std::time::Duration {
        self.last_used.lock().await.elapsed()
    }

    /// 主动关闭主连接并清理隔离凭据目录。
    pub async fn shutdown(&self) {
        self.sftp.lock().await.take();
        if let Some(mut child) = self.master.lock().await.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        let _ = std::fs::remove_file(&self.control_path);
        self.auth_dir.lock().await.take();
    }

    /// 判断主连接子进程是否已经退出（用于握手阶段快速失败）。
    pub fn master_exited(&self) -> bool {
        match self.master.try_lock() {
            Ok(mut guard) => match guard.as_mut() {
                Some(child) => matches!(child.try_wait(), Ok(Some(_))),
                None => false,
            },
            Err(_) => false,
        }
    }

    /// 返回是否仍然持有活跃主连接。
    pub fn is_live(&self) -> bool {
        !self.master_exited() && self.control_socket_ready()
    }
}

/// 判断持久通道是否仍可安全复用。
pub fn channel_alive(channel: &PersistentSshChannel) -> bool {
    channel.is_live()
}
