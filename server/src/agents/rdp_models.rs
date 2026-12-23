//! RDP 一次性凭据票据、操作生命周期状态机与解密凭据的数据模型定义（对齐 H02.2）。

use std::collections::HashMap;
use std::sync::RwLock;

use gh_protocol::MessageType;
use serde::Serialize;

/// 单次 RDP 操作（预检 / 解锁 / 锁屏）在控制器内存中的票据与状态记录模型。
#[derive(Debug, Clone)]
pub struct RdpTicketRecord {
    /// 26 字符 ULID 操作标识。
    pub operation_id: String,
    /// 绑定的目标设备 ID。
    pub device_id: String,
    pub conn_gen:u64,
    pub config_version:Option<i64>,
    /// RDP 操作类型（`RdpPreflight` / `RdpUnlock` / `RdpLock`）。
    pub kind: MessageType,
    /// 一次性票据的 SHA-256 哈希（空字符串表示该操作无需凭据换取）。
    pub ticket_hash: String,
    /// 票据过期 Unix 毫秒时间戳。
    pub expires_at: i64,
    /// 是否已被节点原子兑现（确保单次消费，重放必拒）。
    pub redeemed: bool,
    /// 当前操作状态（`accepted` / `running` / `succeeded` / `failed` / `cancelled` / `expired` / `unknown`）。
    pub state: String,
    /// 操作结果摘要或失败原因。
    pub detail: String,
}

/// 节点凭一次性票据成功换取的明文 RDP 凭据响应模型（仅在单次 HTTPS 响应中返回）。
#[derive(Serialize)]
pub struct RedeemedRdpCredential {
    /// 目标登录用户名。
    pub username: String,
    /// 可选 Windows 域或计算机名。
    pub domain: String,
    /// 解密后的登录密码。
    pub password: String,
    /// 目标 RDP 服务端口。
    pub rdp_port: u16,
}

/// 控制器全局 RDP 一次性票据与操作状态管理器模型。
#[derive(Default)]
pub struct RdpOperationManager {
    /// 按 `operation_id` 索引的活跃与近期 RDP 操作表。
    pub(crate) records: RwLock<HashMap<String, RdpTicketRecord>>,
    /// 按 `device_id` 缓存的最近一次脱敏 RDP 环境检测结果（供 Web 详情页展示）。
    pub(crate) preflights: RwLock<HashMap<String, serde_json::Value>>,
}
