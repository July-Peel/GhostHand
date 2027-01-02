//! Core 控制器 TLS 证书固定与单次会话结束状态的数据模型定义。

use std::sync::Arc;
use std::time::Duration;

use rustls::client::WebPkiServerVerifier;

/// 在标准 WebPKI 信任链与主机名校验基础上追加叶证书 SHA-256 指纹固定的校验器模型。
#[derive(Debug)]
pub struct PinnedWebPkiVerifier {
    /// 标准系统/WebPKI 证书链与主机名校验器。
    pub(crate) inner: Arc<WebPkiServerVerifier>,
    /// 规范化后的 64 位小写十六进制 SHA-256 叶证书指纹（空串表示不启用指纹固定）。
    pub(crate) expected_pin_hex: String,
}

/// 单次 WSS 会话结束后的受控返回结果模型，由外层 `run_core_loop` 统一应用配置变更。
#[derive(Debug, Clone)]
pub struct SessionOutcome {
    /// 若服务端在 `welcome` 中下发了新轮换令牌，则在此返回给外层保存。
    pub rotated_token: Option<String>,
    /// 是否收到鉴权拒绝/策略关闭（如 1008 `E_AUTH`），需要清理旧凭证后重新配对。
    pub needs_re_enroll: bool,
    /// 是否由控制端触发或本地关闭信号引起的正常停止。
    pub graceful_shutdown: bool,
    /// 若本次连接完成了 `welcome` 握手进入在线态，记录握手成功后的在线时长；未完成握手则为 `None`。
    pub connected_duration: Option<Duration>,
    /// 退出原因摘要（已脱敏，不含任何令牌）。
    pub reason: String,
}
