//! Agent 端 HTTP 鉴权与安装密钥鉴权提取器数据模型（模型与校验方法分离）。

/// 已通过 `X-GhostHand-Device` 与有效设备令牌校验的在线/离线节点身份模型。
#[derive(Debug, Clone)]
pub struct AgentAuth {
    /// 已校验通过的设备 ID。
    pub device_id: String,
    /// 设备所属平台标识（`windows` / `linux` / `android`）。
    pub platform: String,
}

/// 已通过安装分发源校验与 `Bearer <base64(node_key)>` 校验的安装器身份标记模型。
#[derive(Debug, Clone, Copy)]
pub struct InstallKeyAuth;
