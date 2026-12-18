//! Full Axum HTTP, SSE, and WebSocket router for GhostHand 2.0 Rust Server.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{FromRequest, Multipart, Path, Query, Request, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream, StreamExt};
use gh_probe::TargetInput;
use gh_protocol::{now_unix_ms, Enrollment, MessageType, TtsConfigSyncPayload};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_stream::wrappers::BroadcastStream;

use crate::agents::{
    build_pairing_info, delete_device, get_connection_history, queue_operation, redeem_pairing,
    rename_device, restore_device, revoke_device, DeviceOpError, PairError,
};
use crate::auth::{build_set_cookie, derive_csrf, is_https_request, SESSION_TTL_SECS};
use crate::db::health::{check_ready, inspect_health};
use crate::fleet::{
    builtin_commands, create_ssh_device, get_ssh_status, list_devices_with_probes, CreateSshInput,
    SshError,
};
use crate::http::errors::ApiError;
use crate::http::limits::security_headers_middleware;
use crate::http::session::{AppState, AuthSession, McpAuth};
use crate::http::sse::CoreSseEvent;
use crate::http::static_web::serve_static_request;
use crate::integrations::{
    free_chat_status, handle_mcp_jsonrpc, read_system_settings, save_llm_settings,
    save_webdav_settings, SaveLlmInput, SaveWebDavInput,
};
use crate::music::{
    builtin_zh_voices, create_music_source, get_music_source, list_music_sources,
    load_global_tts_config, save_tts_config, CreateMusicRequestInput, MusicRequestError,
    MusicSourceError,
};
use crate::probe::{
    build_device_probe_detail, check_probe_access, create_probe_target, process_purge_queue,
    query_host_history, query_target_history, retire_probe_target, summarize_probe_detail,
    target_belongs_to_device, update_device_probe_config, update_probe_target, ProbeAccessError,
    ProbeConfigError, ProbeLiveEvent, TargetPatch, TargetRepoError,
};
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
        // Auth
        .route("/api/login", post(login))
        .route("/api/session", get(get_session))
        .route("/api/logout", post(logout))
        // Settings & MCP
        .route("/api/settings", get(get_settings))
        .route("/api/settings/password", post(change_password))
        .route("/api/settings/webdav", post(save_webdav))
        .route("/api/settings/llm", post(save_llm))
        .route("/api/settings/mcp", get(get_mcp_status).post(change_mcp_token))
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
        .route("/api/devices/:device/rename", post(post_rename_device))
        .route("/api/devices/:device/policy", post(post_device_policy))
        .route("/api/devices/:device/connection", get(get_device_connection))
        .route("/api/devices/:device/operations", post(post_device_operation))
        .route("/api/devices/:device/revoke", post(post_revoke_device))
        .route("/api/devices/:device/restore", post(post_restore_device))
        .route("/api/devices/:device/delete", post(post_delete_device))
        // SSH
        .route("/api/agents/ssh", post(post_create_ssh))
        .route("/api/devices/:device/ssh", get(get_device_ssh))
        // Chat, Tasks & Confirmations
        .route("/api/devices/:device/messages", get(get_device_messages).post(post_device_message))
        .route("/api/devices/:device/messages/clear", post(post_clear_messages))
        .route("/api/devices/:device/tasks/:task/:action", post(post_task_control))
        .route("/api/devices/:device/confirmations/:confirmation/decision", post(post_confirm_decision))
        // 2.0 TCPing & Host Probe APIs
        .route("/api/devices/:device/probe", get(get_device_probe).post(post_device_probe))
        .route("/api/devices/:device/probe/targets", post(post_create_probe_target))
        .route("/api/devices/:device/probe/targets/:target/update", post(post_update_probe_target))
        .route("/api/devices/:device/probe/targets/:target/delete", post(post_delete_probe_target))
        .route("/api/devices/:device/probe/targets/:target/history", get(get_probe_target_history))
        .route("/api/devices/:device/probe/history", get(get_probe_host_history))
        // Music Sources, TTS & 2.0 Web Music Requests
        .route("/api/music/sources", get(get_music_sources).post(post_create_music_source))
        .route("/api/music/sources/:id", get(get_music_source_detail))
        .route("/api/tts/voices", get(get_tts_voices))
        .route("/api/tts/config", get(get_tts_config).post(post_tts_config))
        .route("/api/devices/:device/tts/config", post(post_device_tts_config))
        .route(
            "/api/devices/:device/music/requests",
            get(get_device_music_requests).post(post_device_music_request),
        )
        .route("/api/devices/:device/music/requests/:request", get(get_device_music_request_one))
        .route("/api/devices/:device/music/downloads", get(get_device_music_downloads))
        // 附录 A 全部 49 条旧版 v1 兼容路由
        .merge(crate::http::legacy_routes::build_legacy_v1_router())
        // SPA static fallback
        .fallback(static_fallback)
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
struct LoginInput {
    username: String,
    password: String,
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<LoginInput>,
) -> Result<Response, ApiError> {
    let username = input.username.trim();
    if username.is_empty()
        || username.chars().count() > 64
        || input.password.is_empty()
        || input.password.len() > 256
    {
        return Err(ApiError::bad_request("请填写有效的用户名和密码。"));
    }
    let ip = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .unwrap_or("127.0.0.1")
        .trim();
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let session = state.auth.login(username, &input.password, ip, ua).await?;
    let secure = is_https_request(&headers, state.config.secure_origin);
    let cookie = build_set_cookie(&session.token, SESSION_TTL_SECS, secure);
    let body = Json(json!({
        "username": session.username,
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
        "username": session.username,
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
    let secure = is_https_request(&headers, state.config.secure_origin);
    let clear_cookie = build_set_cookie("", -1, secure);
    let mut resp = StatusCode::NO_CONTENT.into_response();
    if let Ok(val) = HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    Ok(resp)
}

async fn get_settings(
    AuthSession(_): AuthSession,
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
    Json(input): Json<ChangePasswordInput>,
) -> Result<StatusCode, ApiError> {
    state
        .auth
        .change_password(&session, &input.current_password, &input.new_password)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_webdav(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Json(input): Json<SaveWebDavInput>,
) -> Result<StatusCode, ApiError> {
    save_webdav_settings(&state.stores.main, &state.cipher, input)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_llm(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Json(input): Json<SaveLlmInput>,
) -> Result<StatusCode, ApiError> {
    save_llm_settings(&state.stores.main, &state.cipher, input)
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
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Json(input): Json<McpTokenAction>,
) -> Result<Json<Value>, ApiError> {
    match input.action.as_str() {
        "issue" => {
            let (created_at, token) = state.auth.issue_mcp_token(session.user_id).await?;
            Ok(Json(json!({ "created_at": created_at, "token": token })))
        }
        "revoke" => {
            state.auth.revoke_mcp_token(session.user_id).await?;
            Ok(Json(json!({ "created_at": 0 })))
        }
        _ => Err(ApiError::bad_request("无效的 MCP 令牌操作。")),
    }
}

async fn mcp_http(
    McpAuth { .. }: McpAuth,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Json<Value> {
    Json(handle_mcp_jsonrpc(&state.stores.main, body).await)
}

async fn core_events_sse(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.events.subscribe();
    let has_last_id = headers.contains_key("last-event-id");
    let seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(
        now_unix_ms().max(1) as u64,
    ));

    // 携带 Last-Event-ID 重连时立即下发 refresh 事件触发前端补同步（D3 修复）。
    let initial_events: Vec<Result<Event, Infallible>> = if has_last_id {
        let id = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        vec![Ok(Event::default()
            .id(id.to_string())
            .event("refresh")
            .data("{}"))]
    } else {
        Vec::new()
    };
    let initial = stream::iter(initial_events);

    let seq_stream = std::sync::Arc::clone(&seq);
    let updates = BroadcastStream::new(rx).filter_map(move |msg| {
        let s = std::sync::Arc::clone(&seq_stream);
        async move {
            let id = s.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_string();
            let ev = match msg {
                Ok(CoreSseEvent::Refresh {}) => Event::default().id(id).event("refresh").data("{}"),
                Ok(CoreSseEvent::DeviceChanged { device_id }) => Event::default()
                    .id(id)
                    .event("device.changed")
                    .data(json!({ "device_id": device_id }).to_string()),
                Ok(CoreSseEvent::MusicSourceVerified { source_id }) => Event::default()
                    .id(id)
                    .event("music.source.verified")
                    .data(json!({ "source_id": source_id }).to_string()),
                Ok(CoreSseEvent::MusicDeviceSync { device_id }) => Event::default()
                    .id(id)
                    .event("music.device.sync")
                    .data(json!({ "device_id": device_id }).to_string()),
                Ok(CoreSseEvent::TtsDeviceSync { device_id }) => Event::default()
                    .id(id)
                    .event("tts.device.sync")
                    .data(json!({ "device_id": device_id }).to_string()),
                Ok(CoreSseEvent::MusicRequest {
                    request_id,
                    device_id,
                    state,
                    version,
                }) => Event::default().id(id).event("music.request").data(
                    json!({
                        "request_id": request_id,
                        "device_id": device_id,
                        "state": state,
                        "version": version
                    })
                    .to_string(),
                ),
                Err(_) => Event::default().id(id).event("refresh").data("{}"),
            };
            Some(Ok(ev))
        }
    });
    Sse::new(initial.chain(updates)).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
}

#[derive(Deserialize)]
struct ProbeLiveQuery {
    device: Option<String>,
}

async fn probes_live_sse(
    AuthSession(_): AuthSession,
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
                    if filter.as_deref().is_some_and(|f| f != tcp.device_id) {
                        return None;
                    }
                    Some(Ok(Event::default()
                        .event("probe.delta")
                        .data(json!({ "kind": kind, "tcp": tcp }).to_string())))
                }
                Ok(ProbeLiveEvent::HostDelta { kind, host }) => {
                    if filter.as_deref().is_some_and(|f| f != host.device_id) {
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
                Ok(ProbeLiveEvent::Snapshot { devices }) => Some(Ok(Event::default()
                    .event("snapshot")
                    .data(json!({ "devices": devices }).to_string()))),
            }
        }
    });

    Ok(Sse::new(initial.chain(updates))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

async fn get_pairing(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Json<Value> {
    let info = build_pairing_info(
        &state.agent_keys,
        &state.config.public_origin,
        &state.config.tls_fingerprint,
    );
    Json(serde_json::to_value(info).unwrap_or_default())
}

async fn rotate_pairing(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    state
        .agent_keys
        .rotate_node_key()
        .map_err(|e| ApiError::conflict(e.to_string()))?;
    let info = build_pairing_info(
        &state.agent_keys,
        &state.config.public_origin,
        &state.config.tls_fingerprint,
    );
    Ok(Json(serde_json::to_value(info).unwrap_or_default()))
}

async fn agent_pair(
    State(state): State<AppState>,
    Json(input): Json<Enrollment>,
) -> Result<Json<Value>, ApiError> {
    let res = redeem_pairing(&state.stores.main, &state.agent_keys, input)
        .await
        .map_err(|e| match e {
            PairError::InvalidKey => ApiError::unauthorized(e.to_string()),
            PairError::Revoked => ApiError::forbidden(e.to_string()),
            PairError::InvalidInput(_) => ApiError::bad_request(e.to_string()),
            PairError::Db(db) => ApiError::from(db),
        })?;
    state.events.device_changed(res.device_id.clone());
    Ok(Json(serde_json::to_value(res).unwrap_or_default()))
}

async fn agent_connect_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let ip = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .unwrap_or("127.0.0.1")
        .trim()
        .to_owned();
    let hub = state.hub.clone();
    ws.on_upgrade(move |socket| hub.handle_socket(socket, ip))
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
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(input): Json<PolicyInput>,
) -> Result<StatusCode, ApiError> {
    let ok = set_device_auto_approve(&state.stores.main, &device, session.user_id, input.auto_approve).await?;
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

async fn post_revoke_device(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<StatusCode, ApiError> {
    revoke_device(&state.stores.main, &device, session.user_id)
        .await
        .map_err(map_device_op_err)?;
    state.hub.disconnect_peer(&device);
    state.probe_windows.clear_device(&device);
    state.probe_host_cache.clear_device(&device);
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_restore_device(
    AuthSession(session): AuthSession,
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
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
) -> Result<StatusCode, ApiError> {
    delete_device(&state.stores.main, &device, session.user_id)
        .await
        .map_err(map_device_op_err)?;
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
    AuthSession(_): AuthSession,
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
    let status = get_ssh_status(&state.stores.main, &device)
        .await
        .map_err(|e| match e {
            SshError::NotFound => ApiError::not_found(e.to_string()),
            other => ApiError::internal(other.to_string()),
        })?;
    Ok(Json(serde_json::to_value(status).unwrap_or_default()))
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

    let (text, payload) = if is_multipart {
        let mut multipart = Multipart::from_request(req, &state)
            .await
            .map_err(|_| ApiError::bad_request("无法解析 multipart 表单请求。"))?;
        let mut text = String::new();
        let mut attachments = Vec::new();
        let dir = state.config.data_dir.join("attachments");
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
                if bytes.is_empty() || bytes.len() > gh_protocol::MAX_SCREENSHOT_SIZE {
                    return Err(ApiError::bad_request("图片大小无效或超过 2 MiB 限制。"));
                }
                std::fs::create_dir_all(&dir).map_err(|e| ApiError::internal(e.to_string()))?;
                let att_id = gh_protocol::new_id();
                std::fs::write(dir.join(format!("{att_id}.bin")), &bytes)
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                attachments.push(json!({
                    "id": att_id,
                    "name": file_name,
                    "size": bytes.len()
                }));
            }
        }
        let payload = if attachments.is_empty() {
            None
        } else {
            Some(json!({ "attachments": attachments }))
        };
        (text, payload)
    } else {
        let Json(input) = Json::<SendMessageInput>::from_request(req, &state)
            .await
            .map_err(|_| ApiError::bad_request("消息请求 JSON 格式无效。"))?;
        (input.text, None)
    };

    let online = state.hub.get_peer(&device).is_some();
    let outcome = submit_user_message(
        &state.stores.main,
        &state.cipher,
        session.user_id,
        &device,
        &text,
        payload,
        online,
    )
    .await
    .map_err(map_chat_err)?;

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
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

async fn post_task_control(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path((device, task, action)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    let ok = control_task(&state.stores.main, &device, &task, &action).await?;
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
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path((device, confirmation)): Path<(String, String)>,
    Json(input): Json<ConfirmDecisionInput>,
) -> Result<StatusCode, ApiError> {
    let ok = decide_confirmation(&state.stores.main, &device, &confirmation, input.approve).await?;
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
    let auth_dev = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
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
    let auth_dev = map_probe_access_err(
        check_probe_access(&state.stores.main, &device, input.enabled).await,
    )?;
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

    let updated_auth = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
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
    let _auth_dev = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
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

    let updated_auth = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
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
    let _auth_dev = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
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
    state.events.device_changed(device.clone());

    let updated_auth = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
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
    let _auth_dev = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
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
    state.events.device_changed(device.clone());

    let updated_auth = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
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
    if q.to <= q.from {
        return Err(ApiError::bad_request("历史查询区间必须满足 from < to。"));
    }
    let _auth_dev = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    if target_belongs_to_device(&state.stores.main, &device, &target)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("监测目标不存在或不属于该设备。"));
    }
    let metrics = state.stores.metrics_store()?;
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
    if q.to <= q.from {
        return Err(ApiError::bad_request("历史查询区间必须满足 from < to。"));
    }
    let _auth_dev = map_probe_access_err(check_probe_access(&state.stores.main, &device, false).await)?;
    let metrics = state.stores.metrics_store()?;
    let history = query_host_history(metrics, &device, q.from, q.to, &q.step).await?;
    Ok(Json(serde_json::to_value(history).unwrap_or_default()))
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
    Json(input): Json<CreateMusicSourceInput>,
) -> Result<Json<Value>, ApiError> {
    let created = create_music_source(
        &state.stores.main,
        session.user_id,
        &input.name,
        input.priority,
        &input.script,
        &input.import_url,
    )
    .await
    .map_err(map_music_source_err)?;
    Ok(Json(serde_json::to_value(created).unwrap_or_default()))
}

async fn get_tts_voices(AuthSession(_): AuthSession) -> Json<Value> {
    Json(serde_json::to_value(builtin_zh_voices()).unwrap_or_default())
}

async fn get_tts_config(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let global = load_global_tts_config(&state.stores.main).await?;
    Ok(Json(json!({ "global": global, "devices": [] })))
}

async fn post_tts_config(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Json(cfg): Json<TtsConfigSyncPayload>,
) -> Result<Json<Value>, ApiError> {
    let saved = save_tts_config(&state.stores.main, "global", cfg)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(serde_json::to_value(saved).unwrap_or_default()))
}

async fn post_device_tts_config(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(cfg): Json<TtsConfigSyncPayload>,
) -> Result<Json<Value>, ApiError> {
    let scope = format!("device:{device}");
    let saved = save_tts_config(&state.stores.main, &scope, cfg)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(Json(serde_json::to_value(saved).unwrap_or_default()))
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
    let idem_key = header_key
        .or(input.idempotency_key)
        .unwrap_or_default();
    let args = input
        .args
        .or(input.params)
        .unwrap_or_else(|| json!({}));

    let peer = state.hub.get_peer(&device);
    let peer_ready = peer.as_ref().is_some_and(|p| p.music_jobs_v1);
    if !peer_ready {
        return Err(ApiError::unprocessable(
            "设备当前离线或尚未协商 music_jobs_v1 音乐能力。",
        ));
    }

    let (dto, is_new) = state
        .music_requests
        .create_or_get_idempotent(
            session.user_id,
            &device,
            &idem_key,
            &input.action,
            &args,
            input.options.as_ref(),
        )
        .await
        .map_err(map_music_req_err)?;

    if is_new {
        if let Some(p) = peer {
            let wire = json!({
                "request_id": dto.request_id,
                "action": dto.action,
                "args": args,
                "options": input.options,
                "job_id": dto.job_id,
                "deadline_ms": now_unix_ms() + 30_000
            });
            if p.send_zero_seq(MessageType::MusicRequest, &wire).await.is_err() {
                let fail_payload = json!({
                    "request_id": dto.request_id,
                    "ok": false,
                    "error_code": "E_DEVICE_OFFLINE"
                });
                let _ = state
                    .music_requests
                    .handle_agent_event(&device, &MessageType::MusicResult, &fail_payload)
                    .await;
                return Err(ApiError::service_unavailable("音乐指令下发失败，设备已断开连接。"));
            }
        }
    }

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::to_value(dto).unwrap_or_default()),
    ))
}

#[derive(Deserialize)]
struct ListMusicRequestsQuery {
    action: Option<String>,
    limit: Option<usize>,
}

async fn get_device_music_requests(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Query(q): Query<ListMusicRequestsQuery>,
) -> Result<Json<Value>, ApiError> {
    let list = state
        .music_requests
        .list_requests(
            session.user_id,
            &device,
            q.action.as_deref(),
            q.limit.unwrap_or(20),
        )
        .await
        .map_err(map_music_req_err)?;
    Ok(Json(serde_json::to_value(list).unwrap_or_default()))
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

async fn static_fallback(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    serve_static_request(
        &method,
        uri.path(),
        &headers,
        state.config.web_dir.as_deref(),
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
        ChatError::InvalidMessage => ApiError::bad_request(e.to_string()),
        ChatError::Db(d) => ApiError::from(d),
    }
}

fn map_music_source_err(e: MusicSourceError) -> ApiError {
    match e {
        MusicSourceError::InvalidScript => ApiError::bad_request(e.to_string()),
        MusicSourceError::DuplicateSha => ApiError::conflict(e.to_string()),
        MusicSourceError::NotFound => ApiError::not_found(e.to_string()),
        MusicSourceError::Db(d) => ApiError::from(d),
    }
}

fn map_music_req_err(e: MusicRequestError) -> ApiError {
    match e {
        MusicRequestError::InvalidAction | MusicRequestError::MissingIdempotencyKey => {
            ApiError::bad_request(e.to_string())
        }
        MusicRequestError::IdempotencyConflict => ApiError::conflict(e.to_string()),
        MusicRequestError::DeviceUnavailable => ApiError::unprocessable(e.to_string()),
        MusicRequestError::NotFound => ApiError::not_found(e.to_string()),
        MusicRequestError::SearchExpired => ApiError::gone(e.to_string()),
        MusicRequestError::Db(d) => ApiError::from(d),
    }
}
