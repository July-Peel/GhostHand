//! Agent 端 HTTP 身份校验、安装分发密钥校验与 Bearer 令牌解析逻辑（仅含方法实现，模型位于 `agent_auth_models.rs`）。

use axum::async_trait;
use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use axum::http::HeaderMap;
use gh_protocol::token_hash;
use rusqlite::{params, OptionalExtension};
use subtle::ConstantTimeEq;

use crate::auth::is_https_request;
use crate::http::agent_auth_models::{AgentAuth, InstallKeyAuth};
use crate::http::errors::ApiError;
use crate::http::session::AppState;

/// 从 `Authorization: Bearer <token>` 请求头提取非空令牌字符串。
pub fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))?
        .trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

/// 校验请求来源是否符合安装分发与敏感升级要求（仅允许 HTTPS 或本机回环 Host，对齐 Go `windowsInstallOriginAllowed`）。
pub fn is_install_origin_allowed(headers: &HeaderMap, secure_origin: bool) -> bool {
    if is_https_request(headers, secure_origin) {
        return true;
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    if host.is_empty() {
        return false;
    }
    // 兼容 `localhost:port`、`127.0.0.1:port` 与 `[::1]:port`。
    let hostname = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    hostname.eq_ignore_ascii_case("localhost")
        || hostname
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// 按旧版 Go `authenticate` 契约校验设备 ID 与节点令牌（拒绝不存在、虚拟闲聊或已吊销凭据）。
pub async fn verify_agent_credentials(
    state: &AppState,
    device_id: &str,
    raw_token: &str,
) -> Result<AgentAuth, ApiError> {
    let dev = device_id.trim();
    let tok = raw_token.trim();
    if dev.is_empty() || dev == "__chat__" || tok.is_empty() {
        return Err(ApiError::unauthorized("缺少有效的设备身份凭据。"));
    }
    let digest = token_hash(tok).map_err(|_| ApiError::unauthorized("设备令牌格式无效。"))?;
    let dev_owned = dev.to_owned();
    let row: Option<(String, String, Option<String>, Option<i64>)> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT d.platform, c.token_hash, c.pending_hash, c.revoked_at
                 FROM devices d
                 JOIN device_credentials c ON c.device_id = d.id
                 WHERE d.id = ?1 AND d.id <> '__chat__'",
                params![dev_owned],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
        })
        .await?;

    let Some((platform, cur_hash, pending_hash, revoked_at)) = row else {
        return Err(ApiError::unauthorized("设备凭据无效。"));
    };
    if revoked_at.is_some() {
        return Err(ApiError::forbidden("设备凭据已被吊销。"));
    }
    let matches_cur = cur_hash.len() == digest.len()
        && bool::from(cur_hash.as_bytes().ct_eq(digest.as_bytes()));
    let matches_pending = pending_hash.as_deref().is_some_and(|ph| {
        ph.len() == digest.len() && bool::from(ph.as_bytes().ct_eq(digest.as_bytes()))
    });
    if !matches_cur && !matches_pending {
        return Err(ApiError::unauthorized("设备凭据校验失败。"));
    }

    Ok(AgentAuth {
        device_id: dev.to_owned(),
        platform,
    })
}

#[async_trait]
impl FromRequestParts<AppState> for AgentAuth {
    type Rejection = ApiError;

    /// 从请求头提取 `X-GhostHand-Device` 与 `Authorization: Bearer`（或 `X-GhostHand-Token`）并校验未吊销设备凭据。
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let device_id = parts
            .headers
            .get("x-ghosthand-device")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let token = extract_bearer_token(&parts.headers).or_else(|| {
            parts
                .headers
                .get("x-ghosthand-token")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
        let Some(tok) = token else {
            return Err(ApiError::unauthorized("缺少设备认证令牌。"));
        };
        verify_agent_credentials(state, device_id, tok).await
    }
}

#[async_trait]
impl FromRequestParts<AppState> for InstallKeyAuth {
    type Rejection = ApiError;

    /// 校验安装分发接口的 HTTPS/本机来源与 `Bearer <base64(node_key)>` 接入密钥。
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if !is_install_origin_allowed(&parts.headers, state.config.secure_origin) {
            return Err(ApiError::forbidden("请通过 HTTPS 下载安装分发文件。"));
        }
        let Some(bearer) = extract_bearer_token(&parts.headers) else {
            return Err(ApiError::unauthorized("设备接入密钥无效。"));
        };
        if !state.agent_keys.verify_install_bearer_key(bearer) {
            return Err(ApiError::unauthorized("设备接入密钥无效。"));
        }
        Ok(InstallKeyAuth)
    }
}
