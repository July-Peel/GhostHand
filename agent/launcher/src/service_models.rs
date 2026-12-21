//! Launcher 版本生命周期状态枚举与 Core 健康确认信号模型定义（对齐 Doc 08 §12）。

use serde::{Deserialize, Serialize};

/// Core 在重启、升级、回滚或卸载前写入 `runtime/op_intent.json` 的持久化意图。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableOpIntent {
    pub operation_id: String,
    pub kind: String,
    pub stage: String,
    #[serde(default)]
    pub created_at: i64,
}

/// Launcher 维护的候选版本与当前活跃版本生命周期阶段枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionLifecycleState {
    /// 已完成更新包下载。
    Downloaded,
    /// 已完成签名与摘要校验。
    Verified,
    /// 已原子写入候选版本目录并准备重启切换。
    Staged,
    /// 正在等待旧 Core 进程优雅退出并重启。
    Restarting,
    /// 候选版本正在 Launcher 监督下进行试用运行。
    TrialRunning,
    /// 候选版本已通过健康信号与稳定观察期确认生效。
    #[default]
    Confirmed,
    /// 已受理回滚请求，准备切回上一已知良好版本。
    RollbackRequested,
    /// 已回滚并恢复到上一已知良好版本。
    RolledBack,
    /// 升级或回滚出现不可自动判定状态，需人工介入。
    Unknown,
}

impl VersionLifecycleState {
    /// 从 `versions.json` 中的小写阶段名解析生命周期状态。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "downloaded" => Some(Self::Downloaded),
            "verified" => Some(Self::Verified),
            "staged" => Some(Self::Staged),
            "restarting" => Some(Self::Restarting),
            "trial_running" => Some(Self::TrialRunning),
            "confirmed" => Some(Self::Confirmed),
            "rollback_requested" => Some(Self::RollbackRequested),
            "rolled_back" => Some(Self::RolledBack),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Core 节点在完成配置加载、存储校验与控制端 `welcome` 握手后原子写入的健康确认信号模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthConfirmSignal {
    /// Core 启动时由 Launcher 注入的当前版本目录标识（`base` 或 ULID）。
    pub active_version: String,
    /// Core 上报的语义版本号。
    pub core_version: String,
    /// Core 当前可执行文件的 SHA-256 摘要。
    pub core_sha256: String,
    /// 发出确认信号的 Core 子进程 PID（防止旧进程伪造确认）。
    pub pid: u32,
    /// 信号写入的 Unix 毫秒时间戳。
    pub confirmed_at: i64,
    /// 是否已完成与控制端的 WebSocket `welcome` 握手。
    pub ws_welcomed: bool,
    /// 本地存储是否可读可写。
    pub storage_ok: bool,
    /// 配置加载与校验是否成功。
    pub config_ok: bool,
}
