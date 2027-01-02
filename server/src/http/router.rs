//! Full Axum HTTP, SSE, and WebSocket router for GhostHand 2.0 Rust Server.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{
    ConnectInfo, FromRequest, Multipart, Path, Query, Request, State, WebSocketUpgrade,
};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::{middleware, Extension};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream, StreamExt};
use gh_probe::TargetInput;
use gh_protocol::{now_unix_ms, Enrollment};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_stream::wrappers::BroadcastStream;

use super::security::{self, Client};
use crate::agents::{
    build_pairing_info, clear_device_operations, delete_device, get_connection_history,
    queue_operation, redeem_pairing, rename_device, restore_device, revoke_device, DeviceOpError,
    PairError,
};
use crate::auth::{
    build_set_cookie, derive_csrf, is_https_request, REMEMBER_SESSION_TTL_SECS, SESSION_TTL_SECS,
};
use crate::db::health::{check_ready, inspect_health};
use crate::fleet::{
    builtin_commands, create_ssh_device, get_ssh_status, list_devices_with_probes, reorder_devices,
    CreateSshInput, SshError,
};
use crate::http::errors::ApiError;
use crate::http::limits::security_headers_middleware;
use crate::http::session::{AppState, AuthSession, McpAuth, RecentSession};
use crate::http::sse::CoreSseEvent;
use crate::http::static_web::{
    has_default_theme_override_cookie, render_recovery_page, serve_static_request,
};
use crate::themes::{ThemeError, MAX_THEME_ARCHIVE_BYTES};
use crate::integrations::{
    free_chat_status, handle_mcp_jsonrpc, read_system_settings, save_llm_settings,
    save_webdav_settings, SaveLlmInput, SaveWebDavInput,
};
use crate::music::{
    create_music_source, get_music_source, list_music_sources, load_global_tts_config,
    save_tts_config, CreateMusicRequestInput, MusicRequestError, MusicSourceError,
};
use crate::probe::{
    build_device_probe_detail, check_probe_access, create_probe_preset, create_probe_target,
    delete_probe_preset, list_probe_presets, parse_raw_cursor, process_purge_queue,
    purge_retired_targets, query_device_tcping_series, query_host_history, query_target_history,
    query_traffic_calendar, reorder_probe_targets, retire_probe_target, sync_device_preset_bindings,
    target_belongs_to_device, update_device_probe_config, update_probe_preset,
    update_probe_target, is_valid_month_key, PresetRepoError, ProbeAccessError, ProbeConfigError,
    ProbeLiveEvent, ProbeTargetPresetInput, TargetPatch, TargetRepoError,
};
use crate::workbench::attachments;
use crate::workbench::{
    clear_device_messages, control_task, decide_confirmation, get_messages_page,
    set_device_auto_approve, submit_user_message, ChatError,
};

pub fn build_router(state: AppState) -> Router {
    Router::new()
        // Health & readiness
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/api/health/db", get(db_health))
        // Anti-lockout theme recovery page
        .route("/_recovery", get(theme_recovery))
        // Theme packs & runtime appearance
        .route("/api/themes/runtime", get(get_theme_runtime))
        .route("/api/themes", get(get_themes_list))
        .route("/api/themes/active", post(post_set_active_theme))
        .route(
            "/api/themes/install",
            post(post_install_theme).layer(axum::extract::DefaultBodyLimit::max(
                MAX_THEME_ARCHIVE_BYTES + (512 << 10),
            )),
        )
        .route("/api/themes/:short/preview", get(get_theme_preview))
        .route("/api/themes/:short/delete", post(post_delete_theme))
        .route(
            "/api/themes/:short/config",
            get(get_theme_config).post(post_save_theme_config),
        )
        // Auth
        .route("/api/login", post(login).layer(axum::extract::DefaultBodyLimit::max(4096)))
        .route("/api/session/activity", post(security::activity))
        .route("/api/session/verify", post(security::reauthenticate).layer(axum::extract::DefaultBodyLimit::max(4096)))
        .route("/api/security/events", get(security::audit))
        .route("/api/session", get(get_session))
        .route("/api/logout", post(logout))
        // Settings & MCP
        .route("/api/settings", get(get_settings))
        .route("/api/settings/password", post(change_password).layer(axum::extract::DefaultBodyLimit::max(4096)))
        .route("/api/settings/webdav", post(save_webdav))
        .route("/api/settings/llm", post(save_llm))
        .route(
            "/api/settings/mcp",
            get(get_mcp_status).post(change_mcp_token),
        )
        .route(
            "/api/mcp",
            get(crate::http::legacy_routes::get_mcp_stream)
                .post(mcp_http)
                .delete(crate::http::legacy_routes::delete_mcp_session),
        )
        // SSE
        .route("/api/events", get(core_events_sse))
        .route("/api/probes/live", get(probes_live_sse))
        // Pairing & Agent WSS
        .route("/api/pairing", get(get_pairing))
        .route("/api/pairing/rotate", post(rotate_pairing))
        .route("/api/agent/pair", post(agent_pair))
        .route("/api/agent/connect", get(agent_connect_ws))
        // Devices & Fleet
        .route("/api/devices", get(get_devices))
        .route("/api/devices/reorder", post(post_reorder_devices))
        .route("/api/devices/:device/files", post(crate::http::files::files)
            .layer(axum::extract::DefaultBodyLimit::max(512 * 1024)))
        .route("/api/devices/:device/sms", post(crate::http::sms::sms)
            .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)))
        .route("/api/devices/:device/rename", post(post_rename_device))
        .route("/api/devices/:device/policy", post(post_device_policy))
        .route(
            "/api/devices/:device/connection",
            get(get_device_connection),
        )
        .route(
            "/api/devices/:device/operations",
            post(post_device_operation),
        )
        .route(
            "/api/devices/:device/operations/clear",
            post(post_clear_device_operations),
        )
        .route("/api/devices/:device/revoke", post(post_revoke_device))
        .route("/api/devices/:device/restore", post(post_restore_device))
        .route("/api/devices/:device/delete", post(post_delete_device))
        // SSH
        .route("/api/agents/ssh", post(post_create_ssh))
        .route("/api/devices/:device/ssh", get(get_device_ssh))
        .route("/api/devices/:device/ssh/confirm-host-key", post(confirm_device_ssh_key))
        // Chat, Tasks & Confirmations
        .route(
            "/api/devices/:device/messages",
            get(get_device_messages).post(post_device_message).layer(
                axum::extract::DefaultBodyLimit::max(4 * attachments::MAX_IMAGE + (1 << 20)),
            ),
        )
        .route(
            "/api/devices/:device/messages/clear",
            post(post_clear_messages),
        )
        .route(
            "/api/devices/:device/tasks/:task/:action",
            post(post_task_control),
        )
        .route(
            "/api/devices/:device/confirmations/:confirmation/decision",
            post(post_confirm_decision),
        )
        // 2.0 Global TCPing Presets & Device Probe APIs
        .route(
            "/api/settings/probe-targets",
            get(get_probe_presets).post(post_create_probe_preset),
        )
        .route(
            "/api/settings/probe-targets/:preset/update",
            post(post_update_probe_preset),
        )
        .route(
            "/api/settings/probe-targets/:preset/delete",
            post(post_delete_probe_preset),
        )
        .route(
            "/api/devices/:device/probe",
            get(get_device_probe).post(post_device_probe),
        )
        .route(
            "/api/devices/:device/probe/bindings",
            post(post_sync_probe_bindings),
        )
        .route(
            "/api/devices/:device/probe/tcping/series",
            get(get_probe_tcping_series),
        )
        .route(
            "/api/devices/:device/probe/targets",
            post(post_create_probe_target),
        )
        .route(
            "/api/devices/:device/probe/targets/reorder",
            post(post_reorder_probe_targets),
        )
        .route(
            "/api/devices/:device/probe/targets/:target/update",
            post(post_update_probe_target),
        )
        .route(
            "/api/devices/:device/probe/targets/:target/delete",
            post(post_delete_probe_target),
        )
        .route(
            "/api/devices/:device/probe/targets/:target/history",
            get(get_probe_target_history),
        )
        .route(
            "/api/devices/:device/probe/history",
            get(get_probe_host_history),
        )
        .route(
            "/api/devices/:device/probe/traffic/calendar",
            get(get_probe_traffic_calendar),
        )
        // Music Sources, TTS & 2.0 Web Music Requests
        .route(
            "/api/music/sources",
            get(get_music_sources).post(post_create_music_source).layer(
                axum::extract::DefaultBodyLimit::max(crate::http::limits::MAX_MUSIC_JSON_LIMIT),
            ),
        )
        .route("/api/music/sources/:id", get(get_music_source_detail))
        .route("/api/tts/voices", get(get_tts_voices))
        .route("/api/tts/config", get(get_tts_config).post(post_tts_config))
        .route(
            "/api/devices/:device/tts/config",
            post(post_device_tts_config),
        )
        .route("/api/devices/:device/music/status",post(post_music_status))
        .route(
            "/api/devices/:device/music/requests",
            get(get_device_music_requests).post(post_device_music_request),
        )
        .route(
            "/api/devices/:device/music/requests/:request",
            get(get_device_music_request_one),
        )
        .route(
            "/api/devices/:device/music/downloads",
            get(get_device_music_downloads),
        )
        // 附录 A 全部 49 条旧版 v1 兼容路由
        .merge(crate::http::legacy_routes::build_legacy_v1_router())
        // SPA static fallback
        .fallback(static_fallback)
        .layer(middleware::from_fn_with_state(state.clone(), security::protect))
        .layer(middleware::from_fn(security_headers_middleware))
        .with_state(state)
}

