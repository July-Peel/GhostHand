//! Shared `AppState` and Axum extractors for cookie sessions, CSRF verification, and MCP Bearer auth.

use std::sync::Arc;

use axum::async_trait;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::Method;

use crate::agents::{AgentHub, PairRateLimiter, RdpOperationManager};
use crate::auth::{
    extract_session_cookie, is_https_request, verify_csrf, AgentKeys, AuthService, SessionInfo,
    SettingsCipher,
};
use crate::config::ServerConfig;
use crate::db::DbStores;
use crate::fleet::SshSessionManager;
use crate::http::errors::ApiError;
use crate::http::sse::CoreEventBus;
use crate::music::MusicRequestService;
use crate::probe::{HostStateCache, ProbeLiveHub, ProbeRuntimeRegistry, TcpWindowCache};
use crate::themes::ThemeManager;

#[derive(Clone)]
pub struct AppState {
    pub(crate) mcp_streams: Arc<crate::integrations::McpStreams>,
    pub(crate) session_locks: Arc<crate::brain::SessionLocks>,
    pub(crate) pair_limiter: Arc<PairRateLimiter>,
    pub(crate) rdp_ops: Arc<RdpOperationManager>,
    pub(crate) ssh_sessions: Arc<SshSessionManager>,
    pub config: Arc<ServerConfig>,
    pub stores: DbStores,
    pub auth: Arc<AuthService>,
    pub cipher: SettingsCipher,
    pub agent_keys: Arc<AgentKeys>,
    pub events: CoreEventBus,
    pub hub: AgentHub,
    pub probe_runtime: Arc<ProbeRuntimeRegistry>,
    pub probe_windows: Arc<TcpWindowCache>,
    pub probe_host_cache: Arc<HostStateCache>,
    pub probe_live: ProbeLiveHub,
    pub music_requests: Arc<MusicRequestService>,
    pub themes: Arc<ThemeManager>,
}

/// Authenticated Web administrator session; automatically enforces `X-CSRF-Token` on `POST`.
pub struct AuthSession(pub SessionInfo);

#[async_trait]
impl FromRequestParts<AppState> for AuthSession {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let secure = is_https_request(&parts.headers, state.config.secure_origin);
        let token = extract_session_cookie(&parts.headers, secure)
            .ok_or_else(|| ApiError::unauthorized("请先登录。"))?;
        let session = state.auth.verify_session(&token).await?;

        if !matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS) {
            let csrf = parts
                .headers
                .get("x-csrf-token")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !verify_csrf(&session.token, csrf) {
                return Err(ApiError::forbidden("请求校验失败，请刷新页面。"));
            }
        }
        Ok(AuthSession(session))
    }
}

/// Check freshness before any sensitive handler can produce a side effect.
pub struct RecentSession(pub SessionInfo);

#[async_trait]
impl FromRequestParts<AppState> for RecentSession {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let AuthSession(session) = AuthSession::from_request_parts(parts, state).await?;
        let now = gh_protocol::now_unix_ms();
        if !(0..crate::auth::RECENT_MS).contains(&(now.saturating_sub(session.verified_at))) {
            return Err(ApiError::new(
                axum::http::StatusCode::PRECONDITION_REQUIRED,
                "请再次验证访问密码。",
            ));
        }
        let user_id = session.user_id;
        let ip = parts
            .extensions
            .get::<super::security::Client>()
            .map(|c| c.ip.clone());
        let route = parts
            .extensions
            .get::<axum::extract::MatchedPath>()
            .map(|p| p.as_str().to_owned());
        let detail =
            serde_json::json!({"ip":ip,"route":route,"method":parts.method.as_str()}).to_string();
        state
            .stores
            .main
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO audit_logs(user_id,action,detail_json,created_at)
                VALUES(?1,'security.access',?2,?3)",
                    rusqlite::params![user_id, detail, now],
                )?;
                Ok(())
            })
            .await?;
        Ok(Self(session))
    }
}

/// MCP authentication accepting either `Authorization: Bearer <token>` or valid Web session cookie.
pub struct McpAuth {
    pub user_id: i64,
    pub session: Option<SessionInfo>,
}

#[async_trait]
impl FromRequestParts<AppState> for McpAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(auth_hdr) = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        {
            let bearer = auth_hdr
                .strip_prefix("Bearer ")
                .or_else(|| auth_hdr.strip_prefix("bearer "))
                .map(str::trim)
                .unwrap_or("");
            let user_id = state
                .auth
                .verify_mcp_bearer(bearer)
                .await
                .map_err(|_| ApiError::unauthorized("MCP 访问令牌无效。"))?;
            return Ok(McpAuth {
                user_id,
                session: None,
            });
        }

        let AuthSession(session) = AuthSession::from_request_parts(parts, state).await?;
        Ok(McpAuth {
            user_id: session.user_id,
            session: Some(session),
        })
    }
}
