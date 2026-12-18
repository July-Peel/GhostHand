//! Agent enrollment (`POST /api/agent/pair`) and WSS URL derivation with exponential reconnect backoff.

use std::time::Duration;

use gh_protocol::{new_token, Enrollment, EnrollmentResult, AGENT_SOCKET_PATH};
use thiserror::Error;

use crate::config::CoreConfig;
use crate::identity::{current_goarch, current_platform};

#[derive(Debug, Error)]
pub enum ConnectError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("controller returned HTTP {0} during pairing")]
    PairStatus(u16),
    #[error("websocket connection failed: {0}")]
    Ws(String),
}

/// Enroll or re-pair this device against `/api/agent/pair` using the fixed node key and
/// deterministic machine fingerprint (Stage 4 C01).
pub async fn ensure_paired(cfg: &mut CoreConfig) -> Result<(), ConnectError> {
    if !cfg.device_id.is_empty() && !cfg.token.is_empty() {
        return Ok(());
    }
    let token = new_token();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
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

/// Derive the WebSocket endpoint URL (`ws://` or `wss://`) from `cfg.server`.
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

/// Compute bounded exponential reconnect delay (1s -> 2s -> 4s ... capped at 30s).
pub fn next_backoff(attempt: u32) -> Duration {
    let secs = (1u64 << attempt.min(5)).min(30);
    Duration::from_secs(secs)
}
