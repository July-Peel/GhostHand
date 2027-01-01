use axum::{
    extract::{ConnectInfo, Extension, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};

use super::{ApiError, AppState, AuthSession};
use crate::auth::{build_set_cookie, is_https_request, REMEMBER_SESSION_TTL_SECS};
use crate::config::ServerConfig;

#[derive(Clone)]
pub(super) struct Client {
    pub ip: String,
    pub ua: String,
}

fn trusted_client(peer: IpAddr, headers: &HeaderMap, config: &ServerConfig) -> Option<IpAddr> {
    if !config.trusted_proxies.contains(&peer) {
        return Some(peer);
    }
    if config.behind_cloudflare {
        return Some(
            headers
                .get("cf-connecting-ip")?
                .to_str()
                .ok()?
                .trim()
                .parse::<IpAddr>()
                .ok()?
                .to_canonical(),
        );
    }
    // Walk from the nearest proxy, stopping at the first untrusted hop.
    let mut ip = peer;
    headers.get("x-forwarded-for")?;
    for value in headers
        .get_all("x-forwarded-for")
        .iter()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        for raw in value.to_str().ok()?.rsplit(',') {
            if !config.trusted_proxies.contains(&ip) {
                return Some(ip);
            }
            ip = raw.trim().parse::<IpAddr>().ok()?.to_canonical();
        }
    }
    Some(ip)
}

pub(super) async fn protect(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let config = &state.config;
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_canonical())
        .ok_or_else(|| ApiError::forbidden("缺少连接来源。"))?;
    let trusted = config.trusted_proxies.contains(&peer);
    // Match the socket peer before removing untrusted forwarding headers. Only
    // non-browser MCP clients can opt into this path. McpAuth verifies the token.
    let direct_mcp =
        request.uri().path() == "/api/mcp" && !trusted && config.mcp_http_ips.contains(&peer);
    if direct_mcp {
        let headers = request.headers();
        if headers.contains_key(header::ORIGIN)
            || headers.contains_key(header::COOKIE)
            || headers.keys().any(|key| {
                matches!(key.as_str(), "forwarded" | "cf-connecting-ip" | "x-real-ip")
                    || key.as_str().starts_with("x-forwarded-")
            })
        {
            return Err(ApiError::forbidden("MCP 内网直连不接受浏览器或代理请求。"));
        }
        if headers.get_all(header::AUTHORIZATION).iter().count() != 1
            || super::agent_auth::extract_bearer_token(headers).is_none()
        {
            return Err(ApiError::unauthorized("MCP 内网直连需要访问令牌。"));
        }
    }
    if !trusted {
        for name in ["x-forwarded-for", "cf-connecting-ip", "x-forwarded-proto"] {
            request.headers_mut().remove(name);
        }
    }
    let headers = request.headers();
    let ip = trusted_client(peer, headers, config);
    let path = request.uri().path();
    let terminal = path.ends_with("/terminal/ws");
    // Keep health checks and device transports independent of the administrator allowlist.
    let agent = path.starts_with("/api/agent/")
        || path == "/api/upload"
        || (path.starts_with("/api/pairing/android/download/")
            && super::agent_auth::extract_bearer_token(headers).is_some());
    let admin = !agent && !matches!(path, "/healthz" | "/readyz");
    if admin {
        let ip = ip.ok_or_else(|| ApiError::forbidden("来源地址无效。"))?;
        if !config.admin_ips.is_empty() && !config.admin_ips.contains(&ip) {
            return Err(ApiError::forbidden("此地址不允许管理访问。"));
        }
        let https = trusted
            && headers.get_all("x-forwarded-proto").iter().count() == 1
            && headers
                .get("x-forwarded-proto")
                .is_some_and(|v| v == "https");
        if !direct_mcp
            && (!peer.is_loopback() || trusted || config.secure_origin)
            && !(https && config.secure_origin)
        {
            return Err(ApiError::forbidden("远程管理需要 HTTPS 和可信反向代理。"));
        }
        let expected = if config.public_origin.is_empty() && !direct_mcp {
            let host = headers
                .get(header::HOST)
                .and_then(|h| h.to_str().ok())
                .unwrap_or_default();
            let authority = host
                .parse::<axum::http::uri::Authority>()
                .map_err(|_| ApiError::forbidden("无效的访问地址。"))?;
            let hostname = authority.host().trim_matches(['[', ']']);
            if !hostname.eq_ignore_ascii_case("localhost")
                && !hostname.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
            {
                return Err(ApiError::forbidden("本地管理请使用回环地址。"));
            }
            format!("http://{host}")
        } else {
            config.public_origin.clone()
        };
        if headers.get_all(header::ORIGIN).iter().count() > 1
            || headers
                .get(header::ORIGIN)
                .map_or(terminal, |v| v.as_bytes() != expected.as_bytes())
        {
            return Err(ApiError::forbidden("不允许跨站访问。"));
        }
        let ua = headers
            .get(header::USER_AGENT)
            .and_then(|s| s.to_str().ok())
            .unwrap_or_default()
            .chars()
            .take(256)
            .collect();
        request.extensions_mut().insert(Client {
            ip: ip.to_string(),
            ua,
        });
    }
    let mut response = next.run(request).await;
    if config.secure_origin {
        response.headers_mut().insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    Ok(response)
}

pub(super) async fn activity(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let extended = state.auth.activity(&session).await?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    if extended {
        let secure = is_https_request(&headers, state.config.secure_origin);
        let cookie = build_set_cookie(&session.token, REMEMBER_SESSION_TTL_SECS, secure);
        if let Ok(val) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().insert(header::SET_COOKIE, val);
        }
    }
    Ok(resp)
}

#[derive(Deserialize)]
pub(super) struct Password {
    password: String,
}

pub(super) async fn reauthenticate(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Extension(client): Extension<Client>,
    Json(input): Json<Password>,
) -> Result<StatusCode, ApiError> {
    state
        .auth
        .confirm_password(&session, &input.password, None, &client.ip, &client.ua)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn audit(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let entries = state
        .stores
        .main
        .read(move |db| {
            let mut stmt = db.prepare(
                "SELECT action,created_at,
            CASE WHEN json_valid(detail_json) THEN json_extract(detail_json,'$.ip') END,
            CASE WHEN json_valid(detail_json) THEN json_extract(detail_json,'$.ua') END,
            CASE WHEN json_valid(detail_json) THEN json_extract(detail_json,'$.route') END
            FROM audit_logs WHERE user_id=?1 AND (action LIKE 'auth.%' OR action LIKE 'security.%'
                OR action IN ('mcp.token_issue','mcp.token_revoke','ssh.disconnect'))
            ORDER BY id DESC LIMIT 100",
            )?;
            let rows = stmt.query_map([session.user_id], |r| {
                Ok(json!({
                    "action":r.get::<_,String>(0)?, "time":r.get::<_,i64>(1)?,
                    "ip":r.get::<_,Option<String>>(2)?, "ua":r.get::<_,Option<String>>(3)?,
                    "route":r.get::<_,Option<String>>(4)?
                }))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .await?;
    Ok(Json(json!(entries)))
}
