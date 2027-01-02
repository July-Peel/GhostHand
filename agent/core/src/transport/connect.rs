//! Agent 配对注册（`POST /api/agent/pair`）、TLS 证书指纹校验与指数退避重连模块（A2 修复）。

use std::time::Duration;

use base64::Engine;
use gh_protocol::{new_token, sha256_hex, Enrollment, EnrollmentResult, AGENT_SOCKET_PATH};
use subtle::ConstantTimeEq;
use thiserror::Error;

use crate::config::CoreConfig;
use crate::identity::{current_goarch, current_platform};
use crate::transport::tls::build_controller_tls_config;

/// 节点配对与连接错误类型。
#[derive(Debug, Error)]
pub enum ConnectError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("controller returned HTTP {0} during pairing")]
    PairStatus(u16),
    #[error("TLS 证书指纹校验失败：{0}")]
    TlsPinMismatch(String),
    #[error("websocket connection failed: {0}")]
    Ws(String),
}

/// 校验 TLS 叶子证书 DER 字节的 SHA-256 指纹是否与配置的 `pin` 恒定时间一致（A2 修复）。
pub fn verify_leaf_certificate_pin(
    expected_pin_hex: &str,
    leaf_der: &[u8],
) -> Result<(), ConnectError> {
    let expected = expected_pin_hex
        .trim()
        .replace(':', "")
        .to_ascii_lowercase();
    if expected.is_empty() {
        return Ok(());
    }
    if expected.len() != 64 || hex::decode(&expected).is_err() {
        return Err(ConnectError::TlsPinMismatch(
            "配置的证书指纹格式非法（需为 64 位十六进制 SHA-256）".into(),
        ));
    }
    let actual = sha256_hex(leaf_der);
    if !bool::from(actual.as_bytes().ct_eq(expected.as_bytes())) {
        return Err(ConnectError::TlsPinMismatch(format!(
            "期望指纹 {expected}，实际证书指纹 {actual}"
        )));
    }
    Ok(())
}

/// 控制端大文件下载（更新包、组件等）的总超时上限（20 分钟）。
pub const CORE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// 构造统一 HTTP 客户端（禁止自动重定向，并将真实 WebPKI + 叶证书指纹固定配置注入底层 TLS 握手）。
pub fn build_controller_http_client(cfg: &CoreConfig) -> Result<reqwest::Client, ConnectError> {
    let tls = build_controller_tls_config(cfg)?;
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(ConnectError::Http)
}

/// 构造大文件下载专用 HTTP 客户端：保留证书指纹固定与禁重定向，分离连接/空闲读超时与总时长上限。
pub fn build_controller_download_http_client(
    cfg: &CoreConfig,
    total_timeout: Duration,
) -> Result<reqwest::Client, ConnectError> {
    let tls = build_controller_tls_config(cfg)?;
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .timeout(total_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(ConnectError::Http)
}

/// 使用固定节点密钥与确定性设备指纹向控制端 `/api/agent/pair` 完成配对或重配（A1/A2）。
pub async fn ensure_paired(cfg: &mut CoreConfig) -> Result<(), ConnectError> {
    if !cfg.device_id.is_empty() && !cfg.token.is_empty() {
        return Ok(());
    }
    let token = new_token();
    let client = build_controller_http_client(cfg)?;
    let platform = current_platform();
    let os_version = if matches!(platform, gh_protocol::Platform::Android) {
        crate::platform::android::android_os_version()
    } else {
        format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH)
    };
    let body = Enrollment {
        key: cfg.key.clone(),
        machine_id: cfg.machine_id.clone(),
        token: token.clone(),
        name: cfg.name.clone(),
        group: cfg.group.clone(),
        platform,
        arch: current_goarch().to_owned(),
        os_version,
    };
    let url = format!("{}/api/agent/pair", cfg.server);
    let resp = client.post(url).json(&body).send().await?;
    if !resp.status().is_success() {
        return Err(ConnectError::PairStatus(resp.status().as_u16()));
    }
    let res: EnrollmentResult = resp.json().await?;
    let valid_key = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&res.update_key)
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .and_then(|key| ed25519_dalek::VerifyingKey::from_bytes(&key).ok())
        .is_some_and(|key| !key.is_weak());
    if !gh_protocol::is_valid_ulid(&res.device_id) || !valid_key {
        return Err(ConnectError::Ws(
            "invalid enrollment response (device_id or update_key)".into(),
        ));
    }
    cfg.device_id = res.device_id;
    cfg.token = token;
    cfg.update_key = res.update_key;
    Ok(())
}

/// 根据控制端 origin 推导 WebSocket 连接地址（`ws://` 或 `wss://`）。
pub fn websocket_url(server_origin: &str) -> String {
    let ws_base = if let Some(rest) = server_origin.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = server_origin.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        server_origin.to_owned()
    };
    format!("{ws_base}{AGENT_SOCKET_PATH}")
}

/// 正常在线会话刚断开时的短时快速恢复窗口（1s → 5s → 15s），
/// 用于覆盖服务端重启、反代重载与 Wi-Fi/5G 切换，避免误触发 3 分钟长退避。
pub const FAST_RECONNECT_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(15),
];

/// 分阶段重连退避等待时长（按连续失败次数 `failure_count`，从 1 开始计数）：
/// - 第 1~5 次：固定 3 分钟；
/// - 第 6~15 次：固定 5 分钟；
/// - 第 16 次起：从 10 分钟起每次 +10 分钟递增，最高 60 分钟（10 → 20 → 30 → 40 → 50 → 60）。
pub fn next_backoff(failure_count: u32) -> Duration {
    let mins: u64 = match failure_count {
        0 => return Duration::ZERO,
        1..=5 => 3,
        6..=15 => 5,
        n => u64::from(n - 15).saturating_mul(10).min(60),
    };
    Duration::from_secs(mins * 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backoff_schedule_matches_tiers() {
        assert_eq!(
            FAST_RECONNECT_DELAYS,
            [
                Duration::from_secs(1),
                Duration::from_secs(5),
                Duration::from_secs(15),
            ]
        );
        assert_eq!(next_backoff(0), Duration::ZERO);
        for attempt in 1..=5 {
            assert_eq!(next_backoff(attempt), Duration::from_secs(3 * 60));
        }
        for attempt in 6..=15 {
            assert_eq!(next_backoff(attempt), Duration::from_secs(5 * 60));
        }
        assert_eq!(next_backoff(16), Duration::from_secs(10 * 60));
        assert_eq!(next_backoff(17), Duration::from_secs(20 * 60));
        assert_eq!(next_backoff(18), Duration::from_secs(30 * 60));
        assert_eq!(next_backoff(19), Duration::from_secs(40 * 60));
        assert_eq!(next_backoff(20), Duration::from_secs(50 * 60));
        assert_eq!(next_backoff(21), Duration::from_secs(60 * 60));
        assert_eq!(next_backoff(100), Duration::from_secs(60 * 60));
        assert_eq!(next_backoff(u32::MAX), Duration::from_secs(60 * 60));
    }
}
