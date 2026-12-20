//! Core 节点十类远程运维操作执行结果、后续动作及 Launcher 版本状态的数据模型定义（对齐 E04 / H02.3）。

use gh_protocol::OperationOutcome;
use serde::{Deserialize, Serialize};

/// 单次运维操作在节点侧执行完成后的回执及进程级后续动作模型。
#[derive(Debug, Clone)]
pub struct CoreOpDecision {
    /// 需要通过可靠通道回复给控制端的运维操作回执。
    pub outcome: OperationOutcome,
    /// 回执应发送的协议消息类型名称（`operation.result` / `agent.update_result` / `log.ready`）。
    pub reply_kind: gh_protocol::MessageType,
    /// 是否需要在回执发出后触发当前 Core 进程优雅退出（交由 Launcher 或 systemd 重启）。
    pub request_process_restart: bool,
    /// 是否需要在回执可靠发出后执行本地服务卸载流程（`agent.uninstall` 专用）。
    pub post_ack_uninstall: bool,
}

/// 与 Launcher `runtime/versions.json` 兼容的试用版本状态模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreTrialState {
    /// 对应控制端下发的运维操作 ULID。
    pub id: String,
    /// 候选版本目录 ID。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub candidate: String,
    /// 是否属于回滚试用。
    #[serde(default)]
    pub rollback: bool,
    /// 回退目标版本标识（如 `base` 或历史版本 ID）。
    pub fallback: String,
    /// 试用确认截止 Unix 毫秒时间戳。
    #[serde(default)]
    pub deadline: i64,
    /// 当前试用期已记录的快速崩溃次数。
    pub failures: u32,
}

/// 与 Launcher `runtime/versions.json` 兼容的持久化版本切换状态模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreVersionsState {
    /// 当前活跃版本标识（`base` 或 26 位 ULID）。
    pub active: String,
    /// 上一次确认稳定的历史版本标识。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub previous: String,
    /// 当前生命周期阶段（`staged`/`trial_running`/`confirmed`/`rollback_requested`/`rolled_back`/`unknown`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lifecycle_state: String,
    /// 正在进行的试用升级或回滚状态。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<CoreTrialState>,
    /// 历史操作结果摘要列表。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outcomes: Vec<OperationOutcome>,
}

/// Core 在执行重启、升级、回滚或卸载前落盘的持久化操作意图模型（写入 `runtime/op_intent.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableOpIntent {
    /// 对应控制端下发的运维操作 ULID。
    pub operation_id: String,
    /// 操作类型名称（如 `agent.update`/`agent.uninstall`/`agent.rollback`/`agent.restart`）。
    pub kind: String,
    /// 当前推进阶段（`accepted`/`staged`/`restarting`/`rollback_requested`）。
    pub stage: String,
    /// 意图落盘时的 Unix 毫秒时间戳。
    pub created_at: i64,
}

/// Core 完成配置加载与控制端 `welcome` 握手后写入 `runtime/health_confirm.json` 的健康确认信号模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreHealthConfirmSignal {
    /// Launcher 注入的当前版本目录标识（`base` 或 ULID）。
    pub active_version: String,
    /// Core 语义版本号。
    pub core_version: String,
    /// Core 可执行文件 SHA-256 摘要。
    pub core_sha256: String,
    /// 当前 Core 进程 PID（防旧进程代确认）。
    pub pid: u32,
    /// 写入信号的 Unix 毫秒时间戳。
    pub confirmed_at: i64,
    /// 是否已完成与控制端的 WebSocket `welcome` 握手。
    pub ws_welcomed: bool,
    /// 本地状态目录是否可读可写。
    pub storage_ok: bool,
    /// 配置加载是否正常。
    pub config_ok: bool,
}
