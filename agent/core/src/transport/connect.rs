//! Agent 配对注册（`POST /api/agent/pair`）、TLS 证书指纹校验与指数退避重连模块（A2 修复）。

use std::time::Duration;

use gh_protocol::{new_token, sha256_hex, Enrollment, EnrollmentResult, AGENT_SOCKET_PATH};
use subtle::ConstantTimeEq;
use thiserror::Error;

use crate::config::CoreConfig;
use crate::identity::{current_goarch, current_platform};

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
pub fn verify_leaf_certificate_pin(expected_pin_hex: &str, leaf_der: &[u8]) -> Result<(), ConnectError> {
    let expected = expected_pin_hex.trim().replace(':', "").to_ascii_lowercase();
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

/// 构造统一 HTTP 客户端（禁止自动重定向，并对显式配置的 HTTPS 证书指纹做前置格式校验）。
pub fn build_controller_http_client(cfg: &CoreConfig) -> Result<reqwest::Client, ConnectError> {
    if !cfg.pin.is_empty() {
        if !cfg.server.starts_with("https://") {
            return Err(ConnectError::TlsPinMismatch(
                "仅 HTTPS 控制端地址允许配置证书指纹".into(),
            ));
        }
        if cfg.pin.len() != 64 || hex::decode(&cfg.pin).is_err() {
            return Err(ConnectError::TlsPinMismatch(
                "无效的 64 位 SHA-256 证书指纹".into(),
            ));
        }
    }
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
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
    let body = Enrollment {
        key: cfg.key.clone(),
        machine_id: cfg.machine_id.clone(),
        token: token.clone(),
        name: cfg.name.clone(),
        group: cfg.group.clone(),
        platform: current_platform(),
        arch: current_goarch().to_owned(),
        os_version: format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH),
    };
    let url = format!("{}/api/agent/pair", cfg.server);
    let resp = client.post(url).json(&body).send().await?;
    if !resp.status().is_success() {
        return Err(ConnectError::PairStatus(resp.status().as_u16()));
    }
    let res: EnrollmentResult = resp.json().await?;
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

/// 计算受限指数退避重连等待时长（1s → 2s → 4s … 上限 30s）。
pub fn next_backoff(attempt: u32) -> Duration {
    let secs = (1u64 << attempt.min(5)).min(30);
    Duration::from_secs(secs)
}