async fn healthz() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn readyz(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    if !check_ready(&state.stores.main).await {
        return Err(ApiError::service_unavailable("数据库未就绪。"));
    }
    Ok(Json(json!({
        "status": "ready",
        "metrics_ready": state.stores.metrics.is_some()
    })))
}

async fn db_health(
    AuthSession(_session): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let report = inspect_health(&state.stores).await?;
    Ok(Json(serde_json::to_value(report).unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginInput {
    password: String,
    new_password: Option<String>,
    #[serde(default)]
    remember: bool,
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(client): Extension<Client>,
    Json(input): Json<LoginInput>,
) -> Result<Response, ApiError> {
    let session = state.auth.login(
        &input.password,
        input.new_password.as_deref(),
        input.remember,
        &client.ip,
        &client.ua,
    ).await?;
    if input.new_password.is_some() {
        state.mcp_streams.close_user(session.user_id).await;
    }
    let secure = is_https_request(&headers, state.config.secure_origin);
    let ttl_secs = if session.persistent {
        REMEMBER_SESSION_TTL_SECS
    } else {
        SESSION_TTL_SECS
    };
    let cookie = build_set_cookie(&session.token, ttl_secs, secure);
    let body = Json(json!({
        "csrf_token": derive_csrf(&session.token),
        "expires_at": session.expires_at_ms
    }));
    let mut resp = body.into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn get_session(AuthSession(session): AuthSession) -> Json<Value> {
    Json(json!({
        "csrf_token": derive_csrf(&session.token),
        "expires_at": session.expires_at_ms
    }))
}

async fn logout(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    state.auth.logout(&session).await?;
    state.mcp_streams.close_user(session.user_id).await;
    let secure = is_https_request(&headers, state.config.secure_origin);
    let clear_cookie = build_set_cookie("", -1, secure);
    let mut resp = StatusCode::NO_CONTENT.into_response();
    if let Ok(val) = HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn get_settings(
    RecentSession(_): RecentSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let dto = read_system_settings(&state.stores.main, &state.cipher).await?;
    Ok(Json(serde_json::to_value(dto).unwrap_or_default()))
}

#[derive(Deserialize)]
struct ChangePasswordInput {
    current_password: String,
    new_password: String,
}

async fn change_password(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Extension(client): Extension<Client>,
    headers: HeaderMap,
    Json(input): Json<ChangePasswordInput>,
) -> Result<Response, ApiError> {
    state
        .auth
        .confirm_password(&session, &input.current_password, Some(&input.new_password), &client.ip, &client.ua)
        .await?;
    state.mcp_streams.close_user(session.user_id).await;
    let secure = is_https_request(&headers, state.config.secure_origin);
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(cookie) = HeaderValue::from_str(&build_set_cookie("", -1, secure)) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

async fn save_webdav(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    Json(input): Json<SaveWebDavInput>,
) -> Result<StatusCode, ApiError> {
    save_webdav_settings(&state.stores.main, &state.cipher, session.user_id, input)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_llm(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    Json(input): Json<SaveLlmInput>,
) -> Result<StatusCode, ApiError> {
    save_llm_settings(&state.stores.main, &state.cipher, session.user_id, input)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_mcp_status(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let created_at = state.auth.mcp_token_created_at(session.user_id).await?;
    Ok(Json(json!({ "created_at": created_at })))
}

#[derive(Deserialize)]
struct McpTokenAction {
    action: String,
}

async fn change_mcp_token(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    Json(input): Json<McpTokenAction>,
) -> Result<Json<Value>, ApiError> {
    match input.action.as_str() {
        "issue" => {
            let (created_at, token) = state.auth.issue_mcp_token(&session).await?;
            state.mcp_streams.close_user(session.user_id).await;
            Ok(Json(json!({ "created_at": created_at, "token": token })))
        }
        "revoke" => {
            state.auth.revoke_mcp_token(session.user_id).await?;
            state.mcp_streams.close_user(session.user_id).await;
            Ok(Json(json!({ "created_at": 0 })))
        }
        _ => Err(ApiError::bad_request("无效的 MCP 令牌操作。")),
    }
}

async fn mcp_http(
    McpAuth { user_id, .. }: McpAuth,
    State(state): State<AppState>,
    Query(query): Query<crate::integrations::McpQuery>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let reply = if let Some(value) = headers.get("mcp-session-id") {
        let Ok(id) = value.to_str() else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Some((device, tx)) = state.mcp_streams.sender(user_id, id).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if !query.device.is_empty() && query.device != device {
            return StatusCode::FORBIDDEN.into_response();
        }
        tokio::select! {
            _=tx.closed()=>return StatusCode::NOT_FOUND.into_response(),
            result=crate::integrations::handle_scoped_mcp(&state,user_id,body,&device,id)=>result,
        }
    } else {
        handle_mcp_jsonrpc(&state, user_id, body, &query.device).await
    };
    match reply {
        Some(reply) => Json(reply).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

pub(super) async fn session_ended(state: AppState, mut session: crate::auth::SessionInfo) {
    loop {
        let left = session.expires_at_ms.saturating_sub(now_unix_ms());
        if left <= 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(left.min(15_000) as u64)).await;
        match state.auth.verify_session(&session.token).await {
            Ok(current) => session = current,
            Err(_) => return,
        }
    }
}

/// 提取客户端来源 IP：优先采用真实套接字地址，仅在显式开启 Cloudflare 代理模式时信任转发头。
fn extract_client_ip(
    connect_info: Option<&ConnectInfo<std::net::SocketAddr>>,
    headers: &HeaderMap,
    behind_cloudflare: bool,
) -> String {
    if behind_cloudflare {
        if let Some(ip) = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return ip.to_owned();
        }
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return ip.to_owned();
        }
    }
    if let Some(ConnectInfo(addr)) = connect_info {
        return addr.ip().to_string();
    }
    "127.0.0.1".to_owned()
}

/// 当未显式配置 `GH_PUBLIC_URL` 时，从当前请求的 Host 与协议推导配对展示 origin。
fn resolve_pairing_origin(state: &AppState, headers: &HeaderMap) -> String {
    if !state.config.public_origin.is_empty() {
        return state.config.public_origin.clone();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(host) = host else {
        return String::new();
    };
    let scheme = if is_https_request(headers, state.config.secure_origin) {
        "https"
    } else {
        "http"
    };
    format!("{scheme}://{host}")
}

/// 将数据库中的一条 `browser_events` 记录转换为标准 SSE `Event`。
fn browser_row_to_sse(row: crate::workbench::BrowserEventRow) -> Event {
    let data = if row.event_type == "device.changed" {
        json!({ "device_id": row.device_id }).to_string()
    } else if row.payload_json.trim().is_empty() {
        "{}".to_owned()
    } else {
        row.payload_json
    };
    Event::default()
        .id(row.id.to_string())
        .event(row.event_type)
        .data(data)
}

async fn send_browser_event(
    tx: &tokio::sync::mpsc::Sender<Result<Event, Infallible>>,
    event: Event,
) -> Result<(), ()> {
    tx.send_timeout(Ok(event), Duration::from_secs(5)).await.map_err(|_| ())
}

async fn replay_browser_events(
    state: &AppState,
    session: &crate::auth::SessionInfo,
    tx: &tokio::sync::mpsc::Sender<Result<Event, Infallible>>,
    cursor: &mut i64,
) -> Result<(), ()> {
    use crate::workbench::events::{event_window, events_after, EVENT_PAGE_LIMIT};
    loop {
        if now_unix_ms() >= session.expires_at_ms
            || state.auth.verify_session(&session.token).await.is_err() { return Err(()); }
        let batch = events_after(&state.stores.main, *cursor, state.config.demo_devices)
            .await.map_err(|_| ())?;
        // Check retention after reading so a prune between pages cannot silently skip events.
        let window = event_window(&state.stores.main).await.map_err(|_| ())?;
        if *cursor < window.oldest.saturating_sub(1) || *cursor > window.latest {
            *cursor = window.latest;
            send_browser_event(tx, Event::default().id(cursor.to_string()).event("refresh").data("{}")).await?;
            return Ok(());
        }
        let count = batch.len();
        for row in batch {
            if now_unix_ms() >= session.expires_at_ms { return Err(()); }
            let id = row.id;
            send_browser_event(tx, browser_row_to_sse(row)).await?;
            *cursor = id;
        }
        if count < EVENT_PAGE_LIMIT as usize { return Ok(()); }
    }
}

async fn core_events_sse(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    use crate::workbench::events::{
        event_window, resume_cursor, SSE_HEARTBEAT_SECS,
        SSE_RETRY_MS,
    };

    // 先订阅变更与事件总线，再读取游标窗口，消除订阅与查询之间的事件空窗。
    let mut db_rx = state.stores.main.subscribe_changes();
    let mut bus_rx = state.events.subscribe();
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(128);
    let task_state = state.clone();
    let stream_session = session.clone();
    tokio::spawn(async move {
        let Ok(win) = event_window(&task_state.stores.main).await else { return };
        let mut cursor = match resume_cursor(last_event_id.as_deref(), win.oldest, win.latest) {
            Some(c) => {
                if send_browser_event(&tx, Event::default()
                        .retry(Duration::from_millis(SSE_RETRY_MS))
                        .comment("connected")).await
                    .is_err()
                {
                    return;
                }
                c
            }
            None => {
                if send_browser_event(&tx, Event::default()
                        .retry(Duration::from_millis(SSE_RETRY_MS))
                        .id(win.latest.to_string())
                        .event("refresh")
                        .data("{}")).await
                    .is_err()
                {
                    return;
                }
                win.latest
            }
        };

        if replay_browser_events(&task_state, &session, &tx, &mut cursor).await.is_err() { return; }

        let mut last_refresh_seq = task_state.events.refresh_seq();
        let mut heartbeat = tokio::time::interval(Duration::from_secs(SSE_HEARTBEAT_SECS));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        heartbeat.tick().await;

        loop {
            tokio::select! {
                _ = tx.closed() => break,
                _ = heartbeat.tick() => {
                    if now_unix_ms() >= session.expires_at_ms
                        || task_state.auth.verify_session(&session.token).await.is_err()
                    {
                        break;
                    }
                    if send_browser_event(&tx, Event::default().comment("heartbeat")).await.is_err() {
                        break;
                    }
                }
                recv = db_rx.recv() => {
                    if matches!(recv, Err(tokio::sync::broadcast::error::RecvError::Closed)) { break; }
                    if replay_browser_events(&task_state, &session, &tx, &mut cursor).await.is_err() { break; }
                }
                bus = bus_rx.recv() => {
                    if now_unix_ms() >= session.expires_at_ms
                        || task_state.auth.verify_session(&session.token).await.is_err()
                    {
                        break;
                    }
                    match bus {
                        Ok(CoreSseEvent::DeviceChanged { .. }) => {
                            if replay_browser_events(&task_state, &session, &tx, &mut cursor).await.is_err() { break; }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        Ok(CoreSseEvent::Refresh {}) | Err(_) => {
                            let cur_seq = task_state.events.refresh_seq();
                            if cur_seq != last_refresh_seq || bus.is_err() {
                                last_refresh_seq = cur_seq;
                                let Ok(cur_win) = event_window(&task_state.stores.main).await else { break };
                                cursor = cur_win.latest;
                                if send_browser_event(&tx, Event::default()
                                        .id(cursor.to_string())
                                        .event("refresh")
                                        .data("{}")).await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }
                        Ok(CoreSseEvent::MusicSourceVerified { source_id }) => {
                            if send_browser_event(&tx, Event::default()
                                    .event("music.source.verified")
                                    .data(json!({ "source_id": source_id }).to_string())).await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(CoreSseEvent::MusicDeviceSync { device_id }) => {
                            if send_browser_event(&tx, Event::default()
                                    .event("music.device.sync")
                                    .data(json!({ "device_id": device_id }).to_string())).await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(CoreSseEvent::TtsDeviceSync { device_id }) => {
                            if send_browser_event(&tx, Event::default()
                                    .event("tts.device.sync")
                                    .data(json!({ "device_id": device_id }).to_string())).await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(CoreSseEvent::MusicRequest {
                            request_id,
                            device_id,
                            state: req_state,
                            version,
                        }) => {
                            let uid = session.user_id;
                            let rid = request_id.clone();
                            let device = device_id.clone();
                            let visible = task_state.stores.main.read(move |db| db.query_row(
                                "SELECT (SELECT action FROM music_requests WHERE request_id=?1 AND device_id=?2 AND user_id=?3)",
                                rusqlite::params![rid, device, uid], |row| row.get::<_, Option<String>>(0),
                            )).await;
                            let action = match visible { Ok(Some(action)) => action, Ok(None) => continue, Err(_) => break };
                            if send_browser_event(&tx, Event::default().event("music.request").data(
                                    json!({
                                        "request_id": request_id,
                                        "device_id": device_id,
                                        "state": req_state,
                                        "action": action,
                                        "version": version
                                    })
                                    .to_string(),
                                )).await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            }
        }
    });

    let stream = tokio_stream::wrappers::ReceiverStream::new(rx)
        .take_until(session_ended(state, stream_session));
    let mut resp = Sse::new(stream).into_response();
    resp.headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

#[derive(Deserialize)]
struct ProbeLiveQuery {
    device: Option<String>,
}

async fn probes_live_sse(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Query(query): Query<ProbeLiveQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    if let Some(ref dev_id) = query.device {
        // 开启单设备探针流前先执行统一资格校验（SSH/撤销/演示均拒绝）。
        map_probe_access_err(check_probe_access(&state.stores.main, dev_id, false).await)?;
    }

    // 先订阅广播再构造初始快照，避免快照与订阅间隙丢失实时事件（D3 修复）。
    let rx = state.probe_live.subscribe();

    let all_devices = list_devices_with_probes(
        &state.stores.main,
        &state.hub,
        &state.probe_runtime,
        &state.probe_windows,
        &state.probe_host_cache,
        state.config.demo_devices,
    )
    .await?;
    let mut snapshot_map = BTreeMap::new();
    for dev in all_devices {
        if let Some(ref filter_id) = query.device {
            if &dev.id != filter_id {
                continue;
            }
        }
        if !dev.ssh_managed && !dev.is_demo && !dev.revoked {
            snapshot_map.insert(dev.id, dev.probe);
        }
    }

    let initial_event = Event::default()
        .event("snapshot")
        .data(json!({ "devices": snapshot_map }).to_string());
    let initial = stream::once(async move { Ok::<Event, Infallible>(initial_event) });

    let filter_device = query.device;
    let resync_state = state.clone();
    let updates = BroadcastStream::new(rx).filter_map(move |msg| {
        let filter = filter_device.clone();
        let st = resync_state.clone();
        async move {
            match msg {
                Err(_) => {
                    // 慢订阅者广播滞后时主动下发最新快照重同步，避免静默漏帧（D3 修复）。
                    if let Ok(devs) = list_devices_with_probes(
                        &st.stores.main,
                        &st.hub,
                        &st.probe_runtime,
                        &st.probe_windows,
                        &st.probe_host_cache,
                        st.config.demo_devices,
                    )
                    .await
                    {
                        let mut map = BTreeMap::new();
                        for d in devs {
                            if let Some(ref f) = filter {
                                if &d.id != f {
                                    continue;
                                }
                            }
                            if !d.ssh_managed && !d.is_demo && !d.revoked {
                                map.insert(d.id, d.probe);
                            }
                        }
                        return Some(Ok(Event::default()
                            .event("snapshot")
                            .data(json!({ "devices": map }).to_string())));
                    }
                    None
                }
                Ok(ProbeLiveEvent::TcpDelta { kind, tcp }) => {
                    if filter.as_deref().is_some_and(|f| f != tcp.device_id)
                        || check_probe_access(&st.stores.main, &tcp.device_id, false).await.is_err() {
                        return None;
                    }
                    Some(Ok(Event::default()
                        .event("probe.delta")
                        .data(json!({ "kind": kind, "tcp": tcp }).to_string())))
                }
                Ok(ProbeLiveEvent::HostDelta { kind, host }) => {
                    if filter.as_deref().is_some_and(|f| f != host.device_id)
                        || check_probe_access(&st.stores.main, &host.device_id, false).await.is_err() {
                        return None;
                    }
                    Some(Ok(Event::default()
                        .event("probe.delta")
                        .data(json!({ "kind": kind, "host": host }).to_string())))
                }
                Ok(ProbeLiveEvent::Reset { device_id }) => {
                    if filter.as_deref().is_some_and(|f| f != device_id) {
                        return None;
                    }
                    Some(Ok(Event::default()
                        .event("probe.reset")
                        .data(json!({ "device_id": device_id }).to_string())))
                }
                Ok(ProbeLiveEvent::Snapshot { mut devices }) => {
                    if let Some(id) = filter {
                        devices.retain(|key, _| key == &id);
                    }
                    let allowed = st.stores.main.read(|conn| {
                        let mut stmt = conn.prepare(
                            "SELECT d.id FROM devices d WHERE d.is_demo=0 AND d.id!='__chat__'
                             AND EXISTS(SELECT 1 FROM device_credentials c WHERE c.device_id=d.id AND c.revoked_at IS NULL)
                             AND NOT EXISTS(SELECT 1 FROM device_ssh_credentials s WHERE s.device_id=d.id)")?;
                        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                        rows.collect::<rusqlite::Result<std::collections::HashSet<_>>>()
                    }).await.ok()?;
                    devices.retain(|key, _| allowed.contains(key));
                    Some(Ok(Event::default()
                        .event("snapshot")
                        .data(json!({ "devices": devices }).to_string())))
                }
            }
        }
    });

    Ok(Sse::new(
        initial
            .chain(updates)
            .take_until(session_ended(state, session)),
    )
    .keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

async fn get_pairing(
    RecentSession(_): RecentSession,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<Value> {
    let origin = resolve_pairing_origin(&state, &headers);
    let info = build_pairing_info(&state.agent_keys, &origin, &state.config.tls_fingerprint);
    Json(serde_json::to_value(info).unwrap_or_default())
}

async fn rotate_pairing(
    RecentSession(_): RecentSession,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    state
        .agent_keys
        .rotate_node_key()
        .map_err(|e| ApiError::conflict(e.to_string()))?;
    let origin = resolve_pairing_origin(&state, &headers);
    let info = build_pairing_info(&state.agent_keys, &origin, &state.config.tls_fingerprint);
    Ok(Json(serde_json::to_value(info).unwrap_or_default()))
}

async fn agent_pair(
    State(state): State<AppState>,
    connect_info: Option<ConnectInfo<std::net::SocketAddr>>,
    headers: HeaderMap,
    Json(input): Json<Enrollment>,
) -> Result<Response, ApiError> {
    let client_ip = extract_client_ip(
        connect_info.as_ref(),
        &headers,
        state.config.behind_cloudflare,
    );
    let Some(reservation) = state.pair_limiter.reserve(&client_ip) else {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": PairError::RateLimited.to_string() })),
        )
            .into_response();
        resp.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
        return Ok(resp);
    };

    let result = redeem_pairing(&state.stores.main, &state.agent_keys, input).await;
    if !matches!(&result, Err(PairError::InvalidKey)) {
        reservation.refund();
    }
    let res = result.map_err(|e| match e {
            PairError::InvalidKey => ApiError::unauthorized(e.to_string()),
            PairError::RateLimited => ApiError::too_many_requests(e.to_string()),
            PairError::Revoked => ApiError::forbidden(e.to_string()),
            PairError::InvalidInput(_) => ApiError::bad_request(e.to_string()),
            PairError::Db(db) => ApiError::from(db),
        })?;
    if let Some(peer) = state.hub.get_peer(&res.device_id) {
        state.hub.validate_peer_generation(&res.device_id, peer.conn_gen).await;
    }
    state.events.device_changed(res.device_id.clone());
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(res).unwrap_or_default()),
    )
        .into_response())
}

async fn agent_connect_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    connect_info: Option<ConnectInfo<std::net::SocketAddr>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // 对齐 Go `hub.go`：拒绝带浏览器 Origin 头的 WebSocket 升级请求。
    if headers.contains_key(header::ORIGIN) {
        return Err(ApiError::forbidden("禁止浏览器直接建立节点连接。"));
    }
    let ip = extract_client_ip(
        connect_info.as_ref(),
        &headers,
        state.config.behind_cloudflare,
    );
    let hub = state.hub.clone();
    Ok(ws.on_upgrade(move |socket| hub.handle_socket(socket, ip)))
}

async fn get_devices(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let devices = list_devices_with_probes(
        &state.stores.main,
        &state.hub,
        &state.probe_runtime,
        &state.probe_windows,
        &state.probe_host_cache,
        state.config.demo_devices,
    )
    .await?;
    let free_chat = free_chat_status(&state.stores.main, &state.cipher).await?;
    Ok(Json(json!({
        "devices": devices,
        "commands": builtin_commands(),
        "free_chat": free_chat
    })))
}

#[derive(Deserialize)]
struct ReorderDevicesInput {
    device_ids: Vec<String>,
}

async fn post_reorder_devices(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Json(input): Json<ReorderDevicesInput>,
) -> Result<StatusCode, ApiError> {
    reorder_devices(&state.stores.main, &input.device_ids).await?;
    if let Some(first) = input.device_ids.first() {
        state.events.device_changed(first.clone());
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RenameInput {
    name: String,
}

async fn post_rename_device(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(input): Json<RenameInput>,
) -> Result<Json<Value>, ApiError> {
    let name = rename_device(&state.stores.main, &device, session.user_id, &input.name)
        .await
        .map_err(map_device_op_err)?;
    state.events.device_changed(device.clone());
    Ok(Json(json!({ "id": device, "name": name })))
}

#[derive(Deserialize)]
struct PolicyInput {
    auto_approve: bool,
}

async fn post_device_policy(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(input): Json<PolicyInput>,
) -> Result<StatusCode, ApiError> {
    let ok = set_device_auto_approve(
        &state.stores.main,
        &device,
        session.user_id,
        input.auto_approve,
    )
    .await?;
    if !ok {
        return Err(ApiError::not_found("设备不存在。"));
    }
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

async fn get_device_connection(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let history = get_connection_history(&state.stores.main, &device)
        .await
        .map_err(map_device_op_err)?;
    Ok(Json(serde_json::to_value(history).unwrap_or_default()))
}

#[derive(Deserialize)]
struct QueueOperationInput {
    kind: String,
    #[serde(default)]
    hours: i32,
}

async fn post_device_operation(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(input): Json<QueueOperationInput>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let id = queue_operation(
        &state.stores.main,
        &state.agent_keys,
        &device,
        session.user_id,
        &input.kind,
        input.hours,
    )
    .await
    .map_err(map_device_op_err)?;
    state.hub.wake_outbox(&device);
    state.events.device_changed(device);
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": id }))))
}

/// 处理清除指定设备已结束远程运维记录的请求。
async fn post_clear_device_operations(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<StatusCode, ApiError> {
    clear_device_operations(
        &state.stores.main,
        &state.agent_keys,
        &device,
        session.user_id,
    )
    .await
    .map_err(map_device_op_err)?;
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_revoke_device(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _operation = state.ssh_sessions.lock_device(&device).await;
    revoke_device(&state.stores.main, &device, session.user_id)
        .await
        .map_err(map_device_op_err)?;
    crate::fleet::ssh_session::retire_ssh_transport(&state, &device).await;
    state.hub.disconnect_peer(&device);
    state.probe_windows.clear_device(&device);
    state.probe_host_cache.clear_device(&device);
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_restore_device(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<StatusCode, ApiError> {
    restore_device(&state.stores.main, &device, session.user_id)
        .await
        .map_err(map_device_op_err)?;
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_delete_device(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _operation = state.ssh_sessions.lock_device(&device).await;
    delete_device(&state.stores.main, &device, session.user_id)
        .await
        .map_err(map_device_op_err)?;
    crate::fleet::ssh_session::retire_ssh_transport(&state, &device).await;
    state.hub.disconnect_peer(&device);
    let _ = process_purge_queue(
        &state.stores,
        &state.probe_runtime,
        &state.probe_windows,
        &state.probe_host_cache,
        &state.probe_live,
    )
    .await;
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_create_ssh(
    RecentSession(_): RecentSession,
    State(state): State<AppState>,
    Json(input): Json<CreateSshInput>,
) -> Result<Json<Value>, ApiError> {
    let created = create_ssh_device(&state.stores.main, &state.cipher, input)
        .await
        .map_err(|e| match e {
            SshError::Invalid(_) => ApiError::bad_request(e.to_string()),
            SshError::NotFound => ApiError::not_found(e.to_string()),
            SshError::Cipher => ApiError::internal(e.to_string()),
            SshError::Db(d) => ApiError::from(d),
        })?;
    state.events.device_changed(created.device_id.clone());
    Ok(Json(serde_json::to_value(created).unwrap_or_default()))
}

async fn get_device_ssh(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let _operation = state.ssh_sessions.lock_device(&device).await;
    let mut status = get_ssh_status(&state.stores.main, &device)
        .await
        .map_err(|e| match e {
            SshError::NotFound => ApiError::not_found(e.to_string()),
            other => ApiError::internal(other.to_string()),
        })?;
    if let Some(rec) = state.ssh_sessions.get(&device) {
        status.phase = Some(rec.phase);
        if rec.phase == gh_protocol::SshSessionPhase::AwaitingHostKey && status.host_key_fp.is_empty() {
            status.pending_host_key = Some(crate::fleet::PendingHostKey {
                generation: rec.generation,
                host_key_fp: rec.host_key_fp,
            });
        }
    }
    if status.keep_connected && !status.enabled && status.phase.is_none() {
        status.phase = Some(gh_protocol::SshSessionPhase::Reconnecting);
    }
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
}

async fn confirm_device_ssh_key(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(pending): Json<crate::fleet::PendingHostKey>,
) -> Result<StatusCode, ApiError> {
    crate::fleet::confirm_ssh_host_key(&state, &device, session.user_id, pending)
        .await
        .map_err(|e| match e {
            SshError::Invalid(msg) => ApiError::bad_request(msg),
            other => ApiError::internal(other.to_string()),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct MessagesQuery {
    before: Option<i64>,
}

async fn get_device_messages(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<Value>, ApiError> {
    if let Some(b) = query.before {
        if b <= 0 {
            return Err(ApiError::bad_request("消息游标无效。"));
        }
    }
    let page = get_messages_page(&state.stores.main, &device, query.before)
        .await
        .map_err(map_chat_err)?;
    Ok(Json(serde_json::to_value(page).unwrap_or_default()))
}

#[derive(Deserialize)]
struct SendMessageInput {
    text: String,
}

/// 发送设备聊天消息，同时兼容 JSON 文本与 `multipart/form-data` 图片上传，并派发快捷指令或 AI 大脑任务。
async fn post_device_message(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let is_multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("multipart/form-data"));

    let (text, uploads) = if is_multipart {
        let mut multipart = Multipart::from_request(req, &state)
            .await
            .map_err(|_| ApiError::bad_request("无法解析 multipart 表单请求。"))?;
        let mut text = String::new();
        let mut attachments = Vec::new();
        while let Some(field) = multipart
            .next_field()
            .await
            .map_err(|_| ApiError::bad_request("multipart 字段解析失败。"))?
        {
            let name = field.name().unwrap_or("").to_owned();
            if name == "text" {
                text = field
                    .text()
                    .await
                    .map_err(|_| ApiError::bad_request("消息文本字段无效。"))?;
                continue;
            }
            if name == "images" || name == "image" || name == "file" {
                if attachments.len() >= 4 {
                    return Err(ApiError::bad_request("单条消息最多附带 4 张图片。"));
                }
                let file_name = field.file_name().unwrap_or("image.bin").to_owned();
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|_| ApiError::bad_request("读取图片内容失败。"))?;
                if bytes.is_empty() || bytes.len() > attachments::MAX_IMAGE {
                    return Err(ApiError::bad_request("图片大小无效或超过 5 MiB 限制。"));
                }
                attachments.push((file_name, bytes));
            }
        }
        (text, attachments)
    } else {
        let Json(input) = Json::<SendMessageInput>::from_request(req, &state)
            .await
            .map_err(|_| ApiError::bad_request("消息请求 JSON 格式无效。"))?;
        (input.text, Vec::new())
    };

    let mut images = Vec::new();
    if !uploads.is_empty() {
        if device != "__chat__" && crate::workbench::match_quick_command(&text).is_some() {
            return Err(ApiError::bad_request("快捷指令不支持携带图片。"));
        }
        if text.trim().chars().count() > 2000 {
            return Err(ApiError::bad_request("消息最多 2000 个字符。"));
        }
        let config = read_system_settings(&state.stores.main, &state.cipher)
            .await?
            .webdav;
        for (name, bytes) in uploads {
            match attachments::store(&state, &config, Some(name), bytes.to_vec()).await {
                Ok(image) => images.push(image),
                Err(e) => {
                    attachments::rollback(&state, &images).await;
                    return Err(ApiError::bad_request(e));
                }
            }
        }
    }

    submit_chat(state, device, session.user_id, text, images, None).await
}

async fn submit_chat(
    state: AppState,
    device: String,
    user: i64,
    text: String,
    images: Vec<attachments::StoredImage>,
    retry: Option<String>,
) -> Result<StatusCode, ApiError> {
    let online = state.hub.get_peer(&device).is_some();
    let outcome = submit_user_message(
        &state.stores.main,
        &state.cipher,
        user,
        &device,
        &text,
        images.clone(),
        online,
        retry,
    )
    .await;
    let outcome = match outcome {
        Ok(v) => v,
        Err(e) => {
            attachments::rollback(&state, &images).await;
            return Err(map_chat_err(e));
        }
    };

    if outcome.wake_outbox {
        state.hub.wake_outbox(&device);
    }
    if let Some(brain_tid) = outcome.brain_task_id {
        crate::brain::spawn_brain_task(state.clone(), brain_tid);
    }
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_clear_messages(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<StatusCode, ApiError> {
    clear_device_messages(&state.stores.main, &device, session.user_id)
        .await
        .map_err(map_chat_err)?;
    state.hub.wake_outbox(&device);
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_task_control(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path((device, task, action)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    if action == "retry" {
        use rusqlite::OptionalExtension;
        let (dev, tid) = (device.clone(), task.clone());
        let (text,expected,files)=state.stores.main.read(move|db|{
            let row=db.query_row("SELECT t.prompt,m.payload_json FROM tasks t LEFT JOIN chat_messages m ON m.task_id=t.id AND m.sender='user'
                WHERE t.id=?1 AND t.device_id=?2 AND t.state IN ('failed','expired') AND t.source IN ('brain','quick','chat')",
                rusqlite::params![tid,dev],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).optional()?;
            let Some((text,payload))=row else{return Ok(None)};
            let expected=payload.and_then(|s|serde_json::from_str::<Value>(&s).ok()).and_then(|v|v["attachments"].as_array().map(Vec::len));
            let mut stmt=db.prepare("SELECT id,name,sha256 FROM attachments WHERE task_id=?1 AND upload_id GLOB 'user_*' ORDER BY upload_id LIMIT 5")?;
            let rows=stmt.query_map([tid],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?.collect::<Result<Vec<_>,_>>()?;
            Ok(Some((text,expected,rows)))
        }).await?.ok_or_else(||ApiError::conflict("任务不存在或不允许重试。"))?;
        if expected.is_some_and(|n| n == 0 || n != files.len()) || files.len() > 4 {
            return Err(ApiError::gone("原消息图片已过期，请重新添加图片。"));
        }
        let config = read_system_settings(&state.stores.main, &state.cipher)
            .await?
            .webdav;
        let mut images = Vec::new();
        for (id, name, digest) in files {
            let result = async {
                let data = attachments::read(&state, &id, false)
                    .await?
                    .ok_or("原消息图片已过期，请重新添加图片。")?;
                if gh_protocol::sha256_hex(&data) != digest {
                    return Err("原消息图片校验失败。".to_owned());
                }
                attachments::store(&state, &config, Some(name), data).await
            }
            .await;
            match result {
                Ok(img) => images.push(img),
                Err(e) => {
                    attachments::rollback(&state, &images).await;
                    return Err(ApiError::bad_request(e));
                }
            }
        }
        return submit_chat(state, device, session.user_id, text, images, Some(task)).await;
    }
    let ok = control_task(&state.stores.main, session.user_id, &device, &task, &action).await?;
    if !ok {
        return Err(ApiError::not_found("任务不存在或操作无效。"));
    }
    state.hub.wake_outbox(&device);
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ConfirmDecisionInput {
    approve: bool,
}

async fn post_confirm_decision(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path((device, confirmation)): Path<(String, String)>,
    Json(input): Json<ConfirmDecisionInput>,
) -> Result<StatusCode, ApiError> {
    let ok = decide_confirmation(
        &state.stores.main,
        &device,
        &confirmation,
        session.user_id,
        input.approve,
    )
    .await?;
    if !ok {
        return Err(ApiError::not_found("待确认项不存在或已处理。"));
    }
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

// =========================================================================
// 2.0 Probe HTTP Endpoints (Stage 1 §4.3 & Stage 3 D06)
// =========================================================================

async fn get_device_probe(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let detail = build_device_probe_detail(
        &state.stores.main,
        &state.probe_runtime,
        &state.probe_windows,
        &auth_dev,
        state.probe_host_cache.latest_snapshot(&device),
    )
    .await?;
    Ok(Json(serde_json::to_value(detail).unwrap_or_default()))
}

#[derive(Deserialize)]
struct ProbeConfigUpdateInput {
    expected_revision: u64,
    enabled: bool,
    host_enabled: Option<bool>,
    period_ms: Option<u32>,
}

async fn post_device_probe(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(input): Json<ProbeConfigUpdateInput>,
) -> Result<Json<Value>, ApiError> {
    let auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, input.enabled).await)?;
    if input.enabled && state.stores.metrics.is_none() {
        return Err(ApiError::service_unavailable(
            "指标库不可用，当前禁止开启探针采集。",
        ));
    }
    if input.host_enabled == Some(true) && !auth_dev.host_supported {
        return Err(ApiError::unprocessable(
            "该设备未声明 host_v1 能力，不支持开启主机资源采样。",
        ));
    }
    let capability_supported =
        auth_dev.protocol_version >= 1 && auth_dev.fields.iter().any(|f| f == "tcping_v1");

    update_device_probe_config(
        &state.stores.main,
        &device,
        session.user_id,
        input.expected_revision,
        input.enabled,
        input.host_enabled,
        input.period_ms,
        capability_supported,
    )
    .await
    .map_err(|e| match e {
        ProbeConfigError::RevisionConflict => ApiError::conflict(e.to_string()),
        ProbeConfigError::InvalidPeriod => ApiError::bad_request(e.to_string()),
        ProbeConfigError::Unsupported => ApiError::unprocessable(e.to_string()),
        ProbeConfigError::Db(d) => ApiError::from(d),
    })?;

    if !input.enabled {
        state.probe_runtime.invalidate(&device);
        state.probe_live.publish_reset(&device);
    }
    // Dispatch snapshot only AFTER main DB transaction committed (Stage 3 D06.2).
    state.hub.push_probe_config(&device).await;
    state.events.device_changed(device.clone());

    let updated_auth =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let detail = build_device_probe_detail(
        &state.stores.main,
        &state.probe_runtime,
        &state.probe_windows,
        &updated_auth,
        state.probe_host_cache.latest_snapshot(&device),
    )
    .await?;
    Ok(Json(serde_json::to_value(detail).unwrap_or_default()))
}

#[derive(Deserialize)]
struct CreateTargetHttpInput {
    expected_revision: u64,
    label: String,
    host: String,
    port: u16,
    family: gh_protocol::ProbeFamily,
    interval_ms: u32,
    timeout_ms: u32,
    enabled: bool,
}

async fn post_create_probe_target(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(input): Json<CreateTargetHttpInput>,
) -> Result<Json<Value>, ApiError> {
    let _auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let target_input = TargetInput {
        label: input.label,
        host: input.host,
        port: input.port,
        family: input.family,
        interval_ms: input.interval_ms,
        timeout_ms: input.timeout_ms,
        enabled: input.enabled,
    };
    let (created_target_id, _) = create_probe_target(
        &state.stores.main,
        &device,
        session.user_id,
        input.expected_revision,
        &target_input,
        state.config.probe_allow_private,
    )
    .await
    .map_err(map_target_repo_err)?;

    state.hub.push_probe_config(&device).await;
    state.events.device_changed(device.clone());

    let updated_auth =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let detail = build_device_probe_detail(
        &state.stores.main,
        &state.probe_runtime,
        &state.probe_windows,
        &updated_auth,
        state.probe_host_cache.latest_snapshot(&device),
    )
    .await?;
    let mut val = serde_json::to_value(detail).unwrap_or_default();
    if let Some(obj) = val.as_object_mut() {
        obj.insert("active_target_id".into(), json!(created_target_id));
    }
    Ok(Json(val))
}

async fn post_update_probe_target(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path((device, target)): Path<(String, String)>,
    Json(patch): Json<TargetPatch>,
) -> Result<Json<Value>, ApiError> {
    let _auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let (active_target_id, _) = update_probe_target(
        &state.stores.main,
        &device,
        &target,
        session.user_id,
        patch,
        state.config.probe_allow_private,
    )
    .await
    .map_err(map_target_repo_err)?;

    state.hub.push_probe_config(&device).await;
    if let Err(err) = purge_retired_targets(&state.stores, &state.probe_windows).await {
        tracing::warn!(error = %err, "retired target purge failed after target update");
    }
    state.events.device_changed(device.clone());

    let updated_auth =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let detail = build_device_probe_detail(
        &state.stores.main,
        &state.probe_runtime,
        &state.probe_windows,
        &updated_auth,
        state.probe_host_cache.latest_snapshot(&device),
    )
    .await?;
    let mut val = serde_json::to_value(detail).unwrap_or_default();
    if let Some(obj) = val.as_object_mut() {
        obj.insert("active_target_id".into(), json!(active_target_id));
    }
    Ok(Json(val))
}

#[derive(Deserialize)]
struct DeleteTargetInput {
    expected_revision: u64,
}

async fn post_delete_probe_target(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path((device, target)): Path<(String, String)>,
    Json(input): Json<DeleteTargetInput>,
) -> Result<Json<Value>, ApiError> {
    let _auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    retire_probe_target(
        &state.stores.main,
        &device,
        &target,
        session.user_id,
        input.expected_revision,
    )
    .await
    .map_err(map_target_repo_err)?;

    state.hub.push_probe_config(&device).await;
    if let Err(err) = purge_retired_targets(&state.stores, &state.probe_windows).await {
        tracing::warn!(error = %err, "retired target purge failed after target delete");
    }
    state.events.device_changed(device.clone());

    let updated_auth =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let detail = build_device_probe_detail(
        &state.stores.main,
        &state.probe_runtime,
        &state.probe_windows,
        &updated_auth,
        state.probe_host_cache.latest_snapshot(&device),
    )
    .await?;
    Ok(Json(serde_json::to_value(detail).unwrap_or_default()))
}

#[derive(Deserialize)]
struct ReorderTargetsInput {
    target_ids: Vec<String>,
}

async fn post_reorder_probe_targets(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(input): Json<ReorderTargetsInput>,
) -> Result<Json<Value>, ApiError> {
    let _auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    reorder_probe_targets(&state.stores.main, &device, &input.target_ids).await?;
    state.events.device_changed(device.clone());

    let updated_auth =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let detail = build_device_probe_detail(
        &state.stores.main,
        &state.probe_runtime,
        &state.probe_windows,
        &updated_auth,
        state.probe_host_cache.latest_snapshot(&device),
    )
    .await?;
    Ok(Json(serde_json::to_value(detail).unwrap_or_default()))
}

#[derive(Deserialize)]
struct HistoryQuery {
    from: i64,
    to: i64,
    #[serde(default = "default_step")]
    step: String,
    cursor: Option<String>,
}

fn default_step() -> String {
    "auto".to_owned()
}

async fn get_probe_target_history(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path((device, target)): Path<(String, String)>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Value>, ApiError> {
    if q.from < 0 || q.to <= q.from || !matches!(q.step.as_str(), "auto" | "raw" | "1m" | "1h") {
        return Err(ApiError::bad_request(
            "历史查询需要 0 <= from < to 和有效步长。",
        ));
    }
    let _auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    if target_belongs_to_device(&state.stores.main, &device, &target)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("监测目标不存在或不属于该设备。"));
    }
    let metrics = state.stores.metrics_store()?;
    if q.cursor
        .as_deref()
        .is_some_and(|c| parse_raw_cursor(c).is_none() || q.step != "raw")
    {
        return Err(ApiError::bad_request(
            "原始记录分页需要有效游标和 step=raw。",
        ));
    }
    let history = query_target_history(
        metrics,
        &device,
        &target,
        q.from,
        q.to,
        &q.step,
        q.cursor.as_deref(),
    )
    .await?;
    Ok(Json(serde_json::to_value(history).unwrap_or_default()))
}

async fn get_probe_host_history(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Value>, ApiError> {
    if q.from < 0 || q.to <= q.from || !matches!(q.step.as_str(), "auto" | "raw" | "1m" | "1h") {
        return Err(ApiError::bad_request(
            "历史查询需要 0 <= from < to 和有效步长。",
        ));
    }
    let _auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let metrics = state.stores.metrics_store()?;
    let history = query_host_history(metrics, &device, q.from, q.to, &q.step).await?;
    Ok(Json(serde_json::to_value(history).unwrap_or_default()))
}

#[derive(Deserialize)]
struct TrafficCalendarQuery {
    #[serde(default)]
    month: String,
}

async fn get_probe_traffic_calendar(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Query(q): Query<TrafficCalendarQuery>,
) -> Result<Json<Value>, ApiError> {
    let trimmed = q.month.trim().to_owned();
    let requested = if trimmed.is_empty() {
        None
    } else if is_valid_month_key(&trimmed) {
        Some(trimmed)
    } else {
        return Err(ApiError::bad_request("月份格式须为 YYYY-MM（例如 2027-01）。"));
    };
    let _auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let metrics = state.stores.metrics_store()?;
    let calendar = query_traffic_calendar(metrics, &device, requested).await?;
    Ok(Json(serde_json::to_value(calendar).unwrap_or_default()))
}

async fn get_probe_presets(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let presets = list_probe_presets(&state.stores.main).await?;
    Ok(Json(json!({ "presets": presets })))
}

async fn post_create_probe_preset(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Json(input): Json<ProbeTargetPresetInput>,
) -> Result<Json<Value>, ApiError> {
    let created = create_probe_preset(
        &state.stores.main,
        session.user_id,
        &input,
        state.config.probe_allow_private,
    )
    .await
    .map_err(map_preset_repo_err)?;
    Ok(Json(serde_json::to_value(created).unwrap_or_default()))
}

async fn post_update_probe_preset(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(preset): Path<String>,
    Json(input): Json<ProbeTargetPresetInput>,
) -> Result<Json<Value>, ApiError> {
    let (updated, affected_devices) = update_probe_preset(
        &state.stores.main,
        &preset,
        session.user_id,
        &input,
        state.config.probe_allow_private,
    )
    .await
    .map_err(map_preset_repo_err)?;
    for dev in &affected_devices {
        state.hub.push_probe_config(dev).await;
    }
    if let Err(err) = purge_retired_targets(&state.stores, &state.probe_windows).await {
        tracing::warn!(error = %err, "retired target purge failed after preset update");
    }
    for dev in affected_devices {
        state.events.device_changed(dev);
    }
    Ok(Json(serde_json::to_value(updated).unwrap_or_default()))
}

async fn post_delete_probe_preset(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(preset): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let affected_devices = delete_probe_preset(&state.stores.main, &preset, session.user_id)
        .await
        .map_err(map_preset_repo_err)?;
    for dev in &affected_devices {
        state.hub.push_probe_config(dev).await;
    }
    if let Err(err) = purge_retired_targets(&state.stores, &state.probe_windows).await {
        tracing::warn!(error = %err, "retired target purge failed after preset delete");
    }
    for dev in affected_devices {
        state.events.device_changed(dev);
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SyncProbeBindingsInput {
    expected_revision: u64,
    preset_ids: Vec<String>,
}

async fn post_sync_probe_bindings(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(input): Json<SyncProbeBindingsInput>,
) -> Result<Json<Value>, ApiError> {
    let _auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    sync_device_preset_bindings(
        &state.stores.main,
        &device,
        session.user_id,
        input.expected_revision,
        &input.preset_ids,
        state.config.probe_allow_private,
    )
    .await
    .map_err(map_target_repo_err)?;

    state.hub.push_probe_config(&device).await;
    if let Err(err) = purge_retired_targets(&state.stores, &state.probe_windows).await {
        tracing::warn!(error = %err, "retired target purge failed after preset binding sync");
    }
    state.events.device_changed(device.clone());

    let updated_auth =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let detail = build_device_probe_detail(
        &state.stores.main,
        &state.probe_runtime,
        &state.probe_windows,
        &updated_auth,
        state.probe_host_cache.latest_snapshot(&device),
    )
    .await?;
    Ok(Json(serde_json::to_value(detail).unwrap_or_default()))
}

async fn get_probe_tcping_series(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Value>, ApiError> {
    if q.from < 0 || q.to <= q.from || !matches!(q.step.as_str(), "auto" | "raw" | "1m" | "1h") {
        return Err(ApiError::bad_request(
            "历史查询需要 0 <= from < to 和有效步长。",
        ));
    }
    let _auth_dev =
        map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let metrics = state.stores.metrics_store()?;
    let series = query_device_tcping_series(
        &state.stores.main,
        metrics,
        &device,
        q.from,
        q.to,
        &q.step,
    )
    .await?;
    Ok(Json(serde_json::to_value(series).unwrap_or_default()))
}

// =========================================================================
// Music Sources, TTS, and 2.0 Web Music Requests (Stage 3 D07)
// =========================================================================

async fn get_music_sources(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let list = list_music_sources(&state.stores.main).await?;
    Ok(Json(serde_json::to_value(list).unwrap_or_default()))
}

async fn get_music_source_detail(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let item = get_music_source(&state.stores.main, &id)
        .await
        .map_err(map_music_source_err)?;
    Ok(Json(serde_json::to_value(item).unwrap_or_default()))
}

#[derive(Deserialize)]
struct CreateMusicSourceInput {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    verify_device_id: String,
    auto_verify: Option<bool>,
    enabled: Option<bool>,
    #[serde(default)]
    name: String,
    #[serde(default = "default_priority")]
    priority: i32,
    #[serde(default)]
    script: String,
    #[serde(default)]
    import_url: String,
}

fn default_priority() -> i32 {
    100
}

async fn post_create_music_source(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.starts_with("multipart/form-data"));
    let mut input = if multipart {
        let mut fields = Multipart::from_request(req, &state)
            .await
            .map_err(|_| ApiError::bad_request("文件表单无效。"))?;
        let mut data = json!({"mode":"file"});
        while let Some(field) = fields
            .next_field()
            .await
            .map_err(|_| ApiError::bad_request("文件表单无效。"))?
        {
            let key = field.name().unwrap_or_default().to_owned();
            let bytes = field
                .bytes()
                .await
                .map_err(|_| ApiError::bad_request("读取音源文件失败。"))?;
            let value = std::str::from_utf8(&bytes)
                .map_err(|_| ApiError::bad_request("音源文件须为 UTF-8。"))?;
            match key.as_str() {
                "file" if !data["script"].is_null() => {
                    return Err(ApiError::bad_request("请一次上传一个音源文件。"))
                }
                "file" => data["script"] = json!(value),
                "name" | "verify_device_id" => data[key] = json!(value),
                "priority" => {
                    data[key] = json!(value
                        .parse::<i32>()
                        .map_err(|_| ApiError::bad_request("优先级无效。"))?)
                }
                "enabled" | "auto_verify" => {
                    data[key] = json!(value
                        .parse::<bool>()
                        .map_err(|_| ApiError::bad_request("音源选项无效。"))?)
                }
                _ => {}
            }
        }
        serde_json::from_value(data).map_err(|_| ApiError::bad_request("文件表单无效。"))?
    } else {
        Json::<CreateMusicSourceInput>::from_request(req, &state)
            .await
            .map_err(|_| ApiError::bad_request("音源参数无效。"))?
            .0
    };
    if input.mode == "url" || (!input.import_url.is_empty() && input.script.is_empty()) {
        input.script = crate::music::verify::import(input.import_url.trim()).await?;
    }
    if !(-100000..=100000).contains(&input.priority) || input.name.chars().count() > 128 {
        return Err(ApiError::bad_request("音源名称或优先级无效。"));
    }
    if input.auto_verify.unwrap_or(true) {
        crate::music::verify::check_peer(&state, &input.verify_device_id, input.script.len())?;
    }
    let created = create_music_source(
        &state.stores.main,
        session.user_id,
        &input.name,
        input.priority,
        &input.script,
        &input.import_url,
        input.enabled.unwrap_or(true),
    )
    .await
    .map_err(map_music_source_err)?;
    if input.auto_verify.unwrap_or(true) {
        crate::music::verify::start(
            &state,
            &created.id,
            crate::music::verify::Options {
                device_id: input.verify_device_id,
                ..Default::default()
            },
        )
        .await?;
    }
    let item = get_music_source(&state.stores.main, &created.id)
        .await
        .map_err(map_music_source_err)?;
    Ok((StatusCode::CREATED, Json(json!(item))))
}

async fn get_tts_voices(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let locale = q.get("locale").map(String::as_str).unwrap_or_default();
    let voices = if q.get("refresh").is_some_and(|s| s == "1") {
        let cfg = load_global_tts_config(&state.stores.main).await?;
        tokio::time::timeout(
            Duration::from_secs(12),
            crate::music::speech::online_voices(&cfg, locale),
        )
        .await
        .map_err(|_| ApiError::new(StatusCode::GATEWAY_TIMEOUT, "刷新声音列表超时。"))??
    } else {
        gh_tts::builtin_voices(locale)
    };
    Ok(Json(json!(voices)))
}

async fn get_tts_config(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let global = load_global_tts_config(&state.stores.main).await?;
    let devices = crate::music::tts_devices(&state.stores.main).await?;
    Ok(Json(json!({ "global": global, "devices": devices })))
}

async fn post_tts_config(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Json(cfg): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let push = cfg["push_online_devices"] != false;
    let saved = save_tts_config(&state.stores.main, "", cfg, session.user_id)
        .await
        .map_err(ApiError::bad_request)?;
    if push {
        let main = &state.stores.main;
        let hub = &state.hub;
        stream::iter(hub.audio_devices())
            .for_each_concurrent(8, |device| async move {
                if let Err(err) = crate::music::sync::sync_tts(main, hub, &device, None).await {
                    tracing::warn!(device, error = %err, "TTS push deferred until reconnect");
                }
            }).await;
    }
    Ok(Json(json!(saved)))
}

async fn post_device_tts_config(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(cfg): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let saved = save_tts_config(&state.stores.main, &device, cfg, session.user_id)
        .await
        .map_err(ApiError::bad_request)?;
    crate::music::sync::sync_tts(&state.stores.main, &state.hub, &device, None).await?;
    Ok(Json(json!(saved)))
}

async fn post_music_status(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let mut result=crate::integrations::mcp::audio_request(
        &state,session.user_id,&device,"music.control",json!({"action":"status"}),None,None,true,
    ).await.map_err(ApiError::service_unavailable)?;
    let request_id=result.as_object_mut().and_then(|v|v.remove("request_id"))
        .ok_or_else(||ApiError::service_unavailable("播放状态回执缺少请求编号。"))?;
    Ok(Json(json!({"request_id":request_id,"state":"succeeded","result":result})))
}

async fn post_device_music_request(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    headers: HeaderMap,
    Json(input): Json<CreateMusicRequestInput>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let header_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let idem_key = header_key.or(input.idempotency_key).unwrap_or_default();
    let args = input.args.or(input.params).unwrap_or_else(|| json!({}));

    let peer = state.hub.get_peer(&device);
    let generation = peer
        .as_ref()
        .filter(|p| {
            p.music_jobs_v1 && p.music_engine_ready
                && (!(input.action.starts_with("download.") || input.action == "music.download")
                    || p.music_download_manage)
        })
        .map(|p| p.conn_gen);
    let strict_quality_supported = peer
        .as_ref()
        .is_some_and(|p| p.music_strict_quality);
    let (dto, is_new) = state
        .music_requests
        .create_or_get_idempotent(
            session.user_id,
            &device,
            &idem_key,
            &input.action,
            &args,
            input.options.as_ref(),
            generation,
            strict_quality_supported,
        )
        .await
        .map_err(map_music_req_err)?;

    if is_new {
        let peer = peer.ok_or_else(|| ApiError::service_unavailable("设备已断开连接。"))?;
        state
            .music_requests
            .dispatch(&peer, &dto, args, input.options)
            .await
            .map_err(map_music_req_err)?;
    }

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::to_value(dto).unwrap_or_default()),
    ))
}

#[derive(Deserialize)]
struct ListMusicRequestsQuery {
    action: Option<String>,
    state: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
}

async fn get_device_music_requests(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Query(q): Query<ListMusicRequestsQuery>,
) -> Result<Response, ApiError> {
    let (rows, next) = state
        .music_requests
        .list_requests(
            session.user_id,
            &device,
            q.action.as_deref(),
            q.state.as_deref(),
            q.cursor.as_deref(),
            q.limit.unwrap_or(20),
        )
        .await
        .map_err(map_music_req_err)?;
    // Preserve the array response for existing Web clients.
    let mut response = Json(rows).into_response();
    if let Some(cursor) = next {
        let header =
            HeaderValue::from_str(&cursor).map_err(|_| ApiError::bad_request("分页游标无效。"))?;
        response.headers_mut().insert("x-next-cursor", header);
    }
    Ok(response)
}

async fn get_device_music_request_one(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path((device, request)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let dto = state
        .music_requests
        .get_request(session.user_id, &device, &request)
        .await
        .map_err(map_music_req_err)?;
    Ok(Json(serde_json::to_value(dto).unwrap_or_default()))
}

async fn get_device_music_downloads(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let list = state
        .music_requests
        .list_download_jobs_for_web(session.user_id, &device, 50)
        .await
        .map_err(map_music_req_err)?;
    Ok(Json(serde_json::to_value(list).unwrap_or_default()))
}

async fn theme_recovery(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let active = state.themes.active_short();
    let overridden = state.themes.force_default() || has_default_theme_override_cookie(&headers);
    render_recovery_page(&active, overridden)
}

async fn get_theme_runtime(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let overridden = has_default_theme_override_cookie(&headers);
    let info = state
        .themes
        .runtime_info(&state.stores.main, overridden)
        .await
        .map_err(map_theme_err)?;
    Ok(Json(serde_json::to_value(info).unwrap_or_default()))
}

async fn get_themes_list(
    AuthSession(_session): AuthSession,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let themes = state
        .themes
        .list_themes(&state.stores.main)
        .await
        .map_err(map_theme_err)?;
    let overridden = state.themes.force_default() || has_default_theme_override_cookie(&headers);
    Ok(Json(json!({
        "active_theme": state.themes.active_short(),
        "override_active": overridden,
        "themes": themes,
    })))
}

#[derive(Deserialize)]
struct SetActiveThemeInput {
    short: String,
}

async fn post_set_active_theme(
    AuthSession(_session): AuthSession,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<SetActiveThemeInput>,
) -> Result<Response, ApiError> {
    let info = state
        .themes
        .set_active(&state.stores.main, &input.short)
        .await
        .map_err(map_theme_err)?;
    let secure = is_https_request(&headers, state.config.secure_origin);
    let mut clear_cookie =
        "gh_theme_override=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0".to_owned();
    if secure {
        clear_cookie.push_str("; Secure");
    }
    let mut resp = Json(serde_json::to_value(info).unwrap_or_default()).into_response();
    if let Ok(val) = HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn post_install_theme(
    RecentSession(_session): RecentSession,
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    let mut filename = String::new();
    let mut bytes = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| ApiError::bad_request("读取主题上传表单失败。"))?
    {
        if field.name() == Some("file") || field.file_name().is_some() {
            filename = field.file_name().unwrap_or("theme.zip").to_owned();
            let data = field
                .bytes()
                .await
                .map_err(|_| ApiError::bad_request("读取主题包内容失败。"))?;
            bytes = data.to_vec();
            break;
        }
    }
    let summary = state
        .themes
        .install_archive(&state.stores.main, &filename, &bytes)
        .await
        .map_err(map_theme_err)?;
    Ok(Json(json!({ "theme": summary })))
}

async fn post_delete_theme(
    RecentSession(_session): RecentSession,
    State(state): State<AppState>,
    Path(short): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state
        .themes
        .delete_theme(&state.stores.main, &short)
        .await
        .map_err(map_theme_err)?;
    Ok(Json(json!({ "active_theme": state.themes.active_short() })))
}

async fn get_theme_preview(
    AuthSession(_session): AuthSession,
    State(state): State<AppState>,
    Path(short): Path<String>,
) -> Result<Response, ApiError> {
    let Some((bytes, mime)) = state.themes.read_preview(&short) else {
        return Err(ApiError::not_found("该主题未提供预览图。"));
    };
    let mut resp = axum::body::Body::from(bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    Ok(resp)
}

async fn get_theme_config(
    AuthSession(_session): AuthSession,
    State(state): State<AppState>,
    Path(short): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let cfg = state
        .themes
        .get_config(&state.stores.main, &short)
        .await
        .map_err(map_theme_err)?;
    Ok(Json(json!({ "config": cfg })))
}

#[derive(Deserialize)]
struct SaveThemeConfigInput {
    config: serde_json::Map<String, Value>,
}

async fn post_save_theme_config(
    AuthSession(_session): AuthSession,
    State(state): State<AppState>,
    Path(short): Path<String>,
    Json(input): Json<SaveThemeConfigInput>,
) -> Result<Json<Value>, ApiError> {
    let cfg = state
        .themes
        .save_config(&state.stores.main, &short, input.config)
        .await
        .map_err(map_theme_err)?;
    Ok(Json(json!({ "config": cfg })))
}

fn map_theme_err(e: ThemeError) -> ApiError {
    match e {
        ThemeError::Invalid(msg) => ApiError::bad_request(msg),
        ThemeError::NotFound(msg) => ApiError::not_found(format!("主题不存在：{msg}")),
        ThemeError::BuiltinProtected => ApiError::forbidden(e.to_string()),
        ThemeError::Db(d) => ApiError::from(d),
        ThemeError::Io(io) => ApiError::internal(format!("主题文件操作失败：{io}")),
    }
}

async fn static_fallback(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let secure = is_https_request(&headers, state.config.secure_origin);
    serve_static_request(
        &method,
        uri.path(),
        uri.query(),
        &headers,
        state.config.web_dir.as_deref(),
        &state.themes,
        secure,
    )
}

fn map_probe_access_err<T>(res: Result<T, ProbeAccessError>) -> Result<T, ApiError> {
    res.map_err(|e| match e {
        ProbeAccessError::NotFound => ApiError::not_found(e.to_string()),
        ProbeAccessError::SshUnsupported
        | ProbeAccessError::Ineligible(_)
        | ProbeAccessError::UnsupportedCapability => ApiError::unprocessable(e.to_string()),
        ProbeAccessError::Db(d) => ApiError::from(d),
    })
}

fn map_target_repo_err(e: TargetRepoError) -> ApiError {
    match e {
        TargetRepoError::Validation(_) | TargetRepoError::DestinationPolicyDenied => {
            ApiError::bad_request(e.to_string())
        }
        TargetRepoError::TooManyTargets => ApiError::unprocessable(e.to_string()),
        TargetRepoError::DuplicateEndpoint | TargetRepoError::RevisionConflict => {
            ApiError::conflict(e.to_string())
        }
        TargetRepoError::NotFound => ApiError::not_found(e.to_string()),
        TargetRepoError::Db(d) => ApiError::from(d),
    }
}

fn map_preset_repo_err(e: PresetRepoError) -> ApiError {
    match e {
        PresetRepoError::Validation(_) | PresetRepoError::DestinationPolicyDenied => {
            ApiError::bad_request(e.to_string())
        }
        PresetRepoError::TooManyPresets => ApiError::unprocessable(e.to_string()),
        PresetRepoError::DuplicateEndpoint => ApiError::conflict(e.to_string()),
        PresetRepoError::NotFound => ApiError::not_found(e.to_string()),
        PresetRepoError::Db(d) => ApiError::from(d),
    }
}

fn map_device_op_err(e: DeviceOpError) -> ApiError {
    match e {
        DeviceOpError::NotFound => ApiError::not_found(e.to_string()),
        DeviceOpError::DeviceOnline | DeviceOpError::Conflict => ApiError::conflict(e.to_string()),
        DeviceOpError::Invalid(_) => ApiError::bad_request(e.to_string()),
        DeviceOpError::Db(d) => ApiError::from(d),
    }
}

fn map_chat_err(e: ChatError) -> ApiError {
    match e {
        ChatError::DeviceNotFound => ApiError::not_found(e.to_string()),
        ChatError::InvalidRetry | ChatError::InvalidMessage | ChatError::Disabled => {
            ApiError::bad_request(e.to_string())
        }
        ChatError::Db(d) => ApiError::from(d),
    }
}

pub(super) fn map_music_source_err(e: MusicSourceError) -> ApiError {
    match e {
        MusicSourceError::InvalidScript => ApiError::bad_request(e.to_string()),
        MusicSourceError::DuplicateSha => ApiError::conflict(e.to_string()),
        MusicSourceError::NotFound => ApiError::not_found(e.to_string()),
        MusicSourceError::Db(d) => ApiError::from(d),
    }
}

fn map_music_req_err(e: MusicRequestError) -> ApiError {
    match e {
        MusicRequestError::InvalidAction
        | MusicRequestError::InvalidArguments
        | MusicRequestError::MissingIdempotencyKey => ApiError::bad_request(e.to_string()),
        MusicRequestError::IdempotencyConflict => ApiError::conflict(e.to_string()),
        MusicRequestError::StrictUnsupported | MusicRequestError::DeviceUnavailable => {
            ApiError::unprocessable(e.to_string())
        }
        MusicRequestError::NotFound => ApiError::not_found(e.to_string()),
        MusicRequestError::SearchExpired => ApiError::gone(e.to_string()),
        MusicRequestError::Db(d) => ApiError::from(d),
    }
}
